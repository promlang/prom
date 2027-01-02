# Parse tree format (`prom ast`)

`prom ast <file.prom>` prints the parse tree the parser builds for one file:
the parser written in prom (`selfhost/parser.prom`), its tree printed as it
is by `selfhost/dump.prom` (spec/typed.md §6.73; until prom 0.17 it was read
back into the tree of `src/ast.rs` and printed by `src/ast_dump.rs`). It plays the same role for the parser that
[`tokens.md`](tokens.md) (`prom tokens`) plays for the lexer. The output of
the Rust parser (`src/parser.rs`, removed after prom 0.16, spec/typed.md
§6.62), when it was the reference, is kept for every `.prom` file of the
repository in `tests/fixtures/golden/` (`tests/golden.rs`, spec/typed.md
§6.60).

This document describes the format and the rules. They were written from
what the Rust parser did, including its odd corners; where the behavior is
surprising it is called out as a **quirk**. When the parser changes, this
file changes with it.

The tree is the *structure* only. Nothing is resolved: names are not looked
up, types are not checked, `prom check` is not run. Prompt text is kept
verbatim and never read.

## 1. Output

- One JSON document: the `file` node (§4.1), pretty-printed with an indent of
  two spaces, followed by a newline. An empty list is written `[]`.
- Every **node** is a JSON object. Its first five keys are always, in this
  order:

  | Key | Type | Meaning |
  |---|---|---|
  | `kind` | string | The kind of node, one of §4 |
  | `line` | integer | 1-based line where the node starts |
  | `col` | integer | 1-based column where the node starts, in Unicode characters, counted like `prom tokens` (`tokens.md` §3) |
  | `end_line` | integer | Line where the node ends |
  | `end_col` | integer | Column just **after** the node's last character, counted like `col`: the range is half-open, as in `prom check --json` (`diagnostics.md` §2.1), so the name `total` at column 9 has `end_col` 14 |

  The node's own fields follow, in the order listed in §4. Every field is
  always present; a part the source left out is `null` (a single optional
  value) or `[]` (an optional list such as `with`).
- Every object in the output is a node. Other values are strings, integers,
  numbers, `true`/`false`, `null`, and lists.
- Names (of flows, inputs, fields, variables, ...) are plain strings, NFC
  normalized as the lexer gives them (`tokens.md` §2.2). A dotted name such as
  `billing.handle.assess` is one string with the parts joined by `.`.
- Strings are escaped like `prom tokens` escapes `text`: `"` and `\` as `\"`
  and `\\`; newline, carriage return, tab, backspace and form feed as `\n`,
  `\r`, `\t`, `\b`, `\f`; other control characters below U+0020 as `\u00xx`.
  Nothing else; non-ASCII characters are written as themselves.
- The whole output is stable byte for byte. A second implementation may still
  prefer to compare parsed JSON values, which ignores key order and spacing.
- Problems found while lexing or parsing are printed to **stderr** in the
  normal diagnostic format and the exit code is 1. The tree the parser
  recovered is still printed (§6). Exit code 2 means the command itself was
  misused: no file, more than one file, or a file that cannot be read; then
  nothing is printed to stdout.

Designed so a prom program can build it: every node is a plain record, every
field name is a valid prom field name (none is a reserved keyword; `in`,
`from`, `to`, `with`, `using`, `about`, `answer`, `gives` and `type` are
contextual words and fine as field names), and nothing needs a map with
arbitrary keys. (The flow a `test` is for is in `flow_name`, not `flow`,
because `flow` is a keyword.) The kind of a node is under `kind`, the key
that says which option a value of a choice with fields is (`core.md`
§5.13), so a prom program can read nodes as such values: `when s is "set":`
and then `s.name` (`selfhost/statements.prom` does).

## 2. Positions

### 2.1. Where a node starts

A node's `line` and `col` are those of the **first token of the node**, with
the exceptions marked as quirks below. Concretely:

- A declaration starts at its first word: `flow`, `test`, `use`,
  `knowledge`, or the name in `ticket has:` and `mood is one of:`.
- A statement starts at its first word (`ask`, `set`, `add`, `if`, `when`,
  `for`, `repeat`, `finish`, `stop`, `hand`, `together`, `remove`). An expression
  statement (`expression`) starts where its expression starts.
- `else if`: the `if` after `else` starts at that `if`, not at `else`.
- A `when` node starts at the `when` of its first arm; each `when_arm` at
  its own `when`.
- `expect_steps`, `expect_stop` and `expect_result` start at `expect`;
  `pretend` at `pretend`.
