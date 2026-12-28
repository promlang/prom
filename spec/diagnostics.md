# Checker output format (`prom check --json`)

`prom check --json [file-or-folder]` prints what `prom check` finds as one
JSON document: every diagnostic (error or warning) and the summary of the
project (its modules, their flows, the questions each flow asks, and the
test counts). It is the same check as `prom check`; only the output differs.

The output is the **reference** for the checker written in prom itself
(milestone M5): that checker is correct when, for every file and project, it
reports the same diagnostics and the same summary as this command. It plays
the same role for the checker that [`tokens.md`](tokens.md) (`prom tokens`)
plays for the lexer and [`ast.md`](ast.md) (`prom ast`) for the parser.
Editors and other tools can read it too.

This document describes what the checker does today: the checker written
in prom (`selfhost/checker.prom`), as the Rust checker (`src/check.rs`,
removed after prom 0.16, spec/typed.md §6.62) did before it; the loading of
a project in `src/project.rs`, printing in `selfhost/output.prom`
(spec/typed.md §6.71). When it changes, this file changes with it.

## 1. Output

- One JSON document (§2), pretty-printed with an indent of two spaces,
  followed by a newline. An empty list is written `[]`. Keys are in the order
  of the tables below. Nothing is written to stderr.
- Strings are escaped as in `prom tokens` (`tokens.md` §1): `"` and `\` as
  `\"` and `\\`; newline, carriage return, tab, backspace and form feed as
  `\n`, `\r`, `\t`, `\b`, `\f`; other control characters below U+0020 as
  `\u00xx`. Non-ASCII characters are written as themselves.
- Exit codes are those of `prom check`: **0** when there is no error
  (warnings are fine), **1** when there is at least one error, **2** when the
  command is used the wrong way (the file or folder does not exist, an
  unknown option, two targets). With exit code 2 nothing is printed to
  stdout and the reason goes to stderr.
- `--json` may come before or after the file or folder. With no file or
  folder, the current folder is checked.

Designed so a prom program can build it with plain records and lists: every
object has fixed fields, every field name is a valid prom field name (none is
a keyword; the test counts are `tests` and `offline_tests`, never `test`, and
a flow's name is `name`, never `flow`), an absent value is `null` (a prom
`missing`), and nothing needs a map with arbitrary keys.

## 2. The document

| Key | Type | Meaning |
|---|---|---|
| `root` | string | The project's folder as the first line of `prom check` shows it: relative to the current folder when inside it (`.` when it is the current folder), otherwise absolute. It depends on where the command is run, so a comparison ignores it |
| `has_config` | yes/no | Whether the project has a `prom.toml`. Without one, the project is the file's folder (not its subfolders) and the built-in models are used (`core.md` §2.1) |
| `errors` | integer | The number of diagnostics whose `severity` is `"error"` |
| `warnings` | integer | The number of diagnostics whose `severity` is `"warning"` |
| `diagnostics` | list of diagnostic | Every problem found, in the order of §4 |
| `modules` | list of module | The modules reported on (§3), in the order of §4 |

### 2.1. Diagnostic

| Key | Type | Meaning |
|---|---|---|
| `severity` | text | `"error"` or `"warning"`. Codes starting with `E` are errors, codes starting with `W` warnings |
| `code` | text | The stable code: `E0260`, `W0280`, ... listed in [errors.md](errors.md) |
| `message` | text | The message `prom check` prints after the code |
| `file` | text or `null` | The file, relative to the project's root, with `/` between folders: `main.prom`, `billing/refund.prom`, `prom.toml`. `null` only for a problem that is in no file (§5) |
| `line` | integer or `null` | 1-based line where the problem starts |
| `col` | integer or `null` | 1-based column where the problem starts |
| `end_line` | integer or `null` | Line where the problem ends |
| `end_col` | integer or `null` | Column just **after** the last character of the problem: the range is half-open, so a problem on the name `nobody` at column 39 has `end_col` 45 |
| `label` | text or `null` | The short text `prom check` prints under the `^^^` marks, if any |
| `notes` | list of text | The `= note:` lines `prom check` prints, in order; `[]` when there are none |

Positions follow the rules of `prom tokens` (`tokens.md` §3): lines are
separated by `\n` only, and columns count **Unicode characters** (code
points) in the raw source, not bytes, not UTF-16 code units, not grapheme
clusters. `"é日😀"` is three columns, though `😀` is two UTF-16 code units;
a byte order mark counts as one column. An editor speaking LSP converts to
UTF-16 itself (`prom lsp` does).

The four position fields are all integers or all `null`. `end_line`
can be after `line` (a problem that covers several lines); `end_line` and
`end_col` are never before `line` and `col`, and are equal to them for an
empty range (§5).

### 2.2. Module

| Key | Type | Meaning |
|---|---|---|
| `name` | text | The module path, as in `use`: `/billing`, `/orders/status` |
| `file` | text | Its file, relative to the root as in a diagnostic: `billing.prom`, `orders/status.prom` |
| `flows` | list of flow | Its flows, in the order they are declared in the file |

### 2.3. Flow

