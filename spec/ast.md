# Parse tree format (`prom ast`)

`prom ast <file.prom>` prints the parse tree the parser builds for one file.
The output is the **reference** for the parser written in prom itself
(`selfhost/parser.prom`): that parser is correct when, for every file, it
produces the same tree as this command. It plays the same role for the parser that
[`tokens.md`](tokens.md) (`prom tokens`) plays for the lexer.

This document describes the format and the rules a second parser must
reproduce. It describes what the Rust parser (`src/parser.rs`, tree in
`src/ast.rs`, printing in `src/ast_dump.rs`) does today, including its odd
corners; where the behavior is surprising it is called out as a **quirk**.
When the parser changes, this file changes with it.

The tree is the *structure* only. Nothing is resolved: names are not looked
up, types are not checked, `prom check` is not run. Prompt text is kept
verbatim and never read.

## 1. Output

- One JSON document: the `file` node (§4.1), pretty-printed with an indent of
  two spaces, followed by a newline. An empty list is written `[]`.
- Every **node** is a JSON object. Its first three keys are always, in this
  order:

  | Key | Type | Meaning |
  |---|---|---|
  | `node` | string | The kind of node, one of §4 |
  | `line` | integer | 1-based line where the node starts |
  | `col` | integer | 1-based column where the node starts, in Unicode characters, counted like `prom tokens` (`tokens.md` §3) |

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
because `flow` is a keyword.)

## 2. Positions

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
- `expect_steps` and `expect_stop` start at `expect`; `pretend` at `pretend`.
- Nodes for parts of a line (inputs, fields, options, arguments, record
  fields, test inputs) start at their name.
- A type starts at its first word: `yes` of `yes/no`, `list` of `list of x`,
  `table` of `table of x`, `one` of `one of a, b`, the first part of a dotted
  name. A `new_table` value starts at `table` too.
- Binary operators, `is one of`, `has`, field access (`.x`), indexing (`[i]`) and
  calls (`(...)`) start where their **left-hand** value starts: `a.b + c`
  starts at `a`.
- `-x` and `not x` start at the operator. `[...]` and `{...}` start at the
  bracket. `run` starts at `run`.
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
- `-3` is not a literal: it is `unary` `-` applied to `integer` `3`.

## 4. Nodes

54 kinds. In each table the fields are listed in output order, after `node`,
`line` and `col`. *expr* means any expression node (§4.5), *type* any type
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
| `option` | `calm "no rush"` | `name`; `description`: string or `null` |
| `flow` | `flow handle ticket and order as b.order, gives reply:` + body | `name`; `inputs`: list of `input`; `gives`: *type* or `null`; `has_syntax_errors`: boolean (§6); `body`: list of *stmt* |
| `input` | `order as b.order` | `name`; `type`: *type*, or `null` when no `as` is given |
| `test` | `test "routes billing" for handle:` + lines | `name`: the test's name (string value); `flow_name`: the name after `for`, or `null`; `inputs`: list of `test_input`; `pretends`: list of `pretend`; `expectation`: `expect_steps`, `expect_stop` or `null` |
| `test_input` | `message: "Hi"` | `name`; `value`: *expr* |
| `pretend` | `pretend topic is billing then other` | `target`: dotted name; `values`: list of *expr*, one per `then`-separated value (one `record` for the block form `pretend x is t:` + block) |
| `expect_steps` | `expect steps: topic, b.handle.assess` | `steps`: list of dotted names |
| `expect_stop` | `expect stop: "too late"` | `message`: *expr* |

Notes:

- `use` path segments: a segment written as an integer is printed from its
  value, so **quirk:** `use /v/007` has the path `"/v/7"`. Segments joined by
  `-` (`refund-policy`) become one segment with a single `-` and no spaces,
  whatever spacing the source had.
- A field's description may be written before or after `, optional`; the
  output is the same.
- The options of a `choice_type` are flattened across lines: two lines
  `a, b` and `c` give three `option` nodes.
- In a `test`, lines may come in any order; inputs, pretends and the
  expectation are each kept in source order in their own list. **Quirk:**
  with more than one `expect` line (error E0110) the last one is printed.
- A `test_input` written as `name:` + an indented block has a `record` value
  with `type` `null`.

Example: `use /support/billing as b`