- Nodes for parts of a line (inputs, fields, options, arguments, record
  fields, test inputs) start at their name.
- A type starts at its first word: `yes` of `yes/no`, `list` of `list of x`,
  `table` of `table of x`, `one` of `one of a, b`, the first part of a dotted
  name. A `new_table` value starts at `table` too.
- Binary operators, `is one of`, `has`, field access (`.x`), indexing (`[i]`),
  calls (`(...)`) and copies with `with` start where their **left-hand**
  value starts: `a.b + c` starts at `a`, `w with a: 1` at `w`.
- The same nodes written in words (core.md §5.8) start at their first word:
  a `field` written `b of a` starts at `b`, an `index` written `item i of l`
  at `item`, a `list` written `a, b and c` at its first item, an empty
  `list` written `an empty list` at `an`, and a `binary` comparison written
  `a is more than b` at `a`. `a is not more than b` is a `unary` `not`
  around that `binary`, both from `a` to `b`.
- `-x` and `not x` start at the operator. `[...]` and `{...}` start at the
  bracket, and a record of a type written on one line at the type:
  `node.ask {...}` starts at `node`. `run` starts at `run`.
- **Quirk:** parentheses are not a node. A value in parentheses has the
  position of the value inside them: `(a + b) * c` is a `binary` `*` that
  starts at `a`, one column after the `(`.
- **Quirk:** the record of an `add` block (`add to found:` or
  `add token to found:` followed by an indented block of fields) starts at the
  word `to`.
- A record written as a block starts at the type name (`reply:`), or, when
  it is the value of a field or of a test input (`place:` + block), at that
  field's or input's name. Its `record` node and the `field_value`/
  `test_input` node holding it then have the same position.
- The `file` node is always at line 1, column 1.

### 2.2. Where a node ends

A node's `end_line` and `end_col` are the position just after the **last
token of the node**: where that token ends in the source, which for a name
typed decomposed, `1_000` or a text with escapes is further than its
`text` in `prom tokens` suggests. The end is never before the start, and a
node lies inside the node that holds it. There are three rules, by the
shape of the node.

**Values and types** end where their last part ends, which is where the
range of a problem about them in `prom check --json` ends: `a.b + c` ends
after `c`, `f(x)` and `items[0]` after the bracket, `list of text` after
`text`, `yes/no` after `no`.

- **Quirk:** parentheses are not part of a value, at its end as at its
  start (§2.1): `(a + b)` is a `binary` that ends after `b`, and
  `a * (b + c)` ends after `c`, one column before the `)`.
- `run` ends with the last token it reads: its target, or the value of its
  last argument with any `)` that closes right after it, so
  `run g with a: (x)` ends after the `)` (but `run g with a: x` after
  `x`). A `run` inside a larger value is an error (E0117) and gives no node.
- A `record` written as a block (`reply:` + fields) ends at the last token
  of its block. **Note:** the range `prom check --json` gives a problem
  about such a record runs on to where the next line starts (the block's
  `dedent` token); the tree does not.

**Lines and statements without a block** end where their last part ends:
the last value (by the rule above, so parentheses around it are left out),
type, name or text of the line. For `finish`, `stop`, `add`, `remove`,
`hand over` and an expression statement written on one line, this is also
where the range of a problem about the statement ends (`this line is never
reached`).

**Nodes that own an indented block** end at the end of the last token of
that block: the last token before the block's `newline` and `dedent`
tokens. Blank lines, comments and the indentation after the block are not
part of the node. These are `flow`, `record_type`, `choice_type`, `test`,
`ask` (its prompt is its block), `if`, `when`, `when_arm`, `for_each`,
`for_range`, `repeat_while` and `together`, and a `record` written as a
block.

- A body written on the same line as its `:` (`when x is a: finish`) is the
  block: the node ends at the last token of that line, or of the block
  under it (`when x is a: finish with reply:` + fields).
- The last token is the last one of the block in the source, also when it
  is on a line the parser left out after an error (§6): a `flow` whose last
  line is wrong still ends at the end of that line.
- An `ask` ends at the end of the last non-blank line of its prompt, which
  is where the `newline` token after the prompt is (`tokens.md` §3).
  **Quirk:** when that line ends in `\r\n`, the `\r` is counted, so the end
  is one column further than for `\n`. An `ask` with no prompt block ends
  after its `:`.
- A range of a problem about a statement with a block (`prom check --json`)
  covers only its first line, up to the value that decides it (the
  condition of `if` and `repeat while`, the subject of `when`, the list of
  `for each`, the `to` value of a counting loop) or the word `together`.
  The node goes on to the end of its block.