| Key | Type | Meaning |
|---|---|---|
| `name` | text | The flow's name |
| `uses_ai` | yes/no | Whether the flow asks the AI: it has an `ask`, or it runs or hands over to a flow that does, at any depth. `prom check` prints `ai` or `fixed`, or `system` for a flow that does not ask the AI but reads files, followed then by `reads files` (also after `ai`; core.md §5.17). What a flow does outside is not in this document yet |
| `steps` | list of text | The names of the flow's own questions (`ask`), in source order, nested ones included. `prom check` prints them after `asks:` |
| `tests` | integer | The number of tests for this flow (tests are written in the flow's file). A test whose flow cannot be told (E0296) is not counted |
| `offline_tests` | integer | How many of them pin every question they reach with `pretend`, so `prom test --offline` runs them |

## 3. What is reported on

The same as `prom check` (`core.md` §2.1):

- With a `prom.toml`, the whole project: every module, every diagnostic.
- Without one, `prom check --json file.prom` reports on the file and the
  modules it uses (through `use`, `run` and `hand over to`, at any depth).
  `modules` lists only those, and diagnostics in the folder's other files
  are left out. A diagnostic in no file is always kept.
- Diagnostics from every stage are included: the lexer (`E00xx`), the parser
  (`E01xx`), loading the project and `prom.toml` (`E020x`), and the checker
  itself (the rest).

## 4. Order

The document is deterministic: the same project gives the same bytes.

- **Diagnostics** are sorted by:
  1. file: diagnostics with no file first, then by `file`, compared
     character by character by Unicode code point (so `billing.prom` <
     `main.prom` < `orders/status.prom`, and `prom.toml` sorts among the
     `.prom` files by its name);
  2. position: `line`, then `col`;
  3. `code`;
  4. then, to break remaining ties, `end_line`, `end_col`, `message`,
     `severity`, `label` and `notes`.

  The checker sometimes finds the same problem twice. Two diagnostics with
  the same code, the same range and the same message are listed once. This
  is the same list `prom check` prints, only sorted differently:
  `prom check` prints by file in the order the project was loaded
  (`prom.toml`, then the modules in the order below, a problem in no file
  last), then by where the problem starts, its code, where it ends and its
  message.
- **Modules** are in the order of their files' paths, compared folder by
  folder. **Quirk:** this is not plain string order when a file name and a
  folder name share a beginning: `a/x.prom` (folder `a`) comes before
  `a-b.prom`, because the folder name `a` is compared with `a-b.prom` as a
  whole.
- **Flows** are in declaration order within their module; **steps** in
  source order within their flow.

## 5. Problems with an odd place

- A problem that is in no file has `file`, `line`, `col`, `end_line` and
  `end_col` all `null`. Today only one does: a `.prom` file that cannot be
  read (E0200); its path is in the message.
- Problems with `prom.toml` (E0209) are in `file` `prom.toml`, at line 1,
  column 1, with an empty range: the TOML parser does not give a position.
- A file or folder name that is not valid (E0205) is reported on the file,
  at line 1, column 1, with an empty range.
- A problem found in a module that another module uses is reported where it
  is, in that module's file, not at the `use` or `run` that led to it.

## 6. Codes, messages and comparing two checkers

[stability.md](stability.md) §2.3 makes the **codes** stable and leaves the
**wording** free: messages and notes are written for people and get better
over time. Tools, editors included, should match on `code` and on the
position, never on the text.

The checker written in prom (`selfhost/`) was compared with the Rust
checker as follows, by `tests/selfhost_checker.rs` and by
`prom check --selfhost=compare`, until the Rust one was removed; since,
`tests/selfhost_checker.rs` compares it with the documents the Rust checker
gave (`tests/fixtures/golden/checker.txt`). Since milestone M6 its document
is whole: the syntax errors come from the lexer and the parser written in
prom too, and only the problems found while loading the project (E0200,
E0205, E0209) come from Rust.

- **Compared:** the whole document. For each diagnostic, `severity`,
  `code`, `file`, `line`, `col`, `end_line` and `end_col`, as a list in the
  order of §4, and its `message`, `label` and `notes`; and the whole of
  `has_config`, `errors`, `warnings` and `modules`. The prom checker prints
  the same words, because that is what people see. A change of wording is
  still not a breaking change.
- **Not compared:** `root`, which depends on the folder the command is run
  from; both checkers are given the same.

## 7. Example

The project in `tests/fixtures/diagnostics/golden/` has three files and a
`prom.toml`; `tests/diagnostics.rs` checks that `prom check --json`, run in
that folder, prints exactly `tests/fixtures/diagnostics/golden.json`. A
shorter example, `prom check --json when_not_exhaustive.prom` in
`tests/fixtures/errors/`:

```json
{
  "root": ".",
  "has_config": false,
  "errors": 1,
  "warnings": 0,
  "diagnostics": [
    {
      "severity": "error",
      "code": "E0260",
      "message": "no `when` for `spam`",
      "file": "when_not_exhaustive.prom",
      "line": 5,
      "col": 5,
      "end_line": 5,
      "end_col": 14,
      "label": null,
      "notes": [
        "every answer needs a path: add the missing `when` lines or an `otherwise:`"
      ]
    }
  ],
  "modules": [
    {
      "name": "/when_not_exhaustive",
      "file": "when_not_exhaustive.prom",
      "flows": [
        {
          "name": "f",
          "uses_ai": true,
          "steps": [
            "kind"
          ],
          "tests": 0,
          "offline_tests": 0
        }
      ]
    }
  ]
}
```

The same problem as `prom check` prints it:

```text
error[E0260]: no `when` for `spam`
 --> when_not_exhaustive.prom:5:5
  |
5 |     when kind is question:  finish with "q"
  |     ^^^^^^^^^
  = note: every answer needs a path: add the missing `when` lines or an `otherwise:`
```
