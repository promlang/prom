# selfhost: prom written in prom

prom's compiler is going to be rewritten in prom, keeping Rust only as the
runtime kernel. This folder holds the parts written so far.

| File | What it is |
|---|---|
| `lexer.prom` | The lexer: cuts the text of a `.prom` file into tokens |
| `parser.prom` | The parser: builds the tree of a file from the lexer's tokens |
| `checker.prom` | The checker, part 1: the problems of a project's names, declarations, modules, documents, statements and tests |
| `statements.prom` | The checker's walk through the statements of a flow |
| `places.prom` | Where a node of the tree ends, for the range of a problem |
| `samples/` | Lexer inputs for the odd corners of `spec/tokens.md`. Many are wrong on purpose, so they are left out of the project (`prom.toml`) |

## The lexer

`lexer.prom` is a deterministic prom program (no `ask`). Its flow
`tokens_of` takes the text of a file and gives a list of tokens, each a record
with `kind`, `text`, `line` and `col`, with exactly the meaning of
[`spec/tokens.md`](../spec/tokens.md), the format `prom tokens` prints.

```sh
prom check selfhost
prom run selfhost/lexer.prom --flow tokens_of "set total to price * 2"
```

## How it is tested

`tests/selfhost.rs` runs `tokens_of` in-process on the interpreter, with an AI
that fails the test if it is ever asked, and compares the result token by
token with the Rust lexer (`src/lexer.rs`), in the `prom tokens` JSON format.
Inputs: every `.prom` file under `examples/`, `tests/fixtures/` and `selfhost/`
(this lexer included, and `samples/`), the golden sample of `tests/tokens.rs`,
and short inline cases for things that are hard to keep in a file (byte order
marks, `\r\n`, tabs, a file without a final newline). On a mismatch it names
the input and the first token that differs, with both versions.

```sh
cargo test --test selfhost -- --nocapture   # prints the time and tokens per input
```

## Status

All inputs match. `KNOWN_MISMATCHES` in the test lists inputs on which the two
lexers are known to disagree; it is empty now, and the test fails if an input
stops matching or if a listed one starts to match.

The last mismatch was a prompt line made of a space and two non-breaking
spaces (`" \u{a0}\u{a0}"`) under a block whose common indentation is 3. The
Rust lexer used to remove the common indentation in bytes, kept the second
non-breaking space, and panicked when the cut fell inside a character. It now
removes characters, like the prom lexer (`spec/tokens.md` §5, step 5).

The lexer uses five built-ins added for it, all general text tools (see
`spec/core.md` §5.10, "Characters"): `is_letter`, `is_numeric`, `is_mark`
(the Unicode tests the Rust lexer uses for names), `normalize` (NFC, the form
names are compared in) and `character_of` (to turn the number in a
`\u{...}` escape into its character).

Writing the lexer showed what the language was missing. These were added
for it, and the lexer now uses them (`spec/core.md` §5):

| Feature | Where the lexer uses it |
|---|---|
| `for each n from 1 to count(x)` | walking a line or a text by column |
| `repeat while` (advanced) | the lines of a file and the characters of a line, where a token decides how far to jump |
| `when c is "(" or "[":` | the kinds of character in `read_line` |
| `x is one of "a", "b"`, `x is not one of blanks` | keywords, digits, symbols, blank characters |
| `add token to found:` + a block | a token with a long field |
| `(run f with a: x) <= level` | a `run` inside a comparison |
| `"\r"`, `"\u{feff}"` | a carriage return and a byte order mark, instead of `character_of(13)` |
| `first(list)`, `last(list)` | the innermost block, the last line, the last token |

Speed: the whole test takes about 0.4 s in a debug build. `lexer.prom`
itself (18 KB, about 3,200 tokens) lexes in about 0.12 s in a debug build and
0.015 s in a release build. The time grows linearly with the size of the
input, long lines included: the interpreter shares texts and lists instead of
copying them, and `part` finds a character by its position without counting
from the start of the text. `tests/selfhost_bench.rs` times the lexer on
`lexer.prom`, on 16 copies of it, and on a file of very long lines:

```sh
cargo test --release --test selfhost_bench -- --ignored --nocapture
```

## The parser

`parser.prom` is a deterministic prom program (no `ask`) too. Its flow
`tree_of` takes the text of a file, runs the lexer's `tokens_of` on it, and
gives the tree of the file as nested records and lists, in exactly the shape
`prom ast` prints, documented in [`spec/ast.md`](../spec/ast.md): every node
a record with `kind`, `line` and `col` where it starts, `end_line` and
`end_col` just after where it ends, then its own fields.