The **`file`** node ends at the end of the file, where `prom tokens` puts
the `eof` token: for a file ending in `\n`, line = number of lines + 1,
column 1.

Where each kind ends, in short:

| Kind | Ends after |
|---|---|
| `file` | the end of the file |
| `flow`, `record_type`, `choice_type`, `test`, `if`, `when`, `when_arm`, `for_each`, `for_range`, `repeat_while`, `together` | the last token of its block (for `if`, of its `else` part when there is one; for `when`, of its last arm or `otherwise`) |
| `ask` | the last non-blank line of its prompt, or its `:` |
| `use` | the last path segment, or the alias |
| `knowledge` | the path |
| `field_decl` | the type, or the description or `optional` after it, whichever comes last |
| `option` | the name, or its description; an option with fields, the last token of its block |
| `input` | the type, or the name when there is no type |
| `test_input`, `field_value`, `argument`, `set`, `set_entry`, `expression` | the value |
| `pretend` | its last value |
| `expect_steps` | the last step |
| `expect_stop`, `stop` | the message |
| `expect_result` | its value |
| `add` | the list's name, or the record of the block forms |
| `remove` | the table's name |
| `finish` | the value, or `finish` |
| `hand_over` | as `run` |
| `named_type` | the last part of the name |
| `yes_no_type` | `no` |
| `list_type`, `table_type`, `outcome_type`, `handle_type`, `new_table` | the item type |
| `one_of_type` | the last option |
| `integer`, `number`, `text`, `yes_no`, `missing`, `name` | the token |
| `field` | the field's name; written `b of a`, the end of `a` |
| `index`, `list` | the `]`; written `item i of l`, the end of `l`; written `a, b and c`, the end of `c`; `an empty list`, `list` |
| `call` | the `)` |
| `record` | the `}`, or the last token of its block |
| `run` | the last token it reads (above) |
| `unary` | its value |
| `binary` | its right side |
| `update` | the value of its last field |
| `one_of` | its last item |
| `has` | the key |

## 3. Values

| Source | Node | Value field |
|---|---|---|
| `42`, `1_000` | `integer` | the integer: `42`, `1000` |
| `2.50` | `number` | the number as a JSON number: `2.5` |
| `"Hi\n"` | `text` | the string with escapes applied |
| `yes`, `true` / `no`, `false` | `yes_no` | `true` / `false` |
| `missing` | `missing` | (none) |

- A `number` is printed as the shortest decimal that reads back as the same
  64-bit float (`2.50` → `2.5`, `1.0` → `1.0`, `0.1` → `0.1`).
- **Quirk:** a number too large for a 64-bit float is `null`. An integer too
  large for a signed 64-bit integer (lexer error E0005) is `0`.
- `-3` is not a literal: it is `unary` `-` applied to `integer` `3`. So
  `-9223372036854775808` is `unary` `-` applied to an integer too large
  (E0005), not the least 64-bit integer (spec/tokens.md §2.4).

## 4. Nodes

55 kinds. In each table the fields are listed in output order, after `kind`,
`line`, `col`, `end_line` and `end_col`; where each kind ends is in §2.2.
*expr* means any expression node (§4.5), *type* any type
node (§4.3), *stmt* any statement node (§4.4).

### 4.1. File

| Kind | Fields |
|---|---|
| `file` | `declarations`: list of declaration nodes, in source order |

### 4.2. Declarations

