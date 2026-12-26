# Token dump format (`prom tokens`)

`prom tokens <file.prom>` prints the tokens the lexer reads from one file: the
lexer written in prom (`selfhost/lexer.prom`), printed by
`selfhost/dump.prom` (spec/typed.md §6.73). The output of the Rust lexer
(`src/lexer.rs`, removed after prom 0.16, spec/typed.md §6.62), when it was
the reference, is kept for every `.prom` file of the repository in
`tests/fixtures/golden/` (`tests/golden.rs`, spec/typed.md §6.60), and the
lexer written in prom is tested against it.

This document describes the format and the exact lexing rules. They were
written from what the Rust lexer did, including its odd corners; where the
behavior is surprising it is called out as a **quirk**. When the lexer
changes, this file changes with it.

## 1. Output

- One JSON object per line ([JSON Lines](https://jsonlines.org)), in source
  order. The last line is always the `eof` token.
- Each object has exactly four keys, always in this order and with no spaces:

  ```json
  {"kind":"name","text":"ticket","line":3,"col":9}
  ```

  | Key | Type | Meaning |
  |---|---|---|
  | `kind` | string | One of the kinds in §2 |
  | `text` | string | What the token means (see §2); `""` for layout tokens |
  | `line` | integer | 1-based line of the token's first character |
  | `col` | integer | 1-based column of the token's first character, in Unicode characters (§3) |

- Output is UTF-8. Non-ASCII characters are written as themselves, not as
  `\u` escapes. Inside `text`, `"` and `\` are escaped as `\"` and `\\`;
  newline, carriage return, tab, backspace and form feed as `\n`, `\r`, `\t`,
  `\b`, `\f`; other control characters below U+0020 as `\u00xx` (lowercase
  hex). Nothing else is escaped. Comparisons should parse each line as JSON rather
  than compare bytes, but the bytes are stable too.
- Problems found while lexing (bad characters, tabs, unterminated strings, ...)
  are printed to **stderr** in the normal diagnostic format and the exit code
  is 1. The tokens are still printed to stdout: the lexer always recovers and
  always ends with `eof`. Exit code 2 means the command itself was misused (no
  file, file cannot be read).

## 2. Kinds

There are eleven kinds.

| `kind` | `text` | Example source | Example `text` |
|---|---|---|---|
| `keyword` | the keyword's spelling | `ask` | `"ask"` |
| `name` | the name, NFC-normalized | `chủ_đề` | `"chủ_đề"` |
| `text` | the string literal's value, escapes applied, without the quotes | `"Hi \"you\""` | `"Hi \"you\""` (i.e. `Hi "you"`) |
| `integer` | the digits as written, `_` removed | `1_000` | `"1000"` |
| `number` | the decimal number as written, `_` removed | `2.50` | `"2.50"` |
| `symbol` | the symbol | `->` | `"->"` |
| `prompt` | the whole verbatim prompt block (§5) | an indented block under `ask ...:` | `"Classify the message."` |
| `newline` | `""` | end of a logical line | `""` |
| `indent` | `""` | a line indented deeper than the block it is in | `""` |
| `dedent` | `""` | a block ends | `""` |
| `eof` | `""` | end of the file | `""` |

### 2.1. `keyword`

Exactly these 30 words, case-sensitive, are keywords:

```
use flow ask set add if else when otherwise for finish stop test pretend
expect knowledge and or not is yes no true false missing together repeat
break ensure wait
```

The last three, `break`, `ensure` and `wait`, have no meaning yet: they are
reserved for future use ([`stability.md`](stability.md) §4.3). They are
`keyword` tokens all the same, so giving one a meaning later changes no
token. The parser rejects them wherever they appear (E0102).

A word is checked against this list **after** NFC normalization. Anything
else is a `name`, including words that read like keywords in the grammar but
are matched by the parser by spelling: `as`, `gives`, `answer`, `one`, `of`,
`with`, `to`, `each`, `in`, `has`, `text`, `number`, ... Those are `name`
tokens. `Use`, `ASK` are names too.

### 2.2. `name`

- Starts with `_`, an ASCII letter, or a non-ASCII character that is
  alphabetic (Unicode `Alphabetic`).
- Continues with `_`, any alphanumeric character (Unicode `Alphabetic` or
  `Numeric`), or a combining mark (Unicode `Mark`, so names typed decomposed,
  NFD, stay whole).
- `text` is the name in NFC. `chu` + U+0309 + `_` ... typed decomposed gives
  the same `text` as the composed `chủ_...`.
- **Quirk:** a non-ASCII digit (e.g. `٣`) cannot start a name (it is an
  unexpected character, E0001), but can appear inside one (`x٣` is one name).

### 2.3. `text` (string literals)

- Starts and ends with `"` on the same line.
- Escapes: `\"` → `"`, `\\` → `\`, `\n` → newline, `\t` → tab, `\r` →
  carriage return, and `\u{X}` → the Unicode character with the hex number
  `X`. `X` is 1 to 6 hex digits (`0-9`, `a-f`, `A-F`) and must name a Unicode
  scalar value: at most `10FFFF`, and not a surrogate (`D800` to `DFFF`).
  `\u{0}` is allowed. Nothing else.
- **Quirk:** a `\u` escape that is not valid (`\u{}`, `\u{110000}`,
  `\u{D800}`, `\u{12g}`, `\u{1234567}`, `\u41`, a `{` never closed) is an
  unknown escape: E0007, and only the `\` and the `u` are dropped. The rest
  is read as ordinary text: `"\u{zz}"` gives `"{zz}"`. The `}` is looked for
  anywhere after the `{`, so `"\u{41" + "}"` is not valid either (the digits
  would include `"`).
- **Quirk:** an unknown escape such as `\q` is reported (E0007) and both
  characters are dropped from the value: `"a\qb"` gives `"ab"`.
- **Quirk:** a string not closed before the end of the line is reported
  (E0006); the token is still produced with the characters read so far, and
  the line's `newline` token follows as usual.
- **Quirk:** a `\` that is the last character of a line escapes the line
  break: it is an unknown escape (E0007), both characters are dropped, and
  the string goes on on the next line. That line gets no indentation
  handling, like a line inside brackets, and the tokens after the closing
  `"` keep their real line and column. `"ab\` + newline + `cd"` is one
  `text` token `"abcd"`. At the very end of the file the `\` is dropped and
  the string is unterminated.

### 2.4. `integer` and `number`

- Start with an ASCII digit and continue with ASCII digits and `_`.
- A `.` makes it a `number` only if it is followed by an ASCII digit, and only
  once: `1.2.3` is `number "1.2"`, `symbol "."`, `integer "3"`. `1.` is
  `integer "1"`, `symbol "."`.
- `text` is the source spelling with every `_` removed: `1_000` → `"1000"`,
  `1_` → `"1"`, `2.50` → `"2.50"`, `007` → `"007"`. It is not re-printed from
  the parsed value.
- There is no sign; `-3` is `symbol "-"`, `integer "3"`.
- Digits directly followed by letters are two tokens: `2abc` is
  `integer "2"`, `name "abc"`.
- **Quirk:** an integer that does not fit in a signed 64-bit integer is
  reported (E0005) but still emitted with its digits as `text`.
- Because there is no sign, the digits must fit on their own:
  `9223372036854775807` is the largest integer literal, and
  `-9223372036854775808` is E0005 like `9223372036854775808` alone. The
  least integer is written `-9223372036854775807 - 1`.

### 2.5. `symbol`

The full set, longest match first:

```
->  >=  <=  ==  !=
(  )  [  ]  {  }  ,  :  .  >  <  =  +  -  *  /  ?
```

A `!` not followed by `=` is an unexpected character (E0001) and produces no
token. Any other unexpected character (e.g. `@`, `;`, a non-breaking space)
also produces no token, only E0001.

### 2.6. `newline`, `indent`, `dedent`, `eof`

Described with the layout rules in §4.

## 3. Line and column

- `line` and `col` are those of the token's **first character**, 1-based.
- Lines are separated by `\n` only. A `\r` before `\n` is an ordinary
  (ignored) character of the line, so it is counted in columns.
- `col` counts Unicode scalar values (Rust `char`s, code points) from the
  start of the line, in the **raw source** (before any normalization). It does
  not count bytes or grapheme clusters: a name typed decomposed (`u` +
  U+0309) takes two columns per accented letter, and the tokens after it on
  the same line are shifted accordingly.
- **Quirk:** a UTF-8 byte order mark at the start of the file is skipped by
  the lexer but still counted as one character, so the first token of line 1
  is at `col` 2 in a file with a BOM.
- Positions of the layout tokens:
  - `newline` (end of a line): the position of the `\n` character.
  - `newline` added at the end of a file that does not end with `\n`: the end
    of the file.
  - `indent`: column 1 of the line that is indented deeper.
  - `dedent`: the first non-space character of the line that closes the
    block(s). Dedents at the end of the file are at the end of the file.
  - `prompt`: column 1 of the first line after the `ask ...:` header
    (indentation included; see §5).
  - `newline` after a prompt: the end of the prompt's last non-blank line,
    i.e. the position of that line's `\n`, or the end of the file.
  - `eof`: the end of the file. For a file ending in `\n`, that is
    `line` = number of lines + 1, `col` 1. An empty file gives a single
    `{"kind":"eof","text":"","line":1,"col":1}`.

## 4. Structure mode: lines and indentation

Everything outside a prompt block is read in structure mode.

- `#` starts a comment that runs to the end of the line. Comments produce no
  token.
- Spaces, `\t` and `\r` between tokens are skipped.
- A line that is empty, only whitespace, or only a comment produces no token
  at all: no `newline`, no `indent`/`dedent`.
- **Logical lines.** While at least one `(`, `[` or `{` is open, `\n` does not
  end the line: it produces no `newline`, and the next physical line's
  indentation is ignored (no `indent`/`dedent`). The logical line ends at the
  first `\n` after all brackets are closed. Unbalanced closing brackets never
  make the depth negative.
- **Indentation.** At the start of each logical line, the indentation width
  is counted: a space counts 1, a tab counts 4 and is reported (E0003), a `\r`
  counts 0. The lexer keeps a stack of widths starting at `[0]`.
  - Width greater than the top: push it, emit one `indent`.
  - Width smaller than the top: pop and emit one `dedent` per popped level
    until the top is not greater than the width. If the width is then not
    equal to the top, it is reported (E0004) and, to recover, the width is
    pushed and one `indent` is emitted after the dedents.
  - Equal: nothing.
- **End of file.** If the last token is not a `newline`, a `newline` is
  added. Then one `dedent` per open level, then `eof`.

## 5. Prompt mode

After lexing a logical line, the lexer checks whether it is a **prompt
header**:

- its first token is the keyword `ask`, and
- it ends with `:` followed by `newline`.

`ask x, answer is one of a, b:` is a header; so is a header split over several
physical lines inside brackets. A header followed by a comment
(`ask x:  # note`) still ends in `:` `newline` and is a header.

If it is a header, the following physical lines are read verbatim as one
`prompt` token:

1. Let *H* be the indentation width at the top of the stack (the header's
   own level).
2. Take lines one by one. A line is **blank** if it holds only spaces, tabs
   and a final `\r`. Stop at the first non-blank line whose indentation
   (count of leading spaces and tabs, each counting **1** here) is ≤ *H*,
   or at the end of the file.
3. Drop trailing blank lines. Blank lines at the start and in the middle are
   kept.
4. The common indentation is the smallest number of leading **spaces** over
   the non-blank lines (0 if none).
5. From each kept line, remove trailing `\r`s, then remove the first
   *common* characters (Unicode scalar values, not bytes); a line shorter
   than that becomes empty.
6. Join the lines with `\n`. There is no trailing `\n`.

Inside the block nothing is interpreted: `#`, `"`, `\`, `{x}`, `->` are all
plain text. Then a `newline` token follows (see §3 for its position), and
structure mode resumes on the line after the block. The prompt block does not
touch the indentation stack, so the next structure line is compared with the
header's level as usual.

**Quirks:**

- A whitespace-only line *longer* than the common indentation keeps its extra
  spaces: with common indentation 8, a line of 10 spaces becomes `"  "`, not
  `""`.
- Leading blank lines are kept, so the text can start with `\n`.
- A header with no indented block after it still produces a `prompt` token
  with `text` `""` (followed by its `newline`), both at the start of the next
  line. The checker reports the missing prompt later; the lexer does not.
- Step 2 counts a tab as 1 while the indentation stack counts it as 4, so a
  tab-indented prompt can end at a different place than the width rules of
  §4 suggest. Tabs are an error anyway (E0003), but only where §4 reads them.
- Step 4 skips lines that hold only Unicode white space (`trim` would make
  them empty), such as a line of spaces and a non-breaking space, even though
  step 2 counts them as content. Step 5 then removes *common* characters
  from such a line whatever they are: ` ` + two U+00A0 with common
  indentation 3 becomes `""`, and `   ` + two U+00A0 with common
  indentation 4 becomes one U+00A0.

## 6. Example

Source (lines numbered for reference; the third line uses 8 spaces):

```
1  flow chào tên as text, gives text:
2      ask lời, answer is text:
3          Chào {tên} -> "bạn"   # kept
4      finish with "a\"b"
```

Output:

```
{"kind":"keyword","text":"flow","line":1,"col":1}
{"kind":"name","text":"chào","line":1,"col":6}
{"kind":"name","text":"tên","line":1,"col":11}
{"kind":"name","text":"as","line":1,"col":15}
{"kind":"name","text":"text","line":1,"col":18}
{"kind":"symbol","text":",","line":1,"col":22}
{"kind":"name","text":"gives","line":1,"col":24}
{"kind":"name","text":"text","line":1,"col":30}
{"kind":"symbol","text":":","line":1,"col":34}
{"kind":"newline","text":"","line":1,"col":35}
{"kind":"indent","text":"","line":2,"col":1}
{"kind":"keyword","text":"ask","line":2,"col":5}
{"kind":"name","text":"lời","line":2,"col":9}
{"kind":"symbol","text":",","line":2,"col":12}
{"kind":"name","text":"answer","line":2,"col":14}
{"kind":"keyword","text":"is","line":2,"col":21}
{"kind":"name","text":"text","line":2,"col":24}
{"kind":"symbol","text":":","line":2,"col":28}
{"kind":"newline","text":"","line":2,"col":29}
{"kind":"prompt","text":"Chào {tên} -> \"bạn\"   # kept","line":3,"col":1}
{"kind":"newline","text":"","line":3,"col":37}
{"kind":"keyword","text":"finish","line":4,"col":5}
{"kind":"name","text":"with","line":4,"col":12}
{"kind":"text","text":"a\"b","line":4,"col":17}
{"kind":"newline","text":"","line":4,"col":23}
{"kind":"dedent","text":"","line":5,"col":1}
{"kind":"eof","text":"","line":5,"col":1}
```

The golden test in `tests/tokens.rs` pins a similar sample exactly.