```sh
prom check selfhost
prom run selfhost/parser.prom --flow tree_of "set x to 1"
```

It is a recursive-descent parser that follows `src/parser.rs` flow by flow,
error recovery included (`spec/ast.md` §6): a bad line is reported, skipped
with the block under it, and left out of the tree.

How it is built, since prom values cannot be changed in place:

- **State is passed along.** Each flow takes a `spot` (the next token, and
  how many syntax errors were reported so far) and gives back a `parsed`
  result: `ok`, the `next` spot, and the `node`, `nodes` or `text` it read.
  `ok: no` is the Rust parser's "an error was reported, unwind to the line".
  The error count is what `has_syntax_errors` of a flow is computed from.
- **The Rust parser's two flags are inputs.** `whole` (the value fills a
  whole position, where `run ... with` needs no parentheses) and `in_list`
  (a comma belongs to a surrounding list, not to `is one of`) are fields
  that `src/parser.rs` sets and restores; here they are inputs of the value
  flows, which is the same thing since they are only read on the way down.
- **Tokens are texts.** When the parser was written, a value given to a
  flow was checked against the input's type, item by item, at every `run`.
  With the tokens of `lexer.prom` (3,200 records) in a list, a flow that
  reads one token cost about 0.2 ms per call in a release build, and the
  parser makes hundreds of thousands of calls. So the parser keeps its
  tokens in three texts (`cursor`), which are checked in one step: what each
  token is, in 9 characters; its line, column, where its text is and where
  it ends, in 40 digits; and the texts of all tokens one after the other. A
  list given to flows again and again is now checked once (`spec/core.md`
  §5.6).
- **Where a node ends** (`spec/ast.md` §2.2) comes from its last token or
  from its last part. Where a token ends is measured once, when the cursor
  is made (`token_end`): a name typed decomposed, `1_000` or a text with
  escapes is longer in the source than its text, so those are read in the
  source lines. A node that owns a block ends at the last token before the
  spot it stops at, passing over ends of lines and blocks (`last_end`).
- **The file is read in chunks.** Each chunk is one line at the top level
  with the blocks under it, so the texts passed around stay small. A chunk
  ends where the Rust parser, after an error, stops skipping; when a
  declaration fails right at the end of its chunk (a `flow f:` line with no
  block), the Rust parser would go on to skip the next line, so that chunk is
  read again together with the next one.

## How the parser is tested

`tests/selfhost_parser.rs` runs `tree_of` in-process on the interpreter,
with an AI that fails the test if it is ever asked, and compares the result,
as JSON values, with the Rust parser's tree (`prom ast`). Inputs: every
`.prom` file under `examples/`, `tests/fixtures/` and `selfhost/` (this
parser and the lexer included), and short inline cases for error recovery
(a flow line with no block, a bad `else` line, `when` groups on different
subjects, `ask` after a `:`, `run` without parentheses, indentation at the
top level, unmatched indentation, ...) and for where nodes end (names typed
decomposed, texts with escapes, prompts ending in `\r\n` or at the end of
the file, bad lines at the end of a block, ...). On a mismatch it names the
input and the JSON path of the first difference, with both values.

```sh
cargo test --test selfhost_parser -- --nocapture   # time per input
```

A second test, ignored by default, breaks copies of the repository's files
at random (lines deleted, repeated, copied or re-indented, words replaced,
brackets, quotes, `:` and white space put in or taken out), compares the two
trees on them, and checks that every node of the Rust tree lies inside the
node that holds it:

```sh
PROM_CASES=3000 PROM_SEED=7 cargo test --release --test selfhost_parser -- --ignored --nocapture
```

## Status

All 133 inputs match: 103 files and 30 inline cases (options with fields,
records of a type on one line and copies with `with` among them).
`KNOWN_MISMATCHES` in the test is empty; as for the lexer, the test fails
if an input stops matching or if a listed one starts to match. About
23,000 randomly broken inputs were compared with the second test (seeds 7,
99 and 12345); all match.

`prom ast` changed three times for it: the field of a `test` node naming
its flow is now `flow_name`, since `flow` is a keyword and cannot be a
field name in prom; every node has `end_line` and `end_col`, which the
checker needs for the range of a problem; and the kind of a node is under
`kind`, not `node`, so the checker can read nodes as variant records
(below).