| Kind | Source | Fields |
|---|---|---|
| `use` | `use /support/billing as b` | `path`: string, each segment preceded by `/` (`"/support/billing"`); `alias`: name or `null` |
| `knowledge` | `knowledge policy from "docs/policy.md"` | `name`; `path`: the string's value |
| `record_type` | `ticket has:` + fields | `name`; `fields`: list of `field_decl` |
| `field_decl` | `tags: list of text "the tags", optional` | `name`; `type`: *type*; `optional`: boolean; `description`: string or `null` |
| `choice_type` | `mood is one of:` + options | `name`; `options`: list of `option` |
| `option` | `calm "no rush"`, `"very upset"`, `ask has:` + fields | `name`: the answer, the text of a quoted answer as written (`"very upset"` gives `very upset`); `description`: string or `null`; `fields`: list of `field_decl` for an option with fields (`core.md` §5.13), `null` otherwise |
| `flow` | `flow handle ticket and order as b.order, gives reply:` + body | `name`; `inputs`: list of `input`; `gives`: *type* or `null`; `gives_optional`: boolean, `true` for `gives text, optional`; `has_syntax_errors`: boolean (§6); `body`: list of *stmt* |
| `input` | `order as b.order` | `name`; `type`: *type*, or `null` when no `as` is given |
| `test` | `test "routes billing" for handle:` + lines | `name`: the test's name (string value); `flow_name`: the name after `for`, or `null`; `inputs`: list of `test_input`; `pretends`: list of `pretend`; `expectation`: `expect_steps`, `expect_stop` or `null`; `result`: `expect_result` or `null` |
| `test_input` | `message: "Hi"` | `name`; `value`: *expr* |
| `pretend` | `pretend topic is billing then other` | `target`: dotted name; `values`: list of *expr*, one per `then`-separated value (one `record` for the block form `pretend x is t:` + block) |
| `expect_steps` | `expect steps: topic, b.handle.assess` | `steps`: list of dotted names |
| `expect_stop` | `expect stop: "too late"` | `message`: *expr* |
| `expect_result` | `expect result: "Published"`, or `expect result:` + a block of fields | `value`: *expr*; for the block form a `record` with `type` `null`, which starts at its first field |

Notes:

- `use` path segments: a segment written as an integer is printed from its
  value, so **quirk:** `use /v/007` has the path `"/v/7"`. Segments joined by
  `-` (`refund-policy`) become one segment with a single `-` and no spaces,
  whatever spacing the source had.
- A field's description may be written before or after `, optional`; the
  output is the same.
- The options of a `choice_type` are flattened across lines: two lines
  `a, b` and `c` give three `option` nodes.
- An option with fields is written `name has:` or `name "description" has:`
  followed by an indented block of field lines, as in a `record_type`. The
  block ends the line: `a, b has:` gives `a` without fields and `b` with.
- In a `test`, lines may come in any order; inputs, pretends and the
  expectation are each kept in source order in their own list. `expect
  result` is kept apart from `expect steps` and `expect stop`, in `result`.
  **Quirk:** with more than one `expect steps` or `expect stop` line, or
  more than one `expect result` line (error E0110), the last one is printed.
- A `test_input` written as `name:` + an indented block has a `record` value
  with `type` `null`.
- `unsafe` (spec/system.md §14) makes no node of its own. A memory record
  (`head has, in memory:`) is a `record_type`; the checker reads `, in
  memory` from the tokens. A machine type (`signed 32 bit`, `float 64
  bit`, `address`) is a `named_type` named by its words. A `foreign flow`
  is a `flow` whose body is one line: `finish with` (or, without `gives`,
  the expression) the call of the built-in `foreign` on a `text`, its
  signature (the C function's name, its library, the kinds of its inputs
  and the kind it gives, as spec/tir-codec.md §7.4 says), then the inputs
  by name, each placed where the C function's name is so that it lies
  inside the call. The flow starts at `foreign`; the call, `finish` and
  the text span the C function's name in quotes. The signature's
  characters 1 and 2 are written `\u0001` and `\u0002`. A flow with `, exported as "k"` starts with the expression line
  `exported as` on the text `"k"`. `unsafe:` is an `if` without `else`
  whose condition is the call `unsafe` on nothing; the raw operations are
  built-ins named by their words (`allocate bytes aligned to`, `free`,
  `fence`, `copy bytes from address to address`, `bytes at address`,
  `<kind> at address`, `set <kind> at address`, `<record> at address`,
  `atomically add to <kind> at address`, `memory size of <record>`, ...),
  an atomic's or a fence's order ending the name after a comma
  (`atomically add to signed 64 bit at address, release`, `fence,
  acquire`), and `address of v` is the field `address` of `v`.

Example: `use /support/billing as b`

```json
{
  "kind": "use",
  "line": 1,
  "col": 1,
  "end_line": 1,
  "end_col": 26,
  "path": "/support/billing",
  "alias": "b"
}
```

### 4.3. Types

| Kind | Source | Fields |
|---|---|---|
| `named_type` | `text`, `ticket`, `billing.assessment` | `name`: dotted name |
| `yes_no_type` | `yes/no` | (none) |
| `list_type` | `list of text` | `item`: *type* |
| `one_of_type` | `one of billing, refund, "needs reply"` (only after `answer is`) | `options`: list of the answers, a quoted answer as the text it holds (`needs reply`) |
| `table_type` | `table of number` | `item`: *type* (the type of the values); `by_integer`: bool (`table of number by integer`: keyed by integers) |
| `outcome_type` | `outcome of text` | `item`: *type* (the type of the value when it is `done`; spec/system.md §6.2) |
| `handle_type` | `channel of text`, `task of integer`, `shared cell of table of integer` | `handle`: `channel`, `task` or `shared cell`; `item`: *type* (what it carries, gives or holds; spec/system.md §12) |

