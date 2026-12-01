# selfhost: prom written in prom

prom's compiler is going to be rewritten in prom, keeping Rust only as the
runtime kernel. This folder holds the parts written so far.

| File | What it is |
|---|---|
| `lexer.prom` | The lexer: cuts the text of a `.prom` file into tokens |
| `parser.prom` | The parser: builds the tree of a file from the lexer's tokens |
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
a record with `node`, `line` and `col`, then its own fields.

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
  token is, in 9 characters; its line, column and where its text is, in 28
  digits; and the texts of all tokens one after the other. A list given to
  flows again and again is now checked once (`spec/core.md` §5.6).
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
top level, unmatched indentation, ...). On a mismatch it names the input and
the JSON path of the first difference, with both values.

```sh
cargo test --test selfhost_parser -- --nocapture   # time per input
```

## Status

All 88 inputs match: 66 files (14 of them with syntax errors on purpose)
and 22 inline cases. `KNOWN_MISMATCHES` in the test is empty; as for
the lexer, the test fails if an input stops matching or if a listed one
starts to match. Besides the test, about 2,800 randomly broken copies of the
repository's files (lines deleted, repeated or re-indented, words removed,
added or replaced) were compared the same way while writing the parser; all
matched.

`prom ast` changed in one place for it: the field of a `test` node naming its
flow is now `flow_name`, since `flow` is a keyword and cannot be a field name
in prom.

Speed: `parser.prom` (72 KB, about 17,000 tokens) parses itself in about
0.24 s in a release build and 3 s in a debug build, lexing included. The
whole test takes about 0.4 s in a release build and 5 s in a debug build.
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

## Next steps

The checker, written in prom, on top of this tree. Its reference is
`prom check --json`, documented in
[`spec/diagnostics.md`](../spec/diagnostics.md): every diagnostic with its
code, severity and position (columns in characters, as in `prom tokens`),
and the project summary, in a fixed order. The prom checker will be compared
with it on code, severity and position, and on the message where practical
(`tests/diagnostics.rs` already runs it on every file here). A checker looks names
up all the time (the type of each variable, the fields of each record), so
the language now has lookup tables, `table of T` (`spec/core.md` §5.12),
and the parser reads them. The parser's tokens could
also go back to being a list of records, now that a list is checked once.