Speed: `parser.prom` (83 KB, about 19,000 tokens) parses itself in about
0.4 s in a release build and 3 s in a debug build, lexing included. Finding
where nodes end made it about a quarter slower, most of it measuring tokens.
The whole test takes about 1 s in a release build and 7 s in a debug build.
`tests/selfhost_bench.rs` times it too (`parser_timings`), together with a
flow given the 3,200 tokens of `lexer.prom` 1,000 times.

## What writing the parser showed

Writing the parser showed four gaps in the language. All four are fixed
now, and the parser was simplified where it worked around them:

| Gap | Fix | In `parser.prom` |
|---|---|---|
| A value given to a flow took the shape of the input's type: a record lost the fields its type does not declare, so a node of the tree (whose fields depend on its kind) could not be given to a helper flow | Records are open: a record keeps every field when it is given to a flow (`spec/core.md` §4.4, §5.6) | results are made by `read_node` and `read_nodes`, instead of being written out where they are made |
| A variable that starts as `missing` and gets a value later could not be written directly | It takes the type of the first value it gets, as an optional value (§5.2) | `set alias to missing`, instead of an optional field of a `maybe` record |
| There was no way to read the digits of a text as an integer; `number_of` gives a number | `integer_of(t)` (§5.10) | `text_at`, `place_of` and `integer_value` |
| Giving a long list to a flow checked it item by item at every `run` | A value that already has the input's type is checked once (§5.6) | not used yet: the tokens are still packed into texts (`cursor`) |

## The checker

`checker.prom` is the third step, and the first one that looks at a whole
project: its flow `check` takes the files of a project, each already read
by `lexer.prom` and `parser.prom`, and gives the problems the Rust checker
(`src/check.rs`) reports, in the shape `prom check --json` prints them
([`spec/diagnostics.md`](../spec/diagnostics.md)): severity, code,
message, notes, label, file, and the line and column where each problem
starts and ends, sorted, with repeats left out the same way.

It is written in three files:

- `checker.prom`: the project, its declarations, and the types of the
  tree (below). It collects the names
  of every file first (types, flows, `use` and `knowledge` lines), then
  checks declarations, walks each flow, checks each test, and finally keeps
  the files `prom check` reports on (without a `prom.toml`, the file checked
  and the modules it uses) and sorts the problems. A resolved type is a
  text: `text`, `list of ...`, `record /billing ticket 12` (the module,
  the name and the line of the declaration), `one of a, b`, `unknown`.
- `statements.prom`: the walk through a flow, like `check_flow` in Rust.
  Values cannot be changed in place, so what the walk knows (the names
  made so far and their kind, the loops it is in, the questions asked, the
  flows run, the problems found, whether the lines above always end the
  flow) is a `walk` record that each flow takes and gives back, changed
  with `with` (`w with ends: yes`).
- `places.prom`: ranges. When it was written, the tree only said where a
  node starts; a problem also needs where it ends. These flows find the
  node's first token among the lexer's tokens, walk to the node's last
  token the way the Rust parser's spans end (a statement ends with the
  value that decides it, parentheses are not part of a value,
  `run ... with` ends after its last argument's closing parentheses, a
  record written as a block ends where the block does), and read the
  source to measure that token. Every node of the tree now has `end_line`
  and `end_col` (`spec/ast.md` §2.2), so `places.prom` can be simplified
  to read them; that is left for a later change. Two differences to keep
  in mind: a range of a problem about a statement with a block covers only
  its first line, and one about a record written as a block runs on to the
  start of the next line, while the node ends at the last token of the
  block.

The tree is read through types. In `checker.prom`, `tree` holds a list of
`declaration`, a choice with fields with one option for each kind of
declaration (`"use"`, `record_type`, `choice_type`, `"knowledge"`,
`"flow"`, `"test"`), each listing the fields the checker reads; the types
of the tree are `type_node`, another choice with fields; the parts of
declarations are records (`field_decl`, `option`, `input`, ...). In
`statements.prom`, `statement` has an option for each kind of line. A flow
reads the fields of a node in a `when` branch on its kind
(`when s is "set":` and then `s.name`), and `prom check` checks every such
read. Every option has `line` and `col`, so they are read without a `when`.
Nodes keep all their fields when they are given to a flow, as records do,
so the parser's records are used as they are; giving one to a flow checks
the fields its option declares. Values (`spec/ast.md` §4.5) stay
`parser.node`, read with `{ it: value }.it` (three places): they have more
kinds than anything else and the checker reads few of their fields.