Built-in types (`text`, `number`, `integer`, and the two-word `system problem`
and `problem kind`) are `named_type` like any other.

Example: `list of text`

```json
{
  "kind": "list_type",
  "line": 8,
  "col": 11,
  "end_line": 8,
  "end_col": 23,
  "item": {
    "kind": "named_type",
    "line": 8,
    "col": 19,
    "end_line": 8,
    "end_col": 23,
    "name": "text"
  }
}
```

### 4.4. Statements

| Kind | Source | Fields |
|---|---|---|
| `ask` | `ask topic about t and o, answer is category, using fast, with faq and b.policy:` + prompt | `name`; `about`: list of *expr*, or `null` without `about`; `answer`: *type*; `using`: name or `null`; `with`: list of dotted names; `prompt`: string |
| `set` | `set total to price * 2` | `name`; `value`: *expr* |
| `add` | `add x to seen`, `add to found:` + block, `add token to found:` + block | `value`: *expr* (a `record` for the block forms, with `type` `null` or the type name); `list`: name |
| `set_entry` | `set prices["apple"] to 3` | `table`: name; `key`: *expr*; `value`: *expr* (a `record` for the block form, as for `set`) |
| `remove` | `remove "apple" from prices` | `key`: *expr*; `table`: name |
| `if` | `if c:` + body, `else:` + body | `condition`: *expr*; `body`: list of *stmt*; `else_body`: list of *stmt*, or `null` without `else` |
| `when` | consecutive `when s is v:` lines on the same subject, then `otherwise:` | `subject`: *expr*; `arms`: list of `when_arm`; `otherwise_body`: list of *stmt*, or `null` |
| `when_arm` | `when topic is billing or refund:` + body | `values`: list of *expr* (one per `or`); `body`: list of *stmt* |
| `for_each` | `for each tag in ticket.tags:` + body | `variable`: name; `in`: *expr*; `body`: list of *stmt* |
| `for_range` | `for each n from 1 to count of x:` + body | `variable`: name; `from`: *expr*; `to`: *expr*; `body`: list of *stmt* |
| `repeat_while` | `repeat while n < 3:` + body | `condition`: *expr*; `body`: list of *stmt* |
| `finish` | `finish`, `finish with x` | `value`: *expr* or `null` |
| `stop` | `stop with "message"` | `message`: *expr* |
| `hand_over` | `hand over to b.handle with ticket: t` | `target`: dotted name; `arguments`: list of `argument` |
| `together` | `together:` + lines | `branches`: list of *stmt* |
| `expression` | a value on its own line, e.g. `print(x)` | `value`: *expr* |

Notes:

- `prompt` is the text of the `prompt` token (`tokens.md` §5) unchanged. An
  `ask` without a prompt (error E0109) is kept, with `prompt` `""`.
- A body written on the same line as its `:` (`when x is a: finish`) is a
  list of one statement, exactly as if it were indented below.
- `else if c:` is an `else_body` holding a single `if` node.
- `remove` starts a `remove` statement only when the next token is a name
  (contextual words included) or a text. Otherwise the line is an
  expression statement in which `remove` is a name: `remove(x)`,
  `remove + 1`. The key of `remove` and of `set_entry` is read as a whole
  expression that does not fill its position, so `run ... with` there needs
  parentheses (E0117); it ends at `from` and `]`.
- A `when` arm is part of the group above it only when its subject is the
  same dotted name (compared as text). A
  `when` on another subject starts a new `when` node. `otherwise` belongs to
  the group right above it.
- Value positions on a line (`set ... to`, `finish with`, the field lines of a
  block) also take the block form: `finish with reply:` + an indented block of
  fields is a `record` with `type` `"reply"`.

Example: `set count to n + 1` (indented by 4)

```json
{
  "kind": "set",
  "line": 3,
  "col": 5,
  "end_line": 3,
  "end_col": 23,
  "name": "count",
  "value": {
    "kind": "binary",
    "line": 3,
    "col": 18,
    "end_line": 3,
    "end_col": 23,
    "op": "+",
    "left": {
      "kind": "name",
      "line": 3,
      "col": 18,
      "end_line": 3,
      "end_col": 19,
      "name": "n"
    },
    "right": {
      "kind": "integer",
      "line": 3,
      "col": 22,
      "end_line": 3,
      "end_col": 23,
      "value": 1
    }
  }
}
```