```json
{
  "node": "use",
  "line": 1,
  "col": 1,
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
| `one_of_type` | `one of billing, refund` (only after `answer is`) | `options`: list of names |
| `table_type` | `table of number` | `item`: *type* (the type of the values) |

Built-in types (`text`, `number`, `integer`) are `named_type` like any other.

Example: `list of text`

```json
{
  "node": "list_type",
  "line": 8,
  "col": 11,
  "item": {
    "node": "named_type",
    "line": 8,
    "col": 19,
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
| `for_range` | `for each n from 1 to count(x):` + body | `variable`: name; `from`: *expr*; `to`: *expr*; `body`: list of *stmt* |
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
  "node": "set",
  "line": 3,
  "col": 5,
  "name": "count",
  "value": {
    "node": "binary",
    "line": 3,
    "col": 18,
    "op": "+",
    "left": {
      "node": "name",
      "line": 3,
      "col": 18,
      "name": "n"
    },
    "right": {
      "node": "integer",
      "line": 3,
      "col": 22,
      "value": 1
    }
  }
}
```

Example: `when kind is spam or junk: stop with "no"` + `otherwise: finish`

```json
{
  "node": "when",
  "line": 4,
  "col": 5,
  "subject": { "node": "name", "line": 4, "col": 10, "name": "kind" },
  "arms": [
    {
      "node": "when_arm",
      "line": 4,
      "col": 5,
      "values": [
        { "node": "name", "line": 4, "col": 18, "name": "spam" },
        { "node": "name", "line": 4, "col": 26, "name": "junk" }
      ],
      "body": [
        {
          "node": "stop",
          "line": 4,
          "col": 32,
          "message": { "node": "text", "line": 4, "col": 42, "value": "no" }
        }
      ]
    }
  ],
  "otherwise_body": [
    { "node": "finish", "line": 5, "col": 16, "value": null }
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
| `field` | `ticket.text` | `value`: *expr* (the left side); `name`: the field name |
| `index` | `items[0]` | `value`: *expr*; `index`: *expr* |
| `call` | `count(items)`, `b.check(1, 2)` | `function`: *expr* (usually a `name`, a `field` for `b.check`); `arguments`: list of *expr* |
| `run` | `run billing.handle with ticket: t` | `target`: dotted name; `arguments`: list of `argument` |
| `argument` | `ticket: t` in `run` or `hand over` | `name`; `value`: *expr* |
| `unary` | `-x`, `not done` | `op`: `"-"` or `"not"`; `value`: *expr* |
| `binary` | `a + b`, `x is not y` | `op`: see below; `left`: *expr*; `right`: *expr* |
| `one_of` | `c is one of "(", "["`, `c is not one of blanks` | `value`: *expr*; `items`: list of *expr*; `negated`: boolean (`true` for `is not one of`) |
| `list` | `[1, 2]` | `items`: list of *expr* |
| `new_table` | `table of number` | `item`: *type* |
| `has` | `prices has "apple"` | `value`: *expr* (the table); `key`: *expr* |
| `record` | `{k: 1}`, or a block of `field: value` lines | `type`: dotted name or `null`; `fields`: list of `field_value` |
| `field_value` | `k: 1` in a record | `name`; `value`: *expr* |

`op` of `binary`: `"or"`, `"and"`, `"=="`, `"!="`, `"<"`, `"<="`, `">"`,
`">="`, `"+"`, `"-"`, `"*"`, `"/"`. `is` and `==` are both `"=="`; `is not`
and `!=` are both `"!="`.

Precedence, loosest first: `or`; `and`; `not`; comparison (`is`, `is not`,
`==`, `!=`, `<`, `<=`, `>`, `>=`, `is one of`, `is not one of`, `has`; at
most one per level, chaining is error E0112); `+` `-`; `*` `/`; unary `-`; then
`.`, `[...]` and `(...)` after a value. Binary operators group to the left:
`a - b - c` is `(a - b) - c`.

Notes:

- `is one of` takes values separated by commas, each at the `+`/`-` level.
  **Quirk:** inside another comma-separated list (the arguments of a call,
  `[...]`, `{...}`, the arguments of `run ... with`) the comma belongs to
  that list, so `f(c is one of 1, 2)` is a call with two arguments: a
  `one_of` with one item, and `2`. In parentheses the list is whole again:
  `f((c is one of 1, 2))` has one argument.
- `run f with a: x` without parentheses fills the rest of its position; see
  `core.md` §5.6. When it would be ambiguous the line is an error (E0117).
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
  "node": "one_of",
  "line": 2,
  "col": 8,
  "value": { "node": "name", "line": 2, "col": 8, "name": "c" },
  "items": [
    { "node": "text", "line": 2, "col": 24, "value": "(" },
    { "node": "text", "line": 2, "col": 29, "value": "[" }
  ],
  "negated": true
}
```

## 5. A whole file

`examples/reply/reply.prom` starts like this:

```prom
flow reply message as text, gives text:

    ask kind, answer is one of question, complaint, spam:
        Tin nhắn này của khách là câu hỏi, lời phàn nàn, hay tin rác?
```

and `prom ast examples/reply/reply.prom` starts:

```json
{
  "node": "file",
  "line": 1,
  "col": 1,
  "declarations": [
    {
      "node": "flow",
      "line": 5,
      "col": 1,
      "name": "reply",
      "inputs": [
        {
          "node": "input",
          "line": 5,
          "col": 12,
          "name": "message",
          "type": {
            "node": "named_type",
            "line": 5,
            "col": 23,
            "name": "text"
          }
        }
      ],
      "gives": {
        "node": "named_type",
        "line": 5,
        "col": 35,
        "name": "text"
      },
      "has_syntax_errors": false,
      "body": [
        {
          "node": "ask",
          "line": 7,
          "col": 5,
          "name": "kind",
          "about": null,
          "answer": {
            "node": "one_of_type",
            "line": 7,
            "col": 25,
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
  with `prompt` `""`; a test with two `expect` lines (E0110) keeps the last;
  `when` on a subject that is not a name (E0116) keeps the `when`; `ask` on
  the same line as a `:` (E0108) gives an empty body.
- Indentation the lexer could not match (E0004) can leave a block end with
  no block open at the top level; the parser skips it.
- Lines indented at the top level (E0103) are skipped with their block.

The diagnostics are printed to stderr in the format `prom check` uses:
lexer errors first, then parser errors, each in the order found.