What the project is made of is given to `check` as a `project` record:
the modules (path, short name, file, source, tokens, tree), the documents
(`.md` and `.txt` files), every file under the root (for `knowledge`
lines), the root as `prom check` writes it in a note, whether there is a
`prom.toml`, and the file checked. Loading the project (finding the root,
reading `prom.toml`, listing the files) is not part of the checker.

### Codes

Part 1 reports these 26 codes, the ones that do not need the types of
values. The same list is `IMPLEMENTED` in `tests/selfhost_checker.rs`.

| Group | Codes |
|---|---|
| Names declared twice | E0204, E0210, E0212, E0213, E0214, E0241, E0242, W0245 |
| Modules and documents | E0201, E0206, E0207, E0231, E0232 |
| Statements | E0243, E0271, W0271, W0272 |
| Tests | E0290, E0291, E0292, E0293, E0294, E0295, E0296 |
| Written types | E0206, E0211, E0257 |

Every occurrence of these codes is reported, also those the Rust checker
finds while typing values (an unknown type in a record written out, a
`run` of a flow in a module whose name is ambiguous). Without the types of
values, two things are known only roughly, and no input in the repository
shows the difference: the type of a value made by `set` is known for a
literal, a new table, a name, a `run` and some built-ins, and it decides
whether a `when` on that value with no `otherwise` ends the flow (W0271
after it); and the item of a `for each` loop is taken not to be a table
(E0243 or E0256 for `set item[k] to`). Part 2 types values the way
`src/check.rs` does, which removes both.

Two `ask` or `set` lines may make the same name in branches that never
both run (core.md §5.2). `statements.prom` follows the Rust checker there:
the walk knows where it is among the branches of `if` and `when` groups
(`branches`), so a name made again in another branch is not E0241 or E0242,
and at the end of a group a name asked in some of its branches but not in
every one that goes on is forgotten. Different types in the two branches
(E0246) need the types of values, and come with part 2.

### How the checker is tested

`tests/selfhost_checker.rs` loads each project as `prom check` does, reads
every file with the prom lexer and parser, runs `check` in-process with an
AI that fails the test if it is ever asked, and compares the result with
`prom check --json` restricted to the codes above. Code, severity, file,
range, message, label and notes must all be the same; a problem missing on
either side fails. Inputs: every `.prom` file under `examples/`,
`tests/fixtures/` and `selfhost/` as `prom check <file>` sees it, every
folder with a `.prom` file or a `prom.toml` as a project, and each error
fixture as a project of its own (as `tests/diagnostics.rs` checks them).

```sh
cargo test --test selfhost_checker -- --nocapture   # time per input
```

A second test, ignored by default, breaks copies of the repository's
files and projects at random (lines deleted, repeated, moved, re-indented,
words replaced) and compares the checkers on them:

```sh
PROM_CASES=3000 PROM_SEED=7 cargo test --release --test selfhost_checker -- --ignored --nocapture
```

### Status

All 193 inputs match: 376 diagnostics with the codes of part 1, on the
files, projects and error fixtures of the repository. Six fixtures were added for codes
no file showed (`duplicate_names`, `empty_choice`, `use_twice`,
`ambiguous_names`, `tests_flow`, `test_without_flow`), one for the
ranges of every kind of statement and value (`unreached_lines`), and four
for the bugs of the Rust checker found on the way (`duplicate_first`,
`ambiguous_types`, `question_slugs`, `unchecked_values`; see below).
`KNOWN_MISMATCHES` is empty; as for the lexer and the parser, the test
fails if an input stops matching or if a listed one starts to match. About
16,500 randomly broken inputs were compared too; all match.

Size: `checker.prom` 949 lines, `statements.prom` 756, `places.prom` 352,
of which the types of the tree take 215 lines. Speed: checking the
selfhost project itself (5 files, 4,400 lines, 200 KB), once the files are
read, takes about 0.26 s in a release build. The whole test takes about
7.5 s in a release build, most of it reading the selfhost files with the
prom parser.

The checker uses one built-in added for it, `decompose(t)` (Unicode NFD,
`spec/core.md` §5.10): a name without accents, for E0207, is the
decomposed name without its marks.

### What writing the checker showed

In the Rust checker, all fixed since, in both checkers (each with an error
fixture):

- A type or a flow declared twice in one file was reported (E0210), but the
  file then used the **second** one, while other files used the first: the
  table of the file's names kept the last, the project's table the first.
  Now the first one is used everywhere, as at runtime (`duplicate_first`).