Example: `when kind is spam or junk: stop with "no"` + `otherwise: finish`

```json
{
  "kind": "when",
  "line": 4,
  "col": 5,
  "end_line": 5,
  "end_col": 22,
  "subject": { "kind": "name", "line": 4, "col": 10, "end_line": 4, "end_col": 14, "name": "kind" },
  "arms": [
    {
      "kind": "when_arm",
      "line": 4,
      "col": 5,
      "end_line": 4,
      "end_col": 46,
      "values": [
        { "kind": "name", "line": 4, "col": 18, "end_line": 4, "end_col": 22, "name": "spam" },
        { "kind": "name", "line": 4, "col": 26, "end_line": 4, "end_col": 30, "name": "junk" }
      ],
      "body": [
        {
          "kind": "stop",
          "line": 4,
          "col": 32,
          "end_line": 4,
          "end_col": 46,
          "message": { "kind": "text", "line": 4, "col": 42, "end_line": 4, "end_col": 46, "value": "no" }
        }
      ]
    }
  ],
  "otherwise_body": [
    { "kind": "finish", "line": 5, "col": 16, "end_line": 5, "end_col": 22, "value": null }
  ]
}
```

(Shown compacted here; the real output puts every key on its own line.)

### 4.5. Expressions

| Kind | Source | Fields |
|---|---|---|
| `integer` | `42` | `value`: integer |
| `number` | `2.5` | `value`: number (§3) |
| `text` | `"Hi"` | `value`: string |
| `yes_no` | `yes`, `no`, `true`, `false` | `value`: boolean |
| `missing` | `missing` | (none) |
| `name` | `ticket` | `name` |
| `field` | `text of ticket`, `ticket.text` | `value`: *expr* (the record); `name`: the field name |
| `index` | `item 1 of items`, `items[1]` | `value`: *expr*; `index`: *expr* |
| `call` | `count of items`, `b.check(1, 2)` | `function`: *expr* (usually a `name`, a `field` for `b.check`); `arguments`: list of *expr* |
| `run` | `run billing.handle with ticket: t` | `target`: dotted name; `arguments`: list of `argument` |
| `argument` | `ticket: t` in `run` or `hand over` | `name`; `value`: *expr* |
| `unary` | `-x`, `not done` | `op`: `"-"` or `"not"`; `value`: *expr* |
| `binary` | `a + b`, `x is not y` | `op`: see below; `left`: *expr*; `right`: *expr* |
| `one_of` | `c is one of "(", "["`, `c is not one of blanks` | `value`: *expr*; `items`: list of *expr*; `negated`: boolean (`true` for `is not one of`) |
| `list` | `1, 2 and 3`, `[1, 2]`, `an empty list` | `items`: list of *expr* |
| `new_table` | `table of number` | `item`: *type*; `by_integer`: bool, as for `table_type` |
| `has` | `prices has "apple"` | `value`: *expr* (the table); `key`: *expr* |
| `record` | `{k: 1}`, `reply {k: 1}`, `node.ask {k: 1}`, or a block of `field: value` lines | `type`: dotted name or `null`; `fields`: list of `field_value` |
| `field_value` | `k: 1` in a record or after `with` | `name`; `value`: *expr* |
| `update` | `w with ends: yes, depth: d + 1` | `value`: *expr* (the record copied); `fields`: list of `field_value` |

`op` of `binary`: `"or"`, `"and"`, `"=="`, `"!="`, `"<"`, `"<="`, `">"`,
`">="`, `"+"`, `"-"`, `"*"`, `"/"`. `is` and `==` are both `"=="`; `is not`
and `!=` are both `"!="`; `is more than` is `">"`, `is less than` `"<"`,
`is at least` `">="` and `is at most` `"<="`.

Precedence, loosest first: `or`; `and`; `not`; comparison (`is`, `is not`,
`==`, `!=`, `<`, `<=`, `>`, `>=`, `is one of`, `is not one of`, `has`; at
most one per level, chaining is error E0112); `+` `-`; `*` `/`; unary `-`; then
`.`, `[...]`, `(...)` and `{...}` after a value. Binary operators group to
the left: `a - b - c` is `(a - b) - c`.

Notes:

