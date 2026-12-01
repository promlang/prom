# selfhost: prom written in prom

prom's compiler is going to be rewritten in prom, keeping Rust only as the
runtime kernel. This folder holds the parts written so far.

| File | What it is |
|---|---|
| `lexer.prom` | The lexer: cuts the text of a `.prom` file into tokens |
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
names are compared in) and `character_of` (prom texts have no escape for a
carriage return or a byte order mark).

Speed: the whole test takes under a second in a debug build. `lexer.prom`
itself (17 KB, about 3,000 tokens) lexes in about 0.3 s in a debug build and
0.05 s in a release build, and the time grows linearly with the size of the
file.