- `billing.ticket`, where two modules are called `billing`, was reported as
  "`billing.ticket` is declared in more than one file", with the
  suggestion "write which one, e.g. `billing.billing.ticket`". The problem
  is the module's name, and the suggestion was ambiguous too. So was
  "e.g. `billing.ticket`" for a type declared in `/a/billing` and
  `/b/billing`. Now the first is "more than one module is called
  `billing`", at the module's name, as for `run billing.f`; the second
  suggests `use /a/billing as <name>` (`ambiguous_types`).
- A record written as a block of an ambiguous type (`ticket:` + fields)
  was "unknown type `ticket`" (E0211), not E0206 as everywhere else
  (`ambiguous_types`).
- Two questions that become the same name without accents were reported
  at the flow's name, with no note; other E0207s are at the second name,
  with a note. Now they are at the second question, with a note naming the
  first and its line (`question_slugs`).
- The value of `add x to list` was not looked at when `list` cannot be
  changed or is not a list, nor was a value in a `when` line that E0264
  rejects: a problem inside them was not reported. Now it is, and only
  the value's own problems (`unchecked_values`).

In the language, the most costly first. The first five are fixed now, and
the checker uses the fixes:

| Gap | What the checker does instead | Suggested fix |
|---|---|---|
| A record type could not hold itself: `stmt has: body: list of stmt` checked, but running a flow with such an input overflowed the stack (the runtime built the input's shape without end). **Fixed**: such types now work everywhere but as the answer of an `ask` (E0258) | Every child of a node is the flat `parser.node` (`kind`, `line`, `col`) | Done: the shape of a record is built once and referred to where it is met again |
| No way to read the fields of a node whose kind is only known while running (no variants, no "this `node` is a `set` node"). **Fixed**: choices with fields (`spec/core.md` §5.13) | Was `{ it: n }.it`, a record written out with no declared type, so every field could be read, unchecked; a misspelt field read as `missing` | Done: `declaration`, `statement` and `type_node` are choices with fields, read in `when` branches; 17 of the 20 untyped reads are gone (values keep three) |
| No record update: `walk` has 8 fields, and changing one means writing all 8. **Fixed**: `w with ends: yes` (§5.14) | Was seven helper flows (`report`, `ending`, `with_var`, `into_loop`, ...), about 120 lines | Done: about 30 lines; `ending`, `with_call` and `with_where` are gone, the others are one or three lines |
| A value read from a table is optional, and there is no "or this default"; `add` and `set t[k]` need a variable that is a list or a table, not an optional one. **Fixed**: `value_or(x, default)` (§5.15) | Was four helper flows that differ only in their types (`list_table`, `text_table`, `flow_table`, `step_table`) | Done: the four flows are gone |
| A new record holding a long list is checked item by item each time it is given to a flow, even when the list was checked before | The `scene` (module, tokens, names) is made once per module, never per flow or per call | Let the check of a record skip a list or record already known to have the field's type |
| The tree says where a node starts, not where it ends | `places.prom` (350 lines) walks the tokens and reads the source again | Done: every node of `prom ast` and of `parser.prom` has `end_line` and `end_col` (`spec/ast.md` §2.2). `places.prom` can now be simplified to read them; it does not yet |
| No integer division. **Fixed**: `div(a, b)` and `rem(a, b)` (§5.15) | Was a binary search over tokens halving with powers of two, made by doubling | Done: `places.token_at` halves with `div` |
| No sort. **Fixed**: `sort(list)` and `sort(list, field)` (§5.15) | Problems are sorted by a text key (numbers padded to 9 digits) read back with `keys` of a table | Not used: the table also leaves out a problem found twice, which `sort` alone does not |
| `flow`, `test`, `ask`, `knowledge` and `stop` cannot be names, though they name what a checker looks at | `decl`, `question`, `declared`, `after` | none needed; worth knowing |

## Next steps

Part 2 of the checker: the types of values, as `type_of` and `check_expr`
in `src/check.rs` (E0240, E0250, E0251, E0254, E0255, E0256, E0261,
W0280), records and calls (E0252, E0253, E0244, E0224). Part 3: the rest
(`when` coverage E0260, E0262, E0263, E0264; `together` E0300 to E0302;
paths E0270) and the summary of each module (`uses_ai`, `steps`, test
counts, offline tests), so the whole of `prom check --json` comes from
prom. Smaller: simplify `places.prom` to read the `end_line` and `end_col`
of the tree instead of walking tokens.