- A built-in written as a phrase is a `call` of a `name`: `count of x` calls
  `count`, `t trimmed` calls `trim`, `a mod b` calls `rem` (the names of
  the old calls). The built-ins added with the system layer
  (spec/system.md §3 and §4) are named by the words of their phrase, which
  no old call can write: `character code of c` calls `"character code of"`,
  `a bit xor b` calls `"bit xor"`, `bit not a` calls `"bit not"`, `a
  shifted left by n` calls `"shifted left by"`, `a as hex` calls `"as
  hex"`, and `position of p in t from i` calls `"position of"` with two or
  three arguments. The `name` node spans the phrase's first word.
  Bytes (spec/system.md §5) follow the same rule: `empty bytes` calls
  `"empty bytes"` with no arguments, `x as bytes` calls `"as bytes"`,
  `digest of b` calls `"digest of"`, `byte i of b` calls `"byte of"` with
  the position and the bytes, `bytes a to z of d` calls `"bytes of"` with
  `a`, `z` and `d`, and `unsigned 32 bit little endian at i of b` calls
  `"unsigned 32 bit little endian at"` with the position and the bytes.
  `add byte n to buf` and `add signed 16 bit big endian n to buf` are an
  `add` whose value is a call of `"byte"` or of the kind's words on `n`;
  `set unsigned 16 bit big endian at i of buf to n` is a `set` of `buf`
  whose value is a call of `"set unsigned 16 bit big endian at"` with `i`,
  the name `buf` and `n`. In the same way `set item i of xs to x`
  (core.md §5.2) is a `set` of `xs` whose value is a call of `"set item"`
  with `i`, the name `xs` and `x`.
  Failure as a value (spec/system.md §6, §8) too: `read text of file p`
  calls `"read text of file"`, `read bytes of file p` calls `"read bytes
  of file"`, `file p exists` calls `"file exists"` (the path read at the
  `+`/`-` level), `try x` calls `"try"` with the operation's call, and `x
  or stop` calls `"or stop"` with `x`.
- `is one of` takes values separated by commas, each at the `+`/`-` level.
  **Quirk:** inside another comma-separated list (the arguments of a call,
  `[...]`, `{...}`, the arguments of `run ... with`) the comma belongs to
  that list, so `f(c is one of 1, 2)` is a call with two arguments: a
  `one_of` with one item, and `2`. In parentheses the list is whole again:
  `f((c is one of 1, 2))` has one argument.
- `run f with a: x` without parentheses fills the rest of its position; see
  `core.md` §5.6. When it would be ambiguous the line is an error (E0117).
- `{...}` right after a value that is a name or a dotted name
  (`reply {...}`, `node.ask {...}`, also `(node.ask) {...}`) is a `record`
  of that type, which starts where the name starts. After any other value
  it is an error.
- `with` followed by a name and `:` after a value is an `update`. Its field
  values are read like the arguments of `run ... with` and run to the end
  of the line, so it stands only at the start of a value that fills a whole
  position (the value of `set`, `finish with`, `stop with`, `add`, a line
  of its own, the inside of `(...)`); anywhere else, the line is an error
  (E0118): `set w to w with a: 1` and `[(w with a: 1)]` are fine,
  `[w with a: 1]`, `1 + w with a: 1` and `run f with x: w with a: 1` are
  not. The `update` starts where its value starts.
- The `about` values of `ask` are read at the `.`/`[...]`/`(...)` level
  only, separated by `and`.
- In a `when` header the subject is read at the `+`/`-` level, and each
  value at the unary level.
- `table` followed by `of` is always a `new_table` (a value) or a
  `table_type` (a type); anywhere else `table` is a name. `has` after a value
  is always the `has` operator; at the top level of a file, `name has:`
  still starts a `record_type`.

Example: `c is not one of "(", "["` (at column 8)

```json
{
  "kind": "one_of",
  "line": 2,
  "col": 8,
  "end_line": 2,
  "end_col": 32,
  "value": { "kind": "name", "line": 2, "col": 8, "end_line": 2, "end_col": 9, "name": "c" },
  "items": [
    { "kind": "text", "line": 2, "col": 24, "end_line": 2, "end_col": 27, "value": "(" },
    { "kind": "text", "line": 2, "col": 29, "end_line": 2, "end_col": 32, "value": "[" }
  ],
  "negated": true
}
```

## 5. A whole file

`examples/reply/reply.prom` starts like this:

```prom
flow reply message as text, gives text, optional:

    ask kind, answer is one of question, complaint, spam:
        Tin nhắn này của khách là câu hỏi, lời phàn nàn, hay tin rác?
