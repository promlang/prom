# selfhost: prom written in prom

prom's compiler is going to be rewritten in prom, keeping Rust only as the
runtime kernel. This folder holds the parts written so far.

| File | What it is |
|---|---|
| `lexer.prom` | The lexer: cuts the text of a `.prom` file into tokens |
| `parser.prom` | The parser: builds the tree of a file from the lexer's tokens |
| `checker.prom` | The checker: the whole report of `prom check --json` for a project, its problems and the summary of its modules; asked, the types the engines lower with (spec/typed.md §6.56) |
| `statements.prom` | The checker's walk through the statements of a flow, `when` coverage and `together` included |
| `values.prom` | The types of values, and what does not fit where a value is used |
| `calls.prom` | The types of the built-in functions and their values |
| `offline.prom` | Which tests run offline: the questions a test may reach under its pretended answers |
| `places.prom` | The range of a problem, from the ends of the nodes of the tree and, for one word of a line, from the tokens |
| `fmt.prom` | `prom fmt`: the forms prom 0.16 retired rewritten into the ones that replace them, and symbols into words, from the parser's tokens and tree and the checker's types |
| `lsp.prom` | `prom lsp`'s answers: go to definition, hover, the symbols of a file and completion, from the parser's tokens and trees of the project |
| `estimate.prom` | `prom run --estimate` and `prom test --estimate`: the questions a run could ask, what each would send (its schema written as the runtime writes it), their tokens and the totals per model, from the parser's trees and the checker's calls |
| `output.prom` | What `prom check` prints: each problem in the layout compilers use (its file and place, the line, `^` under the range, its label and notes, in terminal colors when asked), the summary of the modules and their flows, the counts, and the `--json` document; `prom run`, `test` and `build` show a project's errors with it, `prom tokens` and `ast` a file's, and so does the browser playground |
| `dump.prom` | What `prom tokens` and `prom ast` print: the lexer's tokens as JSON Lines and the parser's tree as JSON, as they read a file |
| `lower.prom` | The first part of lowering written in prom (`PROM_LOWER=prom` or `compare`): the types each flow is lowered with, from the parser's trees and the checker's log of types, given to Rust as bytes |
| `samples/` | Lexer inputs for the odd corners of `spec/tokens.md`. Many are wrong on purpose, so they are left out of the project (`prom.toml`) |

These programs are compiled by themselves when prom is built: `build.rs`
runs the copy of them in the seed (`stage0/seed/selfhost.seed`) over these
files, and links what that reads into prom, never using the Rust lexer,
parser or checker (spec/typed.md §6.57). The seed may lag these files
behind; when a change here uses something the seed cannot compile (a new
piece of syntax, say), the change has to land in two steps, and
`scripts/refresh-seed.sh` refreshes the seed in between.

## The lexer

`lexer.prom` is a deterministic prom program (no `ask`). Its flow
`tokens_of` takes the text of a file and gives a list of tokens, each a record
with `kind`, `text`, `line` and `col`, with exactly the meaning of
[`spec/tokens.md`](../spec/tokens.md), the format `prom tokens` prints.
`lexed_of` gives the same tokens and the errors found in the file (E0001 to
E0007: a character prom does not know, a tab in the indentation, a line
indented like no block around it, an integer too large, a text left open,
an unknown escape), each a `problem` record with the code, message, label,
notes and range of the Rust lexer's error (`spec/diagnostics.md` §2.1,
without the file).

```sh
prom check selfhost
prom run selfhost/lexer.prom --flow tokens_of "set total to price * 2"
```

## How it is tested