```

and `prom ast examples/reply/reply.prom` starts:

```json
{
  "kind": "file",
  "line": 1,
  "col": 1,
  "end_line": 55,
  "end_col": 1,
  "declarations": [
    {
      "kind": "flow",
      "line": 7,
      "col": 1,
      "end_line": 28,
      "end_col": 15,
      "name": "reply",
      "inputs": [
        {
          "kind": "input",
          "line": 7,
          "col": 12,
          "end_line": 7,
          "end_col": 27,
          "name": "message",
          "type": {
            "kind": "named_type",
            "line": 7,
            "col": 23,
            "end_line": 7,
            "end_col": 27,
            "name": "text"
          }
        }
      ],
      "gives": {
        "kind": "named_type",
        "line": 7,
        "col": 35,
        "end_line": 7,
        "end_col": 39,
        "name": "text"
      },
      "gives_optional": true,
      "has_syntax_errors": false,
      "body": [
        {
          "kind": "ask",
          "line": 9,
          "col": 5,
          "end_line": 10,
          "end_col": 70,
          "name": "kind",
          "about": null,
          "answer": {
            "kind": "one_of_type",
            "line": 9,
            "col": 25,
            "end_line": 9,
            "end_col": 57,
            "options": [
              "question",
              "complaint",
              "spam"
            ]
          },
          "using": null,
          "with": [],
          "prompt": "Tin nhắn này của khách là câu hỏi, lời phàn nàn, hay tin rác?"
        },
        {
          "kind": "when",
```

`tests/fixtures/ast/every_node.prom` uses every node kind; its expected
output is `tests/fixtures/ast/every_node.json`.

## 6. Errors and recovery

The parser never stops at the first error. What it does on one decides
what the printed tree contains:

- **A bad line is left out.** When a statement, declaration, record field,
  choice option line or test line has a syntax error, the parser reports it
  and skips to the end of that line, together with every block indented
  under it (including a prompt). Nothing of that line is in the tree; the
  lines around it are.
- An error in the first line of a declaration (`flow f x, gives:`) leaves
  out the whole declaration, body included.
- An error inside a nested block (the body of an `if`, an arm, a loop)
  leaves out just that line of the block. **Quirk:** an error in the header
  line of an `if`, `when`, loop or `together` leaves out the whole statement
  with its body; but once the header is read, an error in a later part (for
  example the `else:` line) makes the whole statement fail, and it is left
  out too.
- `has_syntax_errors` on a `flow` is `true` when the parser reported any
  error while reading the flow's body, even one it recovered from without
  leaving anything out (an `ask` with no prompt, E0109; a `when` on something
  that is not a name, E0116). Errors in the flow's first line leave out the
  flow, so they never show here. Lexer errors (bad characters, tabs, bad
  indentation, E0001 to E0007) do not set it: only parser errors do.
- Some errors keep the node: `ask` with no prompt (E0109) keeps the `ask`
  with `prompt` `""`; a test with two `expect` lines of one kind (E0110) keeps the last;
  `when` on a subject that is not a name (E0116) keeps the `when`; `ask` on
  the same line as a `:` (E0108) gives an empty body. `run ... with`
  (E0117) and `... with field:` (E0118) where they need parentheses leave
  out the line.
- Indentation the lexer could not match (E0004) can leave a block end with
  no block open at the top level; the parser skips it.
- Lines indented at the top level (E0103) are skipped with their block.

The diagnostics are printed to stderr in the format `prom check` uses:
lexer errors first, then parser errors, each in the order found.

## 7. Reading the tree back

`prom run`, `prom test`, `prom serve`, `prom replay` and `prom build`
(`core.md` §10) run what the parser written in prom reads. Its tree, in
this format, is lowered by `selfhost/lower.prom` (spec/typed.md §6.96),
which gives each flow's typed IR, places included: the runtime uses those
places in its errors and traces. Rust reads from the tree only each
module's declarations (`src/decls_read.rs`): the records and choices,
each flow's inputs, what it gives and the names of its questions, the
`use` lines, the knowledge, and the tests with their inputs, pretended
answers and expectations. Until prom 0.18 the tree was read back into a
Rust tree (`src/ast.rs`, by `src/ast_read.rs`) that had to be the Rust
parser's, place for place; neither is left (spec/typed.md §6.97).

`tests/selfhost_decls.rs` keeps the declarations read so from every
`.prom` file of the repository, from short inline cases, and (ignored by
default) from randomly broken copies of those files
(`tests/fixtures/golden/declarations.txt`, `declarations-broken.txt`).
When they were first kept they were the ones the Rust tree gave, on
those files and on those of v0.9.0, v0.12.0 and v0.15.0, byte for byte.