`tests/selfhost.rs` runs `tokens_of` in-process on the interpreter, with an AI
that fails the test if it is ever asked, and compares the result, in the
`prom tokens` JSON format, then its errors (`lexed_of`), every field of each,
with what the Rust lexer (`src/lexer.rs`) gave when it was the reference:
kept, one hash per input, in `tests/fixtures/golden/lexer.txt` (spec/typed.md
§6.60; `PROM_BLESS=1` writes it again when an input changes).
Inputs: every `.prom` file under `examples/`, `tests/fixtures/` and `selfhost/`
(this lexer included, and `samples/`), the golden sample of `tests/tokens.rs`,
and short inline cases for things that are hard to keep in a file (byte order
marks, `\r\n`, tabs, a file without a final newline, and errors of each
code). On a mismatch it names the input and the first token that differs,
with both versions, or both lists of errors.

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
| `for each n from 1 to count of x` | walking a line or a text by column |
| `repeat while` (advanced) | the lines of a file and the characters of a line, where a token decides how far to jump |
| `when c is "(" or "[":` | the kinds of character in `read_line` |
| `x is one of "a", "b"`, `x is not one of blanks` | keywords, digits, symbols, blank characters |
| `add token to found:` + a block | a token with a long field |
| `set size to run f with a: x` | a `run` on a line of its own, its result used after |
| `"\r"`, `"\u{feff}"` | a carriage return and a byte order mark, instead of `character of 13` |
| `first of list`, `last of list` | the innermost block, the last line, the last token |
| `kind of item i of tokens`, `width of shape is more than 0`, `an empty list` | fields, items, comparisons and lists in words (PROM-114); `prom fmt` rewrote the dots and brackets |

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
`read_of` takes the text of a file, runs the lexer's `lexed_of` on it, and
gives the tokens, the syntax errors of the lexer and the parser (E0100 to
E0118 for the parser, with the code, message, label, notes and range of the
Rust parser's), and the tree of the file (`tree_of` gives the tree alone),
as nested records and lists, in exactly the shape
`prom ast` prints, documented in [`spec/ast.md`](../spec/ast.md): every node
a record with `kind`, `line` and `col` where it starts, `end_line` and
`end_col` just after where it ends, then its own fields.
`lenient_read_of` reads the same way but takes a `run` inside a larger value
without an error (E0117), as prom did before 0.16: `prom fmt` reads old
programs with it to move each such `run` to a line of its own.

```sh
prom check selfhost
prom run selfhost/parser.prom --flow tree_of "set x to 1"
```

It is a recursive-descent parser that follows `src/parser.rs` flow by flow,
error recovery included (`spec/ast.md` §6): a bad line is reported, skipped
with the block under it, and left out of the tree.

How it is built, since prom values cannot be changed in place:

- **State is passed along.** Each flow takes a `spot` (the next token, and
  the syntax errors reported so far) and gives back a `parsed` result:
  `ok`, the `next` spot, the nodes it read in the list of their sort
  (`exprs`, `statements`, `declarations`, `types`, ...), where the node read
  starts and ends (`node`), and the `text` it read. `ok: no`
  is the Rust parser's "an error was reported, unwind to the line". A part
  read ahead and given up (a `when` line on another subject) leaves its
  errors behind with its spot, as the Rust parser drops them. How many
  errors there are is what `has_syntax_errors` of a flow is computed from.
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
  read again together with the next one. So it is when skipping a bad line
  reaches the end of the chunk and the next chunk is an indented block (a
  `flow f:` line, a bad line, then the block): the Rust parser skips that
  block with the bad line, without E0103. The trees were the same either
  way; the errors showed the difference.

## How the parser is tested

`tests/selfhost_parser.rs` runs `tree_of` in-process on the interpreter,
with an AI that fails the test if it is ever asked, and compares the result,
as JSON values, and the syntax errors of `read_of`, every field of each, as
sorted lists, with what the Rust parser gave when it was the reference (`prom
ast`): kept, one hash per input, in `tests/fixtures/golden/parser.txt`. Inputs: every
`.prom` file under `examples/`, `tests/fixtures/` and `selfhost/` (this
parser and the lexer included), and short inline cases for error recovery
(a flow line with no block, a bad `else` line, `when` groups on different
subjects, `ask` after a `:`, `run` without parentheses, indentation at the
top level, unmatched indentation, ...) and for where nodes end (names typed
decomposed, texts with escapes, prompts ending in `\r\n` or at the end of
the file, bad lines at the end of a block, ...), and inline cases with
errors of every code (the test fails if a code of E0001 to E0118 is never
compared). On a mismatch it names the input and the JSON path of the first
difference, with both values, or the errors missing and extra.

```sh
cargo test --test selfhost_parser -- --nocapture   # time per input
```

A second test, ignored by default, breaks copies of the repository's files
at random (lines deleted, repeated, copied or re-indented, words replaced,
brackets, quotes, `:`, white space, tabs, `#`, characters prom does not
know, escapes and integers too large put in or taken out), compares the two
trees and the syntax errors on them, prints how many errors of each code it
compared, and checks that every node of the Rust tree lies inside the node
that holds it:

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
| A value given to a flow took the shape of the input's type: a record lost the fields its type does not declare, so a node of the tree (whose fields depend on its kind) could not be given to a helper flow | Records are open: a record keeps every field when it is given to a flow (`spec/core.md` §4.4, §5.6) | results were made by `read_node` and `read_nodes`; since PROM-64 the nodes are values of the checker's types, which list every field (below), and are made by `read_expr`, `read_statement`, ... |
| A variable that starts as `missing` and gets a value later could not be written directly | It takes the type of the first value it gets, as an optional value (§5.2) | `set alias to missing`, instead of an optional field of a `maybe` record |
| There was no way to read the digits of a text as an integer; `number_of` gives a number | `t as integer` (§5.10) | `text_at`, `place_of` and `integer_value` |
| Giving a long list to a flow checked it item by item at every `run` | A value that already has the input's type is checked once (§5.6) | not used yet: the tokens are still packed into texts (`cursor`) |

## The checker

`checker.prom` is the third step, and the first one that looks at a whole
project: its flow `check` takes the files of a project, each already read
by `lexer.prom` and `parser.prom`, and gives the whole document
`prom check --json` prints ([`spec/diagnostics.md`](../spec/diagnostics.md)):
every problem the Rust checker (`src/check.rs`) reports, with its
severity, code, message, notes, label, file, and the line and column
where it starts and ends, sorted, with repeats left out the same way; the
counts of errors and warnings; and the summary of the modules reported
on: for each flow, the questions it asks, whether it uses the AI, how
many tests it has, and how many of them run offline.

It is written in six files:

- `checker.prom`: the project, its declarations, and the types of the
  tree (below). It collects the names of every file first (types, flows,
  `use` and `knowledge` lines), resolves the types of the fields of
  records and options and of the inputs and results of flows once, then
  checks declarations, walks each flow, checks each test, works out which
  flows use the AI, and finally keeps the modules `prom check` reports on
  (without a `prom.toml`, the file checked and the modules it uses,
  through `use`, `run` and `hand over to`), sorts the problems and makes
  the summary.
- `statements.prom`: the walk through a flow, like `check_flow` in Rust.
  Values cannot be changed in place, so what the walk knows (the names
  made so far and their kind and type, the loops it is in, the questions
  asked, the flows run, the problems found, whether the lines above always
  end the flow, the paths checked with `is not missing`, the options of
  choices with fields known from `when` and `if`) is a `walk` record that
  each flow takes and gives back, changed with `with`
  (`w with ends: yes`). The coverage of `when` groups, `together` and the
  paths that do not end (E0270) are here too.
- `values.prom`: the types of values, like `type_of` and `check_expr` in
  Rust. `type_of` gives back the walk with the type of the value in `ty`;
  `check_expr` checks a value where a type is wanted, so that `[]`, a
  record written out or a bare answer takes its type from there.
- `calls.prom`: the built-in functions (`count`, `part`, `value_or`,
  `sort`, ...), what each takes and gives.
- `offline.prom`: which tests run offline, like `paths` and `paths_stmt`
  in Rust. A test runs offline when it pins with `pretend` every question
  it may reach: on every path for a test that expects a result, on the
  paths to the expected stop for one that expects a stop, and, on a
  question with one pretended answer, only in the `when` branch that
  answer picks (quoted text may name an answer, `node.ask { ... }` and
  `node.done` name an option). A flow run along the way asks its own
  questions, on any of its paths; a flow that runs itself is walked once.
  The bodies of every flow and the names of the project are one `world`
  record, made once and given unchanged to each flow, so it is checked
  against its type once.
- `places.prom`: ranges. Every node of the tree has `end_line` and
  `end_col` (`spec/ast.md` §2.2), so the range of a value, a type or a
  statement is read from its node. Two differences from the node: a range
  of a problem about a statement with a block covers only its first line,
  up to the value that decides it; and one about a record written as a
  block runs on to the next block end after its last token (the start of
  the next line), while the node ends at that last token. The tokens are
  still used for the problems about one word of a line (the name after
  `ask`, an option of `one of`, a document after `with`).

A type is a text: `text`, `number`, `integer`, `yes/no`, `list of ...`,
`table of ...`, `optional ...`, `record /billing ticket 12` and
`choice /billing kind 3` (the module, the name and the line of the
declaration), the answers of an `ask` (`one of 5:30` followed by each
answer after a `\u{1}`: two `ask` lines with the same answers have two
types, as in Rust), `missing`, `nothing` (what a flow with no `gives`
gives) and `unknown`, which fits everywhere so that a problem is reported
once. Texts are compared with `is` and taken apart with `starts_with` and
`part`; `values.prom` has the rules (`assignable`, `same_type`, `shown`).

The tree is read through types. In `checker.prom`, `tree` holds a list of
`declaration`, a choice with fields with one option for each kind of
declaration (`"use"`, `record_type`, `choice_type`, `"knowledge"`,
`"flow"`, `"test"`), each listing the fields the checker reads; the types
of the tree are `type_node`, another choice with fields; the parts of
declarations are records (`field_decl`, `option`, `input`, ...). In
`statements.prom`, `statement` has an option for each kind of line, and in
`values.prom`, `expr` one for each of the 18 kinds of value. These types
list every field of every kind of node, and the parser makes its nodes as
values of them, so the checker reads the parser's tree as it is: on the
typed engines nothing converts it between the two (spec/typed.md §6.7).
A flow reads
the fields of a node in a `when` branch on its kind (`when s is "set":`
and then `s.name`, `when value is "binary":` and then `value.left`), or
after `if value is "record" and value.type is missing`, and `prom check`
checks every such read. Every option has where the node starts and ends,
so those are read without a `when`.

What the project is made of is given to `check` as a `project` record:
the modules (path, short name, file, source, and what `parser.read_of`
gives: tokens, tree and syntax errors), the documents
(`.md` and `.txt` files), every file under the root (for `knowledge`
lines), the root as `prom check` writes it in a note and as the report
shows it, whether there is a `prom.toml`, the file checked, the names of
the models (for `using`), and the problems found while loading the
project (`earlier`, below). Loading the project (finding the root, reading
`prom.toml`, listing the files) is not part of the checker.
`prom check --selfhost` runs `check_sources`: it is given the project and
the text of each file, reads each file with `parser.read_of` (or takes what
an earlier check kept of it, `.prom-cache/selfhost/`) and checks the
project, all in one run, so the tokens and trees go from the parser to the
checker without leaving prom.

### Codes

The prom checker reports every code of the Rust checker, 51 in all:

| Group | Codes | Part |
|---|---|---|
| Names declared twice | E0204, E0210, E0212, E0213, E0214, E0241, E0242, W0245 | 1 |
| Modules and documents | E0201, E0206, E0207, E0231, E0232 | 1 |
| Statements | E0243, E0271, W0271, W0272 | 1 |
| Tests | E0290, E0291, E0292, E0293, E0294, E0295, E0296 | 1 |
| Written types | E0206, E0211, E0257 | 1 |
| The types of values | E0240, E0250, E0251, E0254, E0255, E0256, E0261, E0264, W0280 | 2 |
| Names made in two branches, records, copies, options | E0246, E0247, E0252, E0259 | 2 |
| Calls and questions | E0253, E0244, E0224, E0258 | 2 |
| `when` coverage | E0260, W0262, E0263 | 3 |
| `together` | E0300, E0301, E0302 | 3 |
| Paths that do not end, a test that expects a stop and a result | E0270, E0297 | 3 |

Every occurrence of these codes is reported, wherever the Rust checker
finds it. For `when` groups that includes quoted answers
(`when kind is "needs reply":`), several answers in one branch
(`when kind is question or complaint:`), the order of the answers in
"no `when` for ..." (the order of the choice), `yes`/`no`, text and
numbers (E0263, and then the lines after the group are reached), and a
value handled twice shown as written (an answer as source writes it, a
text in quotes escaped as Rust writes it). A `when` group that does not
handle every value is treated as ending, as in Rust, so it is not also
E0270; a flow with syntax errors in its body is never E0270.

The syntax errors come with the modules, from the prom lexer and parser:
E0001 to E0007 and E0100 to E0118. The prom checker puts them in the
document with its own, in the modules reported on, sorted and counted.

Only the problems found while loading the project come from Rust, as
`earlier`: E0200 (a `.prom` file that cannot be read), E0205 (a file or
folder name that is not a module path) and E0209 (`prom.toml`). They stay
in Rust because loading is: it needs the file system (finding the root,
listing and reading the files), which prom programs do not have beyond
`read_file`, and E0209's message is the TOML parser's own (`toml` crate),
which a TOML parser in prom would have to copy word for word. E0205 alone
would be easy to port, but it is found while listing the files, so it
stays with them.

### How the checker is tested

`tests/selfhost_checker.rs` loads each project as `prom check` does, reads
every file with the prom lexer and parser, runs `check` in-process with an
AI that fails the test if it is ever asked, and compares the document it
gives, written as `prom check --json` writes it, with the one the Rust
checker gave when it was the reference (kept as a hash per input in
`tests/fixtures/golden/checker.txt`, spec/typed.md §6.60), as a whole:
every field of every diagnostic, the counts, and the summary of every
module and flow.
There is no list of codes to compare: a problem missing on either side
fails, whatever its code. Inputs: every `.prom` file under `examples/`,
`tests/fixtures/` and `selfhost/` as `prom check <file>` sees it, every
folder with a `.prom` file or a `prom.toml` as a project, and each error
fixture as a project of its own (as `tests/diagnostics.rs` checks them).

```sh
cargo test --test selfhost_checker -- --nocapture   # time per input
```

A second test, ignored by default, breaks copies of the repository's
files and projects at random (lines deleted, repeated, moved, re-indented,
words replaced by other words of the file or by values of every type and
shape: `2.5`, `missing`, `[1, "a"]`, `{ a: 1 }`, `x is one of 1, 2`, ...)
and compares the documents on them with those kept
(`checker-broken.txt`, for 300 cases of seed 7; other settings are only
checked). It prints how many diagnostics of each code it met, and how many
flows, flows using the AI, tests and offline tests:

```sh
PROM_CASES=3000 PROM_SEED=7 cargo test --release --test selfhost_checker -- --ignored --nocapture
```

### Status

Milestone M5 is complete: on every input, the prom checker gives the same
document as `prom check --json`. All 210 inputs match, whole documents:
905 diagnostics of 68 codes (the 51 of the checker, the rest from the
lexer, the parser and the loader), and the summaries of 4,858 flows
(129 using the AI) and 135 tests (108 offline). `KNOWN_MISMATCHES` is
empty; as for the lexer and the parser, the test fails if an input stops
matching or if a listed one starts to match.

Part 3 added two fixtures: `tests/fixtures/offline`, two modules whose
tests reach questions through `run`, `hand over to`, loops, `together`,
quoted answers and options with fields (every test it counts as offline
passes with `prom test --offline`), and the error fixture `when_shadowed`
for the bug below. The earlier parts added `duplicate_names`,
`empty_choice`, `use_twice`, `ambiguous_names`, `tests_flow`,
`test_without_flow`, `unreached_lines`, `duplicate_first`,
`ambiguous_types`, `question_slugs`, `unchecked_values` and
`unchecked_arguments`.

The randomly broken inputs compared whole documents too, with every code:
42,000 inputs for part 3 (seeds 7, 4242, 12345, 31337, 2026 to 2029 on
the first commit of part 3, then 99, 5, 11, 17, 2030 and 2031 on the
last, 3,000 each), about 320,000 diagnostics of 72 codes (for one seed of
3,000: from 7 E0300 to 5,000 E0253, with 182 E0260, 144 E0270, 32 E0263,
17 E0297 and 10 W0262) and the summaries of 37,600 tests, 27,100 of them
offline. All match. Together with the 41,000 inputs of parts 1 and 2,
that is about 83,000.

Size: `checker.prom` 1,169 lines, `statements.prom` 981, `values.prom`
1,337, `calls.prom` 241, `offline.prom` 290, `places.prom` 266; 4,284
lines in all, about 760 more than part 2 (`places.prom` lost 94 to the
ends of nodes, `values.prom` gained the 120 lines of `expr`). Speed:
checking the selfhost project itself (8 files, 6,600 lines), once the
files are read, takes about 1.0 s in a release build (0.7 s for part 2,
on 5,850 lines); the Rust checker takes 18 ms for the same, whole command
included. The whole test takes about 25 s in a release build, most of it
reading the selfhost files with the prom parser, and 5 minutes in a debug
build; the broken inputs run at about 15 per second in a release build.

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
- Part 2 found four more values that were never looked at: the values
  given to `run billing.g with ...` when more than one module is called
  `billing` (E0206), the value of an input the flow does not have
  (E0253), the fields of a choice written as a record (`mood { ... }`,
  E0250), and the fields of `{ kind: x, ... }` when `x` is not an option
  of the choice with fields wanted there (E0261). Now they are, in both
  checkers (`unchecked_arguments`).
- Part 3 found that a name made in the flow was read as an answer in a
  `when` line: `when m is sad:`, next to `set sad to "x"`, checked as the
  answer `sad`, while the flow compares `m` with the text in `sad` when it
  runs (and `if m is sad` was already E0250). The group looked complete,
  and the flow stopped with "no `when` matched". The prom checker had the
  same bug in its own code: `when callee is name:`, next to a variable
  `name`, checked and never matched. Now such a value is E0261, covers no
  answer and narrows nothing (`when_shadowed`).

In the language, the most costly first. All but one (a record checked
again each time it is given to a flow) are fixed now, and the checker
uses the fixes:

| Gap | What the checker does instead | Suggested fix |
|---|---|---|
| A record type could not hold itself: `stmt has: body: list of stmt` checked, but running a flow with such an input overflowed the stack (the runtime built the input's shape without end). **Fixed**: such types now work everywhere but as the answer of an `ask` (E0258) | Every child of a node is the flat `parser.node` (`kind`, `line`, `col`) | Done: the shape of a record is built once and referred to where it is met again |
| No way to read the fields of a node whose kind is only known while running (no variants, no "this `node` is a `set` node"). **Fixed**: choices with fields (`spec/core.md` §5.13) | Was `{ it: n }.it`, a record written out with no declared type, so every field could be read, unchecked; a misspelt field read as `missing` | Done: `declaration`, `statement`, `type_node` and, with part 3, `expr` (values) are choices with fields, read in `when` branches; no untyped read is left |
| No record update: `walk` has 8 fields, and changing one means writing all 8. **Fixed**: `w with ends: yes` (§5.14) | Was seven helper flows (`report`, `ending`, `with_var`, `into_loop`, ...), about 120 lines | Done: about 30 lines; `ending`, `with_call` and `with_where` are gone, the others are one or three lines |
| A value read from a table is optional, and there is no "or this default"; `add` and `set t[k]` need a variable that is a list or a table, not an optional one. **Fixed**: `x otherwise default` (§5.15) | Was four helper flows that differ only in their types (`list_table`, `text_table`, `flow_table`, `step_table`) | Done: the four flows are gone |
| The tree says where a node starts, not where it ends. **Fixed**: every node of `prom ast` and of `parser.prom` has `end_line` and `end_col` (`spec/ast.md` §2.2) | Was `places.prom` (360 lines) walking the tokens and reading the source again | Done: `places.prom` reads the ends of nodes (266 lines); tokens are left for one word of a line |
| A new record holding a long list is checked item by item each time it is given to a flow, even when the list was checked before | The `scene` (module, tokens, names) is made once per module, and the `world` of offline.prom once per project, never per flow or per call | Let the check of a record skip a list or record already known to have the field's type |
| No integer division. **Fixed**: `a div b` and `a mod b` (§5.15) | Was a binary search over tokens halving with powers of two, made by doubling | Done: `places.token_at` halves with `div` |
| No sort. **Fixed**: `list sorted` and `list sorted by field` (§5.15) | Problems are sorted by a text key (numbers padded to 9 digits) read back with `keys` of a table | Not used: the table also leaves out a problem found twice, which `sort` alone does not |
| `flow`, `test`, `ask`, `knowledge` and `stop` cannot be names, though they name what a checker looks at | `decl`, `question`, `declared`, `after` | none needed; worth knowing |

### What part 2 showed

The language, for a program of this size (3,500 lines of checker):

- **A name has one type in the whole flow.** `type_of` sets `t` to a
  resolved type (a record) in one branch and to a type (text) in another;
  the second is E0250. Names are renamed per branch (`item`, `table_type`).
  Block-scoped `set` would remove that.
- **`if x is missing: finish` does not narrow what follows.** After it,
  `x.inputs` is still W0280, so `check_run` reads
  `found otherwise { inputs: [], ... }` with a record nobody uses.
- **One result per flow.** Typing a value finds a type and problems, and
  may run flows (for `uses_ai`); every typing flow gives back the whole
  walk with the type in its `ty` field, and the caller reads `now.ty` on
  the next line.
- **Values are untyped.** They stay `parser.node`, read with
  `{ it: value }.it`: 36 reads whose fields are not checked. A choice with
  fields for the 20 kinds of value would check them; it is the next step
  for the tree. (Done in part 3: `values.expr`.)
- **Types are text.** `optional list of record /a ticket 3` is compared
  with `is` and taken apart with `starts_with` and `part`, with a
  separator (`\u{1}`) for the answers of an `ask`. A recursive choice
  with fields would say more, but would be compared field by field.
- **`run` in a call needs parentheses**: `count((run option_fields with
  ...))`, `text_of((run made_line with ...))` (E0117).
- **No constants and no early exit from a loop**: the list of built-ins is
  a flow, and a search through choices uses a flag (`owner is ""`).

### What part 3 showed

The language, for a program of this size (4,300 lines of checker):

- **A bare answer and a name look the same.** In `when value is name:`,
  `name` is the option `name` unless a value of that name was made, and
  the checker used to read it as the option either way, while the runtime
  read the value (fixed, above). Options that are keywords or the names of
  types must be quoted anyway (`"integer"`, `"text"`, `"missing"`), so
  `values.prom` quotes every option it compares with: `when value is
  "binary":`.
- **`when` on a choice must cover every option.** Most flows on values
  care about one or two kinds, so they end with `otherwise:` and a line
  that does nothing (`set out to out`): there is no empty statement.
  `if value is "record" and value.type is missing` narrows as well and
  needs no `otherwise`, but `if value is not "binary": finish` does not
  narrow what follows, as for `missing`.
- **No sets.** The questions a path reaches are lists joined by a
  `union` flow that looks each one up; tables of `yes/no` serve elsewhere.
- **Only lists and records are checked once.** A table given to a flow is
  checked again at every `run`, so the bodies of all flows, a table, sit
  in a `world` record made once.
- **Rust's formats are not prom's.** `2.0 as text` is `2.0`, Rust writes
  `2`; Rust's `{:?}` escapes control characters as `\u{1}`, and there is
  no built-in for the number of a character, so `values.debug_text`
  compares with `character of n` for each control character. Rust also
  escapes accents written on their own (`\u{301}`) and writes very large
  numbers without exponents; the prom checker does neither. No input
  shows them: it would take a `when` on text handling twice a text that
  starts with a lone accent, or a number like `1e21` written out in full.

## `prom check --selfhost` (milestone M6)

This section and the next ones tell how the front end written in prom
took over, step by step, and keep the commands of each step as they were.
Since PROM-123 (spec/typed.md §6.62) it is the only front end: the Rust
lexer, parser and checker are gone, `--rust-frontend` and
`--selfhost=compare` are refused, and `--selfhost` is still taken and does
nothing.

The lexer, the parser and the checker are built into `prom`
(`src/selfhost.rs`, with `include_str!`), loaded from memory once per
process, and run on the interpreter:

```sh
prom check --selfhost examples/support       # same output as prom check
prom check --selfhost --json examples/support
prom check --selfhost=compare selfhost       # both checkers; exits 1 if they differ
```

`prom check --selfhost` loads the project as `prom check` does (in Rust),
reads each file with `parser.read_of`, gives the project to
`checker.check` on a thread with a large stack, with an AI that refuses
every question, and prints the document it gives: as it is for `--json`;
for people, each diagnostic is turned back into a span (line and column
to offsets) and shown by the usual renderer, then the summary of the
modules and the counts, with the same exit code. `--selfhost=compare`
runs both checkers and prints `same:` or each difference, and how long
each took. CI runs it on every example and on `selfhost/`, and
`tests/cli.rs` checks that `--selfhost` prints byte for byte what
`prom check` prints, `--json` included, on a project with syntax and
checker errors. On every file, project and error fixture of the
repository, the outputs of both are the same (84 targets, human and
JSON).

### Status

M6 is complete. The prom lexer and parser report every code of the Rust
ones, and the comparisons cover them:

- `tests/selfhost.rs` compares the lexer's errors on every file and on
  inline cases for each code (118 errors on 159 inputs).
- `tests/selfhost_parser.rs` compares the errors of the lexer and the
  parser with the trees, on every file and on inline cases, and fails if a
  code of E0001 to E0118 is never compared. Its random breakage now also
  puts in tabs, characters prom does not know, escapes, `#` and integers
  too large: 12,000 broken inputs (seeds 7, 99, 12345 and 2026, 3,000
  each), about 26,600 syntax errors of all 21 codes, all matching.
- `tests/selfhost_checker.rs` no longer gives the prom checker any syntax
  error: all 210 inputs match, and so do 6,000 randomly broken projects
  and files (seeds 7, 99, 4242 and 12345, 1,500 each), with about 11,300
  syntax errors among their 47,200 diagnostics.

Writing it found one difference, in the parser's chunks (above): a bad
line followed by an indented block that the Rust parser skips with it. And
`prom check` used to list the same problem twice when another one at the
same place came between them; it now orders problems at one place by
code, end and message, as the document does.

Speed (release build, whole command, best of five):

| Target | `prom check` | `prom check --selfhost` |
|---|---|---|
| `examples/support` (3 modules, 100 lines) | 3 ms | 20 ms |
| `selfhost/` (8 modules, 6,700 lines) | 15 ms | 0.75 s |

On a small project most of the time is loading the selfhost project
itself from the sources built in (about 10 ms: the Rust lexer and parser
on its 6,700 lines); it is kept for the rest of the process, so a
process that checks several projects pays it once. On `selfhost/` it is
the prom parser (about 0.6 s for the 8 files) and the prom checker
(about 0.13 s). A debug build is about ten times slower.

### The default

Since PROM-122 (spec/typed.md §6.55) the front end written in prom is the
default of `prom check`, `run`, `test`, `replay`, `serve`, `build` and
`lsp`, compiled into `prom` when it is built (§6.50), within about 0.5 ms
of the Rust one on a warm command. The Rust lexer, parser and checker
were kept for one release, as a fallback (`--rust-frontend`,
`PROM_FRONTEND=rust`) and as the oracle of `--selfhost=compare`, while the
rest moved: the types lowering needs (spec/typed.md §6.56), `prom build`
and `prom fmt` (§6.58, §6.61), the playground (§6.59), `prom tokens` and
`prom ast` (§6.60). PROM-123 removed them (§6.62); what they gave is kept
in `tests/fixtures/golden/`, which the tests compare the front end written
in prom with. Loading the project (E0200, E0205 and E0209 need file
system access and a TOML parser with the same messages) stays in Rust.

## `--selfhost` on `prom run`, `prom test` and `prom serve`

The front end written in prom now drives the commands that run programs,
not only `prom check`:

```sh
prom run --selfhost examples/reply/reply.prom "Is size M in stock?"
prom test --selfhost --offline examples/support
prom serve --selfhost examples/support
prom test --selfhost=compare --offline examples/support   # both front ends first
```

With `--selfhost`, the project is loaded as for `prom check --selfhost`
(finding its files and reading `prom.toml` stay in Rust), and no file of
it is read by the Rust lexer or parser: `parser.read_of` reads each one and
`checker.check` checks the project. When the prom checker finds errors,
they are printed as `prom check` prints them, followed by the usual
`cannot run:` line, and nothing runs. Otherwise the tree of each module is
the prom parser's, read back into the Rust tree (`src/ast_read.rs`), and
from there everything is as without the flag: lowering, the virtual
machines or the native engines, the tests, the traces and the server. The output and the exit code are the same, byte for byte.
`prom check --selfhost` no longer reads the project with the Rust parser
either; it never used its trees.

`--selfhost=compare` reads and checks the project with both front ends and
compares the two checkers' documents (as `prom check --selfhost=compare`
does) and the tree of every module, span for span. It prints `same:` or
`differ:` with each difference on stderr, so the output of the run on
stdout stays the same; on a difference it exits with 1 without running.
CI runs `prom test --selfhost=compare --offline` on every example and on
`selfhost/`.

### Reading the tree back

The `prom ast` format has where every node starts and ends, but the Rust
tree keeps more places: the span of every name, of each part of a dotted
name, of a node's last token, of an `ask`'s prompt, and, for a record
written as a block, the end of its block. The runtime shows them in its
errors and traces, so they must be right. They come from the tokens the
prom lexer gives (`read_of` returns them with the tree): each token starts
at its line and column, and ends where the Rust lexer would stop reading
it, measured in the source. `spec/ast.md` §7 lists where each place is
found. Nothing in the format had to change.

`tests/selfhost_tree.rs` reads the prom tree of every `.prom` file under
`examples/`, `tests/fixtures/` and `selfhost/` (error fixtures and broken
lexer samples included, 115 files) and 8 inline cases (records written as
blocks, nested and at the end of a file with no final newline, `add`
blocks, test blocks, decomposed names, escapes, `ask` lines with every
part, `\r\n` and a byte order mark, syntax errors inside blocks), and
compares it with the Rust parser's tree, spans included: since
spec/typed.md §6.60 with the one kept when the Rust parser was the
reference (`tests/fixtures/golden/trees.txt`, the tree written with
`{:#?}`, hashed). Its ignored second test breaks copies of those files at
random, as `tests/selfhost_parser.rs` does, and compares the trees
recovered: before §6.60, 12,000 inputs (seeds 7, 99, 12345 and 2026, 3,000
each) against the Rust parser, all the same; since, 300 of seed 7 against
`trees-broken.txt`.

```sh
cargo test --test selfhost_tree -- --nocapture
PROM_CASES=3000 PROM_SEED=7 cargo test --release --test selfhost_tree -- --ignored --nocapture
```

`tests/cli.rs` checks that `prom run` and `prom test` print the same with
`--selfhost` and `--selfhost=compare` (results, stops, checker errors,
syntax errors), `tests/serve.rs` that `prom serve` lists and runs flows
the same, and `tests/engines.rs` that, on every engine, the tests of every
example and of `selfhost/` give the same outcomes on the prom trees.

### Speed

`prom test --offline`, release build, whole command, best of five (the
`--no-cache` column, best of three, reads every file with the prom parser
again; otherwise what it gives is kept in `.prom-cache/selfhost/`):

| Target | `prom test` | `--selfhost` | `--selfhost --no-cache` |
|---|---|---|---|
| `examples/reply/reply.prom` | 4 ms | 16 ms | 24 ms |
| `examples/shop/shop.prom` | 5 ms | 17 ms | 24 ms |
| `examples/support` | 5 ms | 17 ms | 28 ms |
| `examples/invoice` | 5 ms | 17 ms | 27 ms |
| `examples/review/review.prom` | 4 ms | 15 ms | 23 ms |
| `examples/email-triage/email-triage.prom` | 5 ms | 17 ms | 24 ms |
| `examples/invoice-check/invoice-check.prom` | 4 ms | 16 ms | 25 ms |
| `examples/moderation` | 5 ms | 16 ms | 26 ms |
| `examples/faq-bot/faq-bot.prom` | 4 ms | 15 ms | 23 ms |
| `selfhost` | 14 ms | 180 ms | 565 ms |

On the examples, about 10 ms of the difference is loading the selfhost
programs themselves (the Rust parser on their 7,000 lines, from the parse
cache when it can); the prom checker and reading the trees back take the
rest. Reading a tree back is a small part of it on the examples (well
under a millisecond each); on `selfhost/` it is about 15 ms per 2,000
lines (about 70 ms of the 180 ms), half of it turning the prom values of
the tokens and the tree into JSON first. Reading the values directly would
save that half.

## Every command (PROM-48)

Every command that reads a program can now use the front end written in
prom, with the same flags and the same promise: the output and the exit
code are those of the default path, byte for byte, and `--selfhost=compare`
says `same:` or `differ:` on stderr.

```sh
prom run --selfhost examples/support/support.prom --estimate --input '{}'
prom test --selfhost=compare --estimate examples/support
prom replay --selfhost .prom-traces/<trace>.json
prom build --selfhost examples/reply/reply.prom -o reply
prom lsp --selfhost
```

- **`--estimate`** (on `prom run` and `prom test`) follows a flow into the
  flows it runs or hands over to. With `--selfhost`, those come from the
  checker written in prom too: its flow `calls_of` gives, for each flow,
  the flows it runs, in the order they are written, as `<module> <flow>`
  (the part of `check` that walks the declarations and flows is the flow
  `walk`, shared by both). `--selfhost=compare` compares them with the
  Rust checker's as well, and its `same:` line says `trees, calls and
  document`. This runs the prom checker a second time; with the cache on,
  the files are not read again.
- **`prom replay`** loads the traced program with the front end asked for,
  and replays the trace on its trees.
- **`prom build`** compiles the flows of the trees of the parser written in
  prom. The executable is the same program either way: it carries the
  project's files and loads them with the Rust front end when it starts
  (it has no other), which gives the same trees, so each flow finds its
  compiled code by the same fingerprint.
- **`prom lsp --selfhost`** (or `"selfhost": true` in the client's
  `initializationOptions`): diagnostics come from the prom checker, and the
  trees that go to definition, hover, symbols and completion read come
  from the prom parser. The server keeps what the prom parser gave for
  each text it has seen (and forgets the texts no open project has any
  more), so after a keystroke only the edited file is read again; the
  checker runs on the whole project, as the Rust one does. A file the prom
  parser's tree cannot be read back from (it has syntax errors the tree
  cannot hold) keeps an empty tree: its problems are reported, its names
  are not shown.

`tests/cli.rs` checks each command against the default path, with both
flags; `src/lsp/tests.rs` checks that `prom lsp --selfhost` sees the same
problems, focus and trees as `prom lsp` on every example and on a file cut
at every seventh byte as it is typed, and that a server publishes the same
diagnostics edit after edit; `tests/lsp.rs` drives `prom lsp --selfhost`
over stdio.

### Speed

Whole command, release build, best of five:

| Command | Rust front end | `--selfhost` | `--selfhost --no-cache` |
|---|---|---|---|
| `prom run support.prom --estimate` (`examples/support`) | 15 ms | 37 ms | 36 ms |
| `prom test --estimate` (`examples/support`) | 15 ms | 30 ms | 36 ms |
| `prom test selfhost --estimate` | 24 ms | 168 ms | 484 ms |
| `prom build reply.prom` (`examples/reply`) | 63 ms | 74 ms | 79 ms |

`prom lsp --selfhost`, the time to check again after a keystroke (median
of five, release build, `src/lsp/tests.rs`, `recheck_latency_selfhost`):

| File | `prom lsp` | `prom lsp --selfhost` |
|---|---|---|
| A lone file of 2,000 lines (100 flows that ask, branch, loop and run each other) | 1.8 ms | 44 ms |
| `selfhost/parser.prom` (2,061 lines) in the selfhost project (8 files, 7,200 lines) | 7 ms | 103 ms |

```sh
cargo test --release --lib lsp::tests::recheck_latency_selfhost -- --ignored --nocapture
```

On a lone file of 2,000 lines it answers well within a keystroke. In a
project of 7,200 lines it is at the edge (about 100 ms, to read the edited
file with the prom parser and check the whole project with the prom
checker), so `prom lsp` stayed on the Rust front end and its
parse cache by default, and `--selfhost` was a setting to choose. The
selfhost programs compiled ahead of time (PROM-49) brought it under: since
spec/typed.md §6.55 the front end written in prom is the default of
`prom lsp` too, and since §6.62 the only one.

## `prom fmt` (M10)

`fmt.prom` is `prom fmt`'s rewriting, moved from Rust (`src/fmt.rs`,
spec/typed.md §6.65), with the same output byte for byte. `format_of`
takes the text of a file and gives it back rewritten, with what was left
for a person, in two passes: a `run` inside a larger value moved to a line
of its own (`hoisted`), then old calls, symbols and lists written as
phrases and words (`phrased`). Both work on what `parser.read_of` (or
`parser.lenient_read_of`, for a `run` inside a value) reads of the file,
as it reads it: its tree, and its tokens, from which `page_of` finds where
each token that holds text starts and ends (the parentheses around a
value are no node of the tree). Every change is a range of characters and
its new text, made at the end (`applied`), so comments and layout stay.

```sh
prom run selfhost/fmt.prom --flow format_of --input '{"source": "set a to count(l)\n", "typed": false}'
```

What stays in `src/fmt.rs` is what prom has no words for yet: finding the
files of a target, reading and writing them, running files on threads of
their own, and the types of a project. A file whose second pass asks
whether a value is a list (`part(...)`, `item(...)`, `l[i]`) waits after
its first (`waiting`); `src/fmt.rs` checks the project once, as the first
pass left it, and runs `phrased_of` with the types the checker gave the
file's flows. Where the checker said `unknown` and the Rust side works out
more on its own trees (`Types::finish_flow`), the file waits once more and
`phrased_with` takes the values Rust found to be lists, so the answer is
always the one lowering would take.

`tests/fmt.rs` compares what `prom fmt` gives, on stdin, file by file and
folder by folder, with what the Rust version gave, on every `.prom` file of
the repository and on programs in the retired forms.

## `prom lsp`'s answers (M10)

`lsp.prom` is what the language server answers, moved from Rust
(`src/lsp/analysis.rs`, spec/typed.md §6.68), with the same answers place
for place: `definition_at`, `hover_at`, `symbols_of` and `completion_at`.
Each takes the project as it was last checked (`workspace`: every module
with what `parser.read_of` read of it, the project's documents and
models, and what `prepared_of` worked out once for the check), the module
asked about and a place in it (a line and a column in characters, as one
number). It works on the parser's trees and tokens as
the parser made them: a node has where it starts and ends, and the name
inside it is the token the reader of the tree counts there (`real_after`),
which ends where `token_end` measures it in the text. Types are worked out
as far as the tree tells (`infer`), never by the checker, and nothing is
reported: `prom check` stays the only source of problems. A file with
syntax errors whose tree the Rust side could not read back had no names to
show, and still has none (`prepared_of`, with `fmt.unreadable`).

What stays in Rust (`src/lsp/`) is the protocol: the messages over stdin
and stdout, the open files and their unsaved text, when to check again,
the diagnostics, and positions (a line and a column counted in UTF-16, as
the editor counts them) turned into places and back. `src/lsp/answers.rs`
runs the flows and builds the protocol's answers from what they give.

## `--estimate` (M10)

`estimate.prom` is what `prom run --estimate` and `prom test --estimate`
work out, moved from Rust (`src/estimate.rs`, spec/typed.md §6.69), with
the same output byte for byte. `asks_of` takes the project as the checker
takes it (`checker.project`), the models of `prom.toml` and where each
estimate starts (a flow, the names of the values given before the run, the
questions a test pretends), finds the flows each flow runs with
`checker.calls_of` (`asks_with` takes them as an executable made by
`prom build` carries them), and gives every question that can be reached:
its model, whether it is in a loop, its prompt, the documents it is given,
the values it is about and whether they are known before the run, the
schema of its answer and the smallest answer of that shape. The schema is
built from the trees as the runtime builds it (`shape_of`, a record met
again inside itself pointing back to the one around it) and written as
`serde_json` writes it (`schema_text`: keys sorted, `$defs` for a record
met again), with their tokens (characters ÷ 4, rounded up).
`estimate_of` adds to those the tokens of what Rust wrote of each question
(its `system` parts and its input, as counts of characters), and adds them
up per model with the price table of each provider.

What stays in Rust (`src/estimate.rs`) is what prom has no words for: the
documents' text (files) and the values given before the run (JSON, from
`--input` or a test), written as a run sends them and counted in
characters, and the price tables the providers give (programs, answering
in JSON). `src/cli/mod.rs` prints.
`estimate::tests` checks that the schema written here is the one a run
sends, on every question of the examples and the test fixtures.

## What `prom check` prints (M10)

`output.prom` is what `prom check` prints, moved from Rust (`src/diag.rs`,
`src/cli/mod.rs` and `src/check_json.rs`, spec/typed.md §6.71), with the
same output byte for byte. `check_shown` runs `checker.check_sources` and
prints its report in the same run: with `json`, the document of `prom
check --json` (`json_text`: the keys in the documented order, two spaces
a level, texts escaped as `serde_json` escapes them); otherwise
`check_text`, each problem the way compilers show one (`shown_of`: the
file and place, the line, `^` under the range or to the end of the line,
the label, the notes, in terminal colors when asked), then the summary of
the modules and their flows and the counts (`summary_of`). The problems
are put in the order the project loaded its files, by place, code, end and
message, the same problem found twice shown once (`in_order`); a place is
read the way the file's lines and columns stand for it (`placed_in`: a
column past the end of its line goes on into the next ones, a place past
the end of the text is its end). `prom run`, `test`, `build`, `serve` and
`replay` print a project's errors with `check_text`, `prom tokens` and
`prom ast` a file's with `problems_text`, and the browser playground its
Check with `check_text`.

What stays in Rust (`src/output.rs`) is what is not printing: whether the
terminal wants colors (`stderr` is a terminal and `NO_COLOR` is not set),
each file's path as a problem shows it (relative to the current folder
when it is inside it, as the system writes paths), and writing the texts
to standard error and output.

## What `prom tokens` and `prom ast` print (M10)

`dump.prom` prints the lexer's tokens (`prom tokens`, spec/tokens.md) and
the parser's tree (`prom ast`, spec/ast.md), moved from Rust
(`src/tokens.rs` and `src/ast_dump.rs`, spec/typed.md §6.73), with the
same output byte for byte. `tokens_shown` and `ast_shown` read the file
with `lexer.lexed_of` or `parser.read_of` and write what is printed in the
same run, so neither the tokens nor the tree cross into Rust: each token a
line with its keys in a fixed order, the tree with two spaces a level and
each node's keys in the order of spec/ast.md. What is printed is made of
pieces added to one list in place and joined once. A value whose first
field is a value (`a + b`, `name of x`, a call) is written down that value
in a loop rather than by a flow running itself, so a chain of any length is
printed. A text is written in quotes as it is unless it has a character
JSON escapes that the file can put in a text (`escapes_of`: a `"`, the
control characters the file has, and `\`, `\n`, `\t`, `\r` or any of
them when the file has escapes); then `output.quoted` writes it.

Rust (`src/cli/mod.rs`) reads the file, writes the text to standard output
and the problems with `output.problems_text`, and gives the exit code.

## Lowering's types (PROM-169)

`lower.prom` is the first part of lowering written in prom (spec/typed.md
§6.82): what `src/prom_types.rs` and `Types::finish_flow` work out before
the TIR of a flow is made. `flow_types` takes the text of each module and
the checker's `typing` (each flow's log of types, by place), reads each
module again with `parser.read_of`, and gives `bytes`:

- the type table, interned in the order the log is replayed, with the
  fields of each record type and the options of each choice with fields,
  written as the typed program starts (spec/tir-codec.md §4);
- for each flow, the type of each value and each `ask`, its inputs and
  what it gives, whether it is unsound, and what definite assignment and
  the joins of the variables found (`Types::finish_flow`): the type of
  each variable, the names it makes, the values that may be read unset,
  the statements that make a variable that may be unset, and what each
  `run` and each handover sets.

Values and statements are named by their place in the order a walk of
the flow's body meets them (the order `lower.rs` numbers them in), the
same in the parser's tree and in the Rust tree read from it. The format
is in spec/tir-codec.md §9. `PROM_LOWER=prom` lowers with these types,
`compare` works them out both ways and stops at the first difference;
`rust`, the default, does not run `lower.prom`.

