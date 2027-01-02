# Prom: core specification

Spec version **0.1**, implemented by prom 0.1.0. What may change during 0.x, and how, is described in [stability.md](stability.md).

> `prom check`, `prom run` and `prom test` implement this version. It replaces the early M0 syntax (`fn`, `->`, `match`, `provider`, `type {}`), which leaned too far toward programmers.
> The semantics (deterministic flow, per-step context, exhaustive branch checking) stay the same. Only the way you write it changes.

Prom is for **anyone who wants to work with AI**, not only programmers. Reading a `.prom` file should feel like reading a set of work instructions written in plain English, with prompts written in the author's own language.

---

## 0. Basic and advanced

PHP once served the low-cost web: you only needed to understand the structure and a few keywords to build a project. Prom has two levels.

**Basic**, enough for real work:

| Keyword | Used to |
|---|---|
| `flow` | declare a process, its inputs and its result |
| `ask ..., answer is ...` | ask the AI. The answer is `text`, `number`, `yes/no`, or `one of a, b, c` (an answer with spaces in quotes: `one of "needs reply", spam`) |
| `ask ..., with prices` | give the AI a document of your own: `prices.md` next to the file is found by name, nothing to declare |
| `when ... is ...` / `otherwise` | branch on an answer, a text or a number |
| `if` / `else` | branch on a condition, such as `is one of "yes", "y"` |
| `set ... to ...` | store a value |
| `for each ... in ...` | loop over a list |
| `for each n from 1 to 10` | count |
| `finish with` / `finish` / `stop with` | finish with a result, finish without one (`gives text, optional`), or stop because of an error |
| `hand over to` | pass the work to a flow in another file |
| `test` / `pretend` / `expect` | testing: `expect steps`, `expect result`, `expect stop` |

A single `.prom` file runs on its own, with no `prom.toml`. See `examples/reply/reply.prom`, and `examples/shop/shop.prom` for a document.

**Advanced**, as the project grows: record types (`has:`), named choices (`is one of:`), `list of`, `use ... as`, `knowledge` declarations (§4.3), model configuration in `prom.toml`, `run ... with`, `together`, built-ins for text, lists and files (§5.10), `repeat while` (§5.11), lookup tables, `table of` (§5.12), choices whose options carry fields (§5.13), copies of records with `with` (§5.14), `otherwise`, `sorted`, `div` and `mod` (§5.15), and bytes (§5.16).

Newcomers do not need the advanced level to get started. The basic level never depends on the advanced level.

---

## 1. Principles

1. **Structure is code, content is intent.** The structure (keywords, declarations, branches) has a strict syntax and is checked. The prompts inside the structure are free text, in any language.
2. **The structure reads like English sentences.** Use words (`ask`, `when`, `finish with`) and keep symbols to a minimum. No required `->`, `::`, `fn` or `{}`.
3. **Technical details live outside the `.prom` file.** Models, API keys and folder scanning settings go in `prom.toml`.
4. **Imports are optional.** The runtime finds modules, types and documents in the project by itself.
5. **Deterministic flow, per-step context, reproducible paths.** As in M0: the AI only returns typed values, and the structure decides which question runs next. Each question sees exactly the part it needs.

---

## 2. Project

### 2.1. Project root and `prom.toml`

The project root is the folder that contains `prom.toml`. The runtime finds it by walking up from the given file or folder, the way Node finds `package.json`.

**`prom.toml` is optional.** If none is found, the project root is the folder that contains the file being run, and the runtime uses two built-in models:

| Name | Model |
|---|---|
| `default` | `claude-opus-5-5` |
| `fast` | `claude-haiku-5-5` |

The core has no AI client in it. Questions go to a **provider**, a separate package installed only when needed (see [providers.md](providers.md)). The built-in models use the first provider that is installed and ready: `anthropic` (needs `ANTHROPIC_API_KEY`), then `claude-code` (uses Claude Code on this computer).

Without `prom.toml`, `prom check <file>` still loads the whole folder so names resolve, but reports only on that file and the modules it uses through `use`, `run` or `hand over to`: problems in other files of the folder are not shown and do not block `prom run` (those files are then not run, nor made ready to run: typed.md §6.64). `prom test <file>` runs only that file's tests. Give the folder (`prom check .`) to report on everything.

Create `prom.toml` only when you need a different model or provider:

```toml
[project]
name = "support-desk"

[models.default]
provider = "anthropic"
model = "claude-opus-5-5"
api_key = { env = "ANTHROPIC_API_KEY" }

[models.fast]
provider = "anthropic"
model = "claude-haiku-5-5"
api_key = { env = "ANTHROPIC_API_KEY" }

[scan]
exclude = ["tests/fixtures"]
```

- `provider` names the provider package that answers for this model (`prom-provider-<name>`). Without it, prom picks the first one installed and ready. See [providers.md](providers.md).
- `api_key = { env = "..." }` names the environment variable holding the key. A key is never written in the file.
- `[models.<name>]` declares models. A `.prom` file only refers to them by name (`using fast`). A question without `using` uses the `default` model.
- `[scan] exclude` lists folders not to scan. `.git`, `target`, `node_modules` and hidden folders are always skipped.
- `[run] max_repeat = N` sets how many times one `repeat while` loop may run before the run stops (§5.11). The default is 1,000,000.

### 2.2. File and folder names

- File and folder names **must be ASCII**: lowercase letters, digits, `_`, `-`. A file name with Vietnamese diacritics is an error (E0205), because file names pass through git, operating systems and URLs, and each of them encodes diacritics differently.
- Each file is a **module**. The full name of a module is its path from the project root, without `.prom`: the file `support/billing.prom` is the module `/support/billing`.
- The short name of a module is the last part of its path: `billing`.

### 2.3. Automatic name lookup (no imports needed)

When it runs, the runtime scans the project and builds a **name table** from the structure of every file: module names, type names, flow names. This table contains no prompts. It is cached by file content; a file that has not changed is not parsed again (see the parse cache in §10).

Rules for looking up a name:

| Kind of name | Where to look |
|---|---|
| Type (`has`, `is one of`) | The current file, then names set with `use ... as`, then the whole project if the name is unique |
| Module (`billing.handle`) | Names set with `use ... as`, then a module whose short name is unique in the project |
| Document (`with faq`) | A `knowledge` declaration in the file, then the only `faq.md` or `faq.txt` file in the project |

A name that appears more than once in the project must be stated explicitly, otherwise it is an error with a suggestion (E0206).

When comparing a name with a file name, `-` and `_` count as the same: `with refund_policy` finds `refund-policy.md`.

### 2.4. `use ... as`

Optional. Use it when you want a short name, or when a short name is ambiguous.

```prom
use /support/billing                     # short name: billing
use /finance/invoices/vat as vat         # short name: vat
```

A leading `/` means the path starts at the project root. Parts inside a module are written with dots: `billing.handle`, `vat.check`.

Two modules may refer to each other, because name lookup uses the name table of the whole project, not load order.

---

## 3. Writing a `.prom` file

### 3.1. Indentation and comments

- Blocks are defined by **indentation** and start with a line that ends in `:`. Use spaces only, not tabs.
- `#` starts a comment that runs to the end of the line, except inside a prompt.

### 3.2. Two reading modes

| Mode | Where | How it is read |
|---|---|---|
| **Structure** | Everywhere except prompts | Split into keywords, syntax checked |
| **Prompt** | The indented block right under an `ask ...:` line | Text kept as is: no comments, no special characters |

### 3.3. Names

- A name is made of letters, digits and `_`, and does not start with a digit: `ticket`, `refund_amount`, `topic2`.
- Letters with diacritics **are allowed** in names (`chủ_đề`) but not recommended. When exporting to JSON or an API, the runtime converts them to ASCII (`chu_de`). Two different names that produce the same ASCII form are an error (E0207).
- Names are compared after Unicode NFC normalization, so that letters with diacritics typed on different operating systems still match.

### 3.4. Values

| Kind | How to write it |
|---|---|
| Text | `"Xin chào"`. Escapes: `\"`, `\\`, `\n` (new line), `\t` (tab), `\r` (carriage return), `\u{1F600}` (any Unicode character by its hex number, 1 to 6 digits) |
| Number | `42`, `1.5`, `1_000_000` |
| Yes/no | `yes`, `no` (`true`, `false` also work) |
| No value | `missing` |
| List | `"a", "b" and "c"` when the list is the whole value of a line (§5.8), or `["a", "b", "c"]` anywhere. An empty list is `an empty list` (or `[]`) |
| Record | an indented block (§4.5), or `{ message: "Hi", escalate: no }`, or with its type: `reply { message: "Hi", escalate: no }` |
| Table (advanced) | `table of number` makes an empty one; keys are added with `set t["k"] to v` (§5.12). `table of number by integer` makes one keyed by integers |

---

## 4. Declarations in a file

The top level of a file holds the following kinds of declarations.

### 4.1. Record type: `has`

```prom
ticket has:
    subject: text
    body: text            "Nội dung khách gửi, giữ nguyên văn"
    email: text, optional
    tags: list of text
```

- Each line is a field: `name: type`, optionally followed by `, optional` and a description string.
- The description string can be in any language. It is sent to the AI when this type is the answer or the input of a question.
- A record type may hold itself, directly or through other records: `stmt has:` with `body: list of stmt`, or `section` holding a `list of part` whose `inside` is a `section, optional`. Such values are trees; a flow walks one by running itself on each part. A record cannot hold itself without a list or `optional` in between, or no value could ever be written. Such a type cannot be the answer of an `ask` (E0258): the AI's answers are checked with structured outputs (§6.1), which do not take a schema that refers to itself.

Built-in types:

| Type | Meaning |
|---|---|
| `text` | text |
| `number` | number |
| `integer` | whole number |
| `yes/no` | yes or no |
| `list of X` | a list of items of type `X` |
| `table of X` | a lookup table: text keys, each with a value of type `X` (advanced, §5.12) |
| `table of X by integer` | a lookup table whose keys are integers (advanced, §5.12) |

### 4.2. Named choices (advanced)

The basic way is to write the choices directly on the `ask` line (§5.1): `answer is one of billing, bug, other`. Explanations for each choice go in the prompt.

When you need to reuse a set of choices in several places, or want to attach a fixed description to each choice, declare it separately:

```prom
category is one of:
    billing    "Thanh toán, trừ tiền, hoàn tiền"
    bug        "Ứng dụng lỗi, crash"
    other
```

then write `answer is category`. Both ways give the same result: `when` must still cover every branch.

An answer may be written in quotes, here as on the `ask` line (§5.1): `"needs reply"   "A real person is waiting for an answer"`.

**Quoted text where an answer is wanted.** Wherever a value of a choice is wanted (a field of a record written out, a copy made with `with`, an item of a list, a value given to a flow with `run ... with`, `finish with`, `set` of a variable of the choice, `add ... to` a list of it, the value after `is`), quoted text spelled like one of its answers *is* that answer: with `tint: colour`, `paint { tint: "green" }` is the same as `paint { tint: green }`, on every engine. This is the only way a text becomes an answer. Quoted text that is not spelled like an answer is an error (E0261), and so is a text that is not written out, such as a variable holding text or `"gr" + "een"` (E0250): pick the answer for it with `when`. (A `pretend` in a test is the exception: there, other quoted text is an answer outside the list, §5.4.) For a choice whose options carry fields, a value is written with its type, `step.done` (§5.13); quoted text, like a bare answer, is only for comparing.

An option can also carry values of its own, written `question has:` with its fields below: see §5.13 (advanced).

### 4.3. Documents: `knowledge`

Basic use needs no declaration: `ask ..., with prices` gives the question the file `prices.md` (or `prices.txt`) found in the project (§2.3). Declare `knowledge` (advanced) only when the file name does not match, or the file is ambiguous:

```prom
knowledge policy from "docs/refund-policy-2026.md"
```

The path starts at the project root. The content is given to the AI only for questions that say `with policy`.

### 4.4. Flow

A flow is a process: it takes data, asks the AI, branches and returns a result.

```prom
flow handle ticket, gives reply:
    ...
```

Syntax of the first line:

```
flow <name> [<input> {and <input>}] [, gives <type> [, optional]]:
```

- Each input is a name. If a type with the same name exists, the input has that type: `ticket` has type `ticket`. For a different type, use `as`: `document as text`.
- An input of a record type guarantees that the record has every field of the type, of the right type; optional fields that are not there are `missing` when read (the record is not changed: it still shows without them). Records are **open**: a record given to a flow keeps the fields its type does not declare, also inside lists and other records, and passes them on unchanged (§5.6). The flow can only read the fields of the type. Answers of the AI are the exception: they have exactly the fields of their type, and nothing else (§6.1).
- Multiple inputs are joined with `and`: `flow refund ticket and order, gives reply:`.
- `gives` declares the result type. Leave it out if the flow returns nothing.
- `gives text, optional` (any type, then `, optional`) says the flow may also end **without a result**: a plain `finish` ends it with `missing` (§5.7). This is a normal ending, not an error: `prom run` prints nothing, and `prom serve` answers `{"result": null}`. A flow that runs it gets an optional value; check it with `is not missing` (§5.3).

### 4.5. Records as blocks

Anywhere a record is expected, you can write the type name and list the fields indented below it:

```prom
finish with reply:
    message: "Yêu cầu của bạn đã được chuyển cho kế toán."
    escalate: yes
```

The one-line form `{ message: "...", escalate: yes }` also works when the type is clear from context, and `reply { message: "...", escalate: yes }` names the type.

---

## 5. Statements in a flow

### 5.1. `ask`: ask the AI

```prom
ask topic about ticket, answer is one of billing, bug, other, using fast:
    Đọc ticket và xác định khách đang gặp vấn đề thuộc nhóm nào.
    Nếu nhắc nhiều vấn đề, chọn vấn đề khách bức xúc nhất.
```

Syntax of the first line:

```
ask <name> [about <value> {and <value>}], answer is <type>
    [, using <model>] [, with <document> {and <document>}]:
```

- `<name>` is both the name of the question (used in tests and traces) and the name of the variable that holds the answer.
- `about` lists the values the AI can see: variables (`ticket`) or fields (`vendor of extracted`, which the AI sees under the name `vendor`). Without `about`, the AI sees all inputs of the flow.
- `answer is` is the answer type. The most common is **a set of choices written on the same line**: `answer is one of approve, reject`. Other options are built-in types (`text`, `yes/no`...), declared record types, and `list of X`.
- **Answers with spaces** are written in quotes: `answer is one of "needs reply", spam, "follow up"`. A quoted answer is used exactly as written everywhere: in `when kind is "needs reply":`, in `pretend kind is "needs reply"`, in `expect result: "needs reply"`, and in the list of answers sent to the AI. Quoted text spelled like an answer *is* that answer (`"spam"` and `spam` are the same); in a test, any other quoted text is an answer outside the list (§5.4).
- `using` picks a model from `prom.toml`. The default is `default`.
- `with` adds documents for this question only.
- The indented block right below is the **prompt**, read as is.
- Question names must be unique within a flow, with one exception: two `ask` lines in branches that never both run may share a name (§5.2).

### 5.2. `set` and `add`

```prom
set total to sum of amount in items of extracted
set booked to an empty list
add line to booked
```

- `set` creates a new variable or changes the value of an existing one. It cannot change the flow's inputs or the answers of `ask`.
- `add x to list` appends an item to the end of a list.
- `set item i of xs to x` replaces item number `i` of the list `xs`
  (counted from 1, as `item i of xs` reads it). `x` must have the type of
  the list's items (E0250); a number outside the list stops the run, as
  `item i of xs` does. Like `add`, it works only on a list made in this flow
  with `set` (E0243), and changes `xs` only: another variable set to the
  same list keeps the old item. When nothing else holds the list, the item
  is written where it is, so a loop that fills a list by position costs no
  copies (advanced):

  ```prom
  set counts to 0, 0, 0
  for each n in numbers:
      set i to n mod 3 + 1
      set item i of counts to item i of counts + 1
  ```
- A record can be added as a block (advanced), like `finish with reply:` (§4.5). `add to list:` takes the record type from the list; `add token to list:` names it:

  ```prom
  add to tokens:
      kind: "symbol"
      text: c
  ```
- Variables are scoped to the whole flow, except variables of a `for each` loop.
- **The same name in branches that never both run.** Two `ask` lines, two `set` lines, or one of each may make the same name when they sit in branches that exclude each other: different branches of one `when` group (`otherwise` included), or the `if` and the `else` (or `else if`) of one `if`. They must give it the same type (E0246). After the branches, a name that an `ask` makes in any of them can be used only if every branch that goes on makes it; a branch that ends with `finish`, `stop` or `hand over to` does not need to. Otherwise the name is unknown there (E0240), not optional. (A name made only by `set` lines is a variable of the whole flow, as above.) Anywhere else, the same name twice is still an error (E0241, E0242).

  ```prom
  when kind is urgent:
      ask draft, answer is text:
          Draft a reply that says I will call back within two hours.
  when kind is "needs reply":
      ask draft, answer is text:
          Draft a reply that says I will answer by Friday.
  otherwise:
      finish
  finish with draft
  ```

  Tests name the question once (`pretend draft is "..."`, `expect steps: kind, draft`): whichever of the two ran is the one that counts.
- A variable gets its type from its first value. A variable that starts out without a value takes the type of the first value it gets later (advanced):

  ```prom
  set found to missing
  for each word in words:
      if found is missing and word starts with "re":
          set found to word
  if found is not missing:
      finish with found
  ```

  The rule: when a variable is first set to `missing`, the first `set` after it, in the order the flow is written, that gives it a value decides its type, and the variable is **optional** (it may still be missing). So `found` above is optional text. Read it as any optional value: check `is not missing` first (§5.3), and give it only values of that type or `missing` (E0250). A variable first set to an optional value, like `t as number`, has that optional type from the start.

### 5.3. `if`

```prom
if eligible of assess and amount of assess is not missing and amount of assess is more than 5_000_000:
    hand over to accounting.review
else if eligible of assess:
    ...
else:
    ...
```

Comparisons:

| Written | Meaning |
|---|---|
| `a is b`, `a is not b` | equal, not equal |
| `a is missing`, `a is not missing` | has no value, has a value |
| `a is one of x, y, z`, `a is not one of x, y, z` | equal to one of the values, or to none of them. Works for text, numbers and answers of a choice |
| `a is one of names` | `names` is a list: whether `a` is an item of it |
| `a is more than b`, `a is less than b` | larger, smaller (numbers) |
| `a is at least b`, `a is at most b` | larger or the same, smaller or the same (numbers) |
| `a is not more than b`, ... | the same as `not (a is more than b)` |
| `and`, `or`, `not` | and, or, negation |

The symbols `>`, `<`, `>=`, `<=`, `==` and `!=` are also accepted (advanced): `a > b` is `a is more than b`, `a >= b` is `a is at least b`, `a == b` is `a is b`. `prom fmt` (§10) writes them in words.

The values after `is one of` run to the end of the condition, separated by commas. Inside the values of a call, a list `[...]` or a record `{...}`, the comma belongs to them, so put the condition in parentheses there: `[(c is one of "a", "b"), yes]`.

**Checking first, then going on.** A value that may be missing is read only where a check says it has a value (W0280): inside `if x is not missing:`, in the rest of an `and` after `x is not missing`, or in the rest of an `or` after `x is missing`. When one branch of an `if` always ends the flow (`finish`, `stop`, `hand over to`), what the other branch knows holds for the rest of the block, so there is no need to nest:

```prom
if customer of order is missing:
    finish with "no customer"
set name to name of customer of order     # no warning: the value is there
```

The same goes for an `else:` that ends the flow, and for `is not <option>` on a choice with fields (§5.13). Setting the value again (`set x to ...`) cancels what was known about it, and a check inside a loop says nothing after the loop.

### 5.4. `when` / `otherwise`

Branches on the answer of an `ask` that has a set of choices:

```prom
when topic is billing:  hand over to billing.handle
when topic is bug:      hand over to bugs.handle
otherwise:
    ...
```

- `or` puts several answers in one branch: `when kind is question or complaint:`. Each answer still counts on its own: one missing from every branch is an error (E0260), and one handled in two branches is a warning (W0262).
- Consecutive `when` lines **on the same value** form a group. Each branch is written on one line after the `:`, or as an indented block.
- **Every branch must be covered:** a `when` group on a set of choices must cover every choice, or have `otherwise`. A missing branch is an error (E0260). This way every input has a defined path.
- A bare name after `is` is an answer unless the flow has made a value with that name: then it is that value, as anywhere else, and the line is an error (E0261). Write the answer in quotes (`when mood is "sad":`) or give the value another name.
- **`otherwise` also catches an answer outside the list.** The AI is held to the listed answers, but a model can still reply with something else. If the first `when` group on a question's answer has `otherwise`, such a reply goes there at once. Without `otherwise`, the runtime asks again, and stops with an error after 3 wrong answers. So `otherwise` is useful even when every answer has its own `when`: it says what to do when the AI does not keep to the list.
- On a single line, `ask` cannot follow the `:`, because `ask` needs a prompt block below it.
- **`when` on text or a number** works the same way, with the values written out: `when c is "(" or "[":`, `when n is 0:`. Text and numbers have no closed list of values, so such a group must have `otherwise:` (E0263). Only values written out are allowed after `is` (E0264); to compare with a value kept in a name, use `if`.

```prom
when c is "(" or "[":
    set depth to depth + 1
when c is ")" or "]":
    set depth to depth - 1
otherwise:
    add c to rest
```

```prom
when kind is question:   ...
when kind is complaint:  ...
when kind is spam:       ...
otherwise:
    stop with "Could not classify; passing to a person"
```

A test reaches that branch by pretending an answer in quotes that is not in the list: `pretend kind is "unclear"`.

- **Quoted answers** (§5.1) are written in quotes after `when` too: `when kind is "needs reply":`. Messages show them in quotes: ``no `when` for `"needs reply"` ``.

### 5.5. `for each`

```prom
for each line in items of extracted:
    ask account about line and vendor of extracted, answer is account_type, using fast:
        Xếp dòng hàng này vào tài khoản chi phí phù hợp nhất.
    add { line: line, account: account } to booked
```

Each loop iteration asks the AI once, each time with its own context.

- **Counting:** `for each n from 1 to count of items:` runs the block once for each whole number from the first value to the second, both included. Both values are integers (E0250). If the first is larger than the second, the block does not run.
- The loop's item, or its number, belongs to the loop: it cannot be changed with `set` (E0243).
- To repeat while a condition holds, see `repeat while` (§5.11, advanced).

### 5.6. Calling another flow

```prom
set result to run billing.handle
set result to run billing.handle with ticket: other_ticket
hand over to billing.handle
```

- `run X` runs flow `X` and takes its result.
- **Passing by name:** any input of the called flow that has the same name as a variable in the current flow is passed automatically. To pass something else, write `with name: value`.
- **Values keep their shape.** A value given to an input is checked against the input's type when the flow starts: a record must have every field of its type, and a value that does not fit stops the run with an error. Nothing is taken away: a record keeps the fields its type does not declare (§4.4), so a flow can take a record with more fields than it needs, and give it back whole. A value that already has the type is shared, not copied, and is not checked again each time it is given to a flow, so passing a long list around costs nothing.
- `hand over to X` is short for `finish with run X`: it hands the work over to the other flow completely and uses its result as the current flow's result.
- **`run` is a whole value.** The values after `with` run to the end of the line, so `run` stands only as the whole value: of `set ... to`, `finish with`, `add ... to`, `stop with`, `for each ... in`, an `if` or `repeat while` condition, or a line of its own. Anywhere else, inside a larger value, even in parentheses and even without `with`, it is an error (E0117): give its result a name on a line of its own first, `set size to run size with line: x`, then use `size`. A value that calls a flow in the middle reads in two places at once, and the step that may ask the AI is easy to miss; a line of its own puts each step where it is seen. `prom fmt` (§10) moves such a `run` out for you.

### 5.7. `finish` and `stop`

```prom
finish with answer
finish                       # flow without gives, or with gives ..., optional
stop with "Tổng tiền không khớp"
```

- `finish` ends the flow and returns the result.
- A plain `finish` ends a flow without `gives`. In a flow with `gives text, optional` (§4.4), it ends the flow normally with no result (`missing`): use it when there is nothing to give back, such as no reply for spam, or a message left for a person. In a flow whose `gives` is not optional, it is an error (E0271).
- `stop` stops the flow with an error. The error propagates to the calling flow. Keep it for real errors; a flow that just has nothing to give back uses `finish` with `gives ..., optional`.
- In a flow with `gives`, every path must end with `finish`, `stop`, or `hand over to` (E0270).

### 5.8. Expressions

- Values, variables, fields (`vendor of invoice`), items (`item 1 of lines`). Items are numbered from 1: `item 1 of l` is the first item. Fields and items have a shorter form too (advanced): `invoice.vendor`, `lines[1]`. On a table, `t["k"]` is the value of a key (§5.12).
- `+ - * /` for numbers, `+` joins text and joins lists. Text joins only with text: `"Total: " + total as text`.
- Built-ins are written as **phrases**: `count of x` (the items of a list, the characters of a text, the keys of a table), `sum of amount in lines` (the field `amount` of each record of `lines`, added up). More built-ins for text, lists and files are in §5.10 and §5.15 (advanced).
- Expressions never call the AI. Only `ask`, and `run` of a flow that has `ask`, call the AI.
- Parentheses only group: `count of (a + b)`, `item (n + 1) of l`.

**How phrases are read** (advanced). Each phrase is a call of a built-in, the same as before it had a phrase, so it runs the same way; only the way it is written is new. The words of a phrase are not reserved: `count`, `first`, `items`, `sorted` and the others are still names a flow can use for its own values. A word starts a phrase only where it is followed by the rest of the phrase (`count of`, `items 1 to`, `is a letter`); anywhere else it is a name.

The phrases, from the ones that hold on tightest:

| Level | Written | Reads as |
|---|---|---|
| 1 | `count of x`, `length of t`, `first of l`, `last of l`, `keys of t`, `lines of t`, `characters of t`, `character of n`, `character code of c`, `character codes of t`, `read file p`, `digest of b`, `empty bytes` | the word, then **one value** after `of`: a name, a literal, a value in parentheses, or another such phrase. `count of keys of t` is `count of (keys of t)` |
| 1 | `name of customer`, `item i of l`, `byte i of b`, `<kind> at i of b` (§5.16) | a field and an item, read the same way: `count of items of order` is `count of (items of order)`, `name of customer of order` is `name of (customer of order)` |
| 1 | `sum of f in l`, `characters a to b of t`, `items a to b of l`, `bytes a to b of b` | the same, with a field name after `sum of` and two positions, each a value with `+ - * /`, before `of`: `characters 2 to n - 1 of t` |
| 1 | `position of p in t`, `position of p in t from i` | one value after `of` and one after `in`, as above; the start after `from` is a value with `+ - * /`, as a position is: `position of p in t from k + 1` |
| 2 | `-x`, `bit not x` | minus; every bit flipped (§5.15) |
| 3 | `x as text`, `t as number`, `t as integer`, `t trimmed`, `t lowercased`, `t uppercased`, `t normalized`, `t decomposed`, `l sorted`, `l sorted by f`, `t split by s`, `l joined with s`, `a div b`, `a mod b`, and the integers as bits (§5.15): `a bit and b`, `a bit or b`, `a bit xor b`, `a shifted left by n`, `a shifted right by n`, `a rotated left by n`, `a rotated right by n`, `a wrapping plus b`, `a wrapping minus b`, `a wrapping times b`, `a as unsigned text`, `a as hex`, and `x as bytes`, `b as hex` (§5.16) | after a value, read from the left: `t trimmed split by " "` splits the trimmed text. The value after `by`, `with`, `div`, `mod`, `bit and` and the others is a level 1 or 2 value, as on the left: `h bit xor c wrapping times p` is `(h bit xor c) wrapping times p` |
| 4 | `* /`, then `+ -` | arithmetic, as usual |
| 5 | `t starts with p`, `t ends with p`, `t contains p`, `c is a letter`, `c is a digit`, `c is a mark`, `c is not a letter`, ... | yes/no, at the level of a comparison: `t starts with "a" + b` is `t starts with ("a" + b)`. Like comparisons (§5.3), they do not chain (E0112) |
| 6 | `x otherwise d` | the lowest, just above `not`, `and` and `or`, and read from the right: `a otherwise b otherwise 0` is `a otherwise (b otherwise 0)` |

Why these levels:

- **`of` takes one value.** A phrase like `count of l + 1` reads as `(count of l) + 1`, the way it is said, and the way `count(l) + 1` was. A longer value goes in parentheses: `count of (a + b)`. The value can itself be a phrase, read from the right, so `count of keys of t` needs no parentheses.
- **Phrases after a value hold on tighter than arithmetic**, so that `"n = " + n as text` turns only `n` into text, and `n div 2 + 1` divides first. They hold on less tightly than `-`, so `-7 div 2` is `(-7) div 2`, which is -4 as before.
- **Yes/no phrases sit with the comparisons** because they give yes/no, like `is`: `if t starts with "#" and n > 0` needs no parentheses.
- **`otherwise` comes last** because its default is often a whole value: `t["x"] otherwise n + 1`. It is still above `and` and `or`, so `x otherwise no and y` gives `(x otherwise no) and y`.

Where a phrase word is also a word of the language, the rule is:

| Word | Elsewhere | How they are told apart |
|---|---|---|
| `otherwise` | `otherwise:` after `when` (§5.4) | `otherwise:` stands at the start of a line; the phrase is always after a value. |
| `as` | inputs (`n as integer`), `use ... as` | those are in declarations, never in a value. In a value, `as` must be followed by `text`, `number`, `integer`, `hex` or `unsigned text`. |
| `in` | `for each x in l` | `for each x in` reads a name, then `in`; `sum of f in l` reads a field name after `sum of`, and `position of p in t` one value. None is inside another's value. |
| `position` | a field `position` (`position of cursor`) | `position of x` is the built-in only when `in` follows `x`; anywhere else it is the field, as before. |
| `bit`, `shifted`, `rotated`, `wrapping` | names of the flow's own | each is a phrase only followed by the rest of it after a value (`bit and`, `bit or`, `bit xor`, `shifted left by`, `rotated right by`, `wrapping plus`, ...), and `bit` before `not` at the start of a value; anywhere else they are names. |
| `with` | `run f with a: x`, copies `r with a: x` (§5.14), `finish with`, `stop with` | the phrases with `with` are `starts with`, `ends with` and `joined with`: `with` comes right after `starts`, `ends` or `joined`. `with` after anything else is the old meaning. |
| `to` | `set x to`, `for each n from 1 to n` | `characters a to b of t` and `items a to b of l` read the first position, then `to`. In `set characters to ...`, the word after `characters` is `to`, so it is the name `characters`. |
| `is` | `x is a`, an answer named `a` (§5.4) | `x is a letter`, `x is a digit` and `x is a mark` are the phrases; `x is a` followed by anything else compares `x` with `a`. A choice can have an answer `a`; its comparison is `x is a`, which a phrase never ends with. |
| `is more than`, `is less than`, `is at least`, `is at most` | an answer named `more`, `less` or `at` | only `more than`, `less than`, `at least` and `at most`, two words, make a comparison; `x is more` alone compares `x` with the answer `more`. |
| `of` | the phrases above | after a built-in phrase word it is that phrase (`first of l`); after any other name followed by a value it is a field (`total of order`). In the position of `item ... of` or `characters ... to ... of`, `of` ends the position: put a field there in parentheses. |
| `item` | a name of the flow's own (`for each item in l`) | `item` starts an item only before a number, a text, a name that is not a word of the language, or parentheses followed by `of`. `item and x`, `item,` and `item + 1` use the name. |
| `and`, `,` | `a and b` (yes/no), the values of `run f with a: x, b: y`, `is one of x, y` | a list in words is only the whole value of a line and needs a comma; `with` and `is one of` take the commas after them, as before. |
| `an` | a name `an` | `an empty list` is the three words together; `an` followed by anything else is a name. |

- `characters` and `items` start a range only when the next word can start a value (a number, a name, or parentheses followed by `to`): `characters 1 to 3 of t`, but `set items to [1]` and `items - 1` use the name `items`. Before such a value, a name the flow uses as `items` is read as a range; write `items[i]` or give it another name.
- `read file p` needs a value after `file`, so `read` and `file` stay usable as names.

**Fields, items and lists in words.** The dots, brackets and symbols have words too. They read and run the same as the symbols (the same tree, the same steps), so the two can be mixed; the words are the form to write, and `prom fmt` (§10) writes them.

| Words | Symbols (advanced) |
|---|---|
| `vendor of invoice`, `name of customer of order` | `invoice.vendor`, `order.customer.name` |
| `item 2 of lines`, `item n - 1 of lines`, `item (count of l) of l` | `lines[2]`, `lines[n - 1]`, `l[count of l]` |
| `set colors to "red", "green" and "blue"` | `set colors to ["red", "green", "blue"]` |
| `set found to an empty list` | `set found to []` |
| `a is more than b`, `a is less than b`, `a is at least b`, `a is at most b` | `a > b`, `a < b`, `a >= b`, `a <= b` |

- **A field is `<name> of <value>`**, read from the right like the phrases: `count of lines of invoice` is `count of (lines of invoice)`. A built-in phrase word always wins over a field of the same name: `count of x`, `length of x`, `first of x`, `last of x`, `keys of x`, `lines of x`, `characters of x`, `character of x` are always the built-in, whatever `x` is, so the meaning of a line never depends on the types. Such a field is read with a dot: `invoice.lines`. The checker says so when it sees a record there (E0250, with a note). A module path keeps its dot: `billing.handle`, `billing.ticket`.
- **An item is `item <position> of <list>`.** The position is a value with `+ - * /`, as in `characters a to b of t`. A name followed by `of` inside a position is not read as a field (`item n of l` is the item numbered `n`, not the field `n` of `l`): a field or a phrase in a position goes in parentheses, `item (count of l) of l`, `item (pos of p) of tokens of p`. `item` starts an item only when what follows can be a position and then `of`; anywhere else `item` is a name, so `for each item in lines` and `add item to found` still work.
- **Lists in words.** Where a value is the whole rest of a line (`set ... to`, `finish with`, `for each ... in`, a field of a record block, the values of a test), items separated by commas are a list, with `and` before the last one if you like: `"a", "b" and "c"`, or `"a", "b", "c"`. A list of one item, and a list inside another value, keep the brackets: `["a"]`, `count of ["a", "b"]`, `add [1, 2] to rows`. Two items need a comma: `a and b` alone is yes/no, `a, b` is a list. The items are read without `and` and `or`, so an item that uses them goes in parentheses: `(a and b), c`. `is one of` reads commas too, so it goes in parentheses inside such a list: `(x is one of 1, 2), y`.
- **Tables keep their brackets.** `t["apple"]` is the value of the key `"apple"`; a key is not a position, and `set t["apple"] to 3` writes it. `item "apple" of t` reads the same value, but the bracket is the form to write for tables (advanced, §5.12).

**`run` stands on its own line.** `run` is never part of a larger value (§5.6). To use its result in one, give it a name first:

```prom
set size to run size with line: x
if size is at most level:
    ...
```

**The old way.** Built-ins were written as calls: `count(x)`, `sum(lines, amount)`, `value_or(x, d)`. They still work in this release, with a warning that names the phrase (W0120), and stop working in a later one. `prom fmt` (§10) rewrites them. The phrase for each built-in:

| Old call | Phrase |
|---|---|
| `count(x)`, `length(t)`, `first(l)`, `last(l)`, `keys(t)`, `lines(t)`, `characters(t)` | `count of x`, `length of t`, `first of l`, `last of l`, `keys of t`, `lines of t`, `characters of t` |
| `character_of(n)` | `character of n` |
| `sum(lines, amount)` | `sum of amount in lines` |
| `value_or(x, d)` | `x otherwise d` |
| `text_of(x)`, `number_of(t)`, `integer_of(t)` | `x as text`, `t as number`, `t as integer` |
| `starts_with(t, p)`, `ends_with(t, p)`, `contains(t, p)` | `t starts with p`, `t ends with p`, `t contains p` |
| `split(t, s)`, `join(l, s)` | `t split by s`, `l joined with s` |
| `trim(t)`, `lower(t)`, `upper(t)`, `normalize(t)`, `decompose(t)` | `t trimmed`, `t lowercased`, `t uppercased`, `t normalized`, `t decomposed` |
| `sort(l)`, `sort(l, f)` | `l sorted`, `l sorted by f` |
| `part(t, a, b)` on text, on a list | `characters a to b of t`, `items a to b of l` |
| `item(l, i)` | `item i of l` |
| `is_letter(c)`, `is_numeric(c)`, `is_mark(c)` | `c is a letter`, `c is a digit`, `c is a mark` (and `c is not a letter`, ...) |
| `div(a, b)`, `rem(a, b)` | `a div b`, `a mod b` |
| `read_file(p)` | `read file p` |

---

### 5.9. `together` (advanced)

Questions to the AI take seconds each. When several do not depend on each other, `together` asks them at the same time:

```prom
together:
    ask summary, answer is text:
        Summarize the ticket in two sentences.
    ask mood, answer is one of calm, upset, angry:
        How does the customer feel?
    set history to run crm.lookup

finish with report:
    summary: summary
    mood: mood
    history: history
```

- Each line inside `together` is one **branch**: an `ask` or a `set`. Branching, loops and endings come after the block (E0300). A branch with several steps is a flow of its own, called with `run`.
- The block ends when every branch has finished. The line after it sees every result. There is no separate `await`: nothing started inside the block can outlive it.
- Branches see every value from before the block. They do not see each other's results: a branch that reads what another branch makes is an error (E0301), and two branches cannot make the same name (E0302). This is what keeps the path deterministic: no branch can see a value that is there or not depending on which branch was faster.
- Values from before the block are shared, not copied, and cannot change while the block runs. Each branch hands back exactly one value. There are no locks and no queues between branches.
- Results, the path and the trace are recorded in the order the branches are written, whatever order they finish in, so `expect steps` and `pretend` work as usual. If several branches fail, the error of the first one written is reported.

### 5.10. Working with text and files (advanced)

Most flows never need this section: the AI reads and writes text for you. These built-ins are for the parts of a job that must be exact every time, such as reading a file, cutting text into pieces, or turning a number into text. They never call the AI, so a flow that uses only them is deterministic (§6.3).

```prom
flow first_words path as text, gives list of text:
    set words to an empty list
    for each line in lines of read file path:
        set clean to line trimmed
        if clean is not "" and not clean starts with "#":
            add first of (clean split by " ") to words
    finish with words
```

**Text**

| Written | Gives | Meaning |
|---|---|---|
| `a + b` | text | joins two texts. Text and a number do not mix: write `"n = " + n as text` (E0250) |
| `length of t` | integer | number of characters (Unicode characters, so `length of "chào"` is 4) |
| `characters of t` | list of text | one text per character |
| `characters a to b of t` | text | characters `a` to `b`, counted from 1, both included: `characters 2 to 4 of "prompt"` is `"rom"`. Positions outside the text are clamped; `a` after `b` gives `""` |
| `t starts with p`, `t ends with p`, `t contains p` | yes/no | whether `t` starts with, ends with, or contains `p` |
| `t split by sep` | list of text | the pieces of `t` between each `sep`: `"a,b,,c" split by ","` is `["a", "b", "", "c"]`. `sep` cannot be `""`; use `characters of t` |
| `lines of t` | list of text | the lines of `t`. A `\r` at the end of a line is dropped, and so is a final empty line |
| `list joined with sep` | text | joins a list of text with `sep` between items |
| `t trimmed` | text | `t` without spaces, tabs and line breaks at the start and the end |
| `t lowercased`, `t uppercased` | text | `t` in lowercase or uppercase, for every language |
| `x as text` | text | text, a number, yes/no or an answer of a choice, written as prom shows it: `42`, `1.5`, `yes`, `billing` |
| `t as number` | number, optional | the number written in `t` (`42`, `-1.5`, `1_000`), or `missing` if `t` is not a number. Check it with `is not missing` before using it (W0280) |
| `t as integer` | integer, optional | the whole number written in `t` the way prom writes integers (`42`, `-7`, `1_000`), or `missing` if `t` is anything else: a fraction (`1.5`, `2.0`), spaces, or a number too large for an integer. Check it with `is not missing` before using it |
| `position of p in t` | integer, optional | where the text `p` first starts in `t`, counted in characters from 1, or `missing` when it is not there: `position of "ca" in "abcab"` is 3. `position of "" in t` is 1 |
| `position of p in t from i` | integer, optional | the same, looking from character `i` on: `position of "ab" in "abcab" from 2` is 4. An `i` below 1 looks from the start; past the end of `t`, `p` is not found (but `""` is found just after the last character) |

**Characters**

Rarely needed: these are for programs that read text one character at a time, like prom's own lexer (`selfhost/lexer.prom`). They follow Unicode, so they work the same for every language.

| Written | Gives | Meaning |
|---|---|---|
| `t is a letter` | yes/no | whether `t` is not empty and every character is a letter in any script (Unicode `Alphabetic`): `a`, `đ`, `名` |
| `t is a digit` | yes/no | whether `t` is not empty and every character is a digit or number sign in any script (Unicode `Numeric`): `7`, `٣`, `²`, `½` |
| `t is a mark` | yes/no | whether `t` is not empty and every character is a combining mark (Unicode `Mark`), such as an accent typed as its own character |
| `t normalized` | text | `t` in Unicode NFC, the form prom compares names in (§3.3): an accent typed as its own character is joined to its letter |
| `t decomposed` | text | `t` in Unicode NFD, the opposite of `normalized`: a letter with accents is written as the letter followed by each accent as its own character, which `is a mark` finds. Leaving the accents out gives a name without them, as JSON writes names (§3.3): `"đề"` has 2 characters, `"đề" decomposed` 4 (`đ` is a letter of its own, not `d` with an accent) |
| `character of code` | text | the character with that Unicode number: `character of 13` is a carriage return, `character of 65279` a byte order mark. A number that is not a character stops the run with an error |
| `character code of c` | integer | the Unicode number of `c`, which must be one character: `character code of "A"` is 65, `character code of "đ"` is 273. Anything else (`""`, `"ab"`, a letter and an accent typed as its own character) stops the run with an error |
| `character codes of t` | list of integer | the number of each character of `t`, in order: `character codes of "hé"` is `[104, 233]` |

`for each code in character codes of t` goes through the text one
character at a time without making the list, as `for each c in characters
of t` does. With codes, a program that measures text needs one comparison
per character (spec/system.md §3):

```prom
# How many bytes of UTF-8 a text takes.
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
```

**Lists**

| Written | Gives | Meaning |
|---|---|---|
| `list[i]` | an item | item number `i`, counted from 1. The same as `list[i]`. A number outside the list stops the run with an error |
| `first of list`, `last of list` | an item | the first or the last item. An empty list stops the run with an error |
| `items a to b of list` | a list | items `a` to `b`, with the same rules as `characters a to b of t` on text: counted from 1, both included, clamped to the list; `a` after `b` gives `[]` |

**Files**

| Written | Gives | Meaning |
|---|---|---|
| `read file path` | text | the content of a UTF-8 file in the project |

- `path` starts at the project root (§2.1), like `knowledge`. It must stay inside the project: an absolute path, a `..`, or a link that leads outside stops the run with an error. So does a file that does not exist or is not UTF-8 text.
- The AI never sees the file unless you pass the text to a question in `about`.
- A project whose `prom.toml` grants folders outside it (§5.17) may read there too. Unlike the operations of §5.17, `read file` with a path written out outside the project and its grants is not an error before running (E0420): it is refused while running, as it always was, so a program accepted before is accepted now. `read text of file`, `read bytes of file` and `file p exists` (§5.17) also read files, and can be tried with `try`; so can `read file`.

**Flows that run themselves**

A flow can `run` itself, and two flows can run each other. This is how you repeat work when a `for each` is not enough, for example to walk through text one character at a time:

```prom
flow count_down n as integer, gives list of integer:
    if n is at most 0:
        finish with an empty list
    set rest to run count_down with n: n - 1
    finish with [n] + rest
```

- Flows can call each other up to 1000 levels deep. Deeper than that, the run stops with an error. Every recursive flow needs a case that finishes without running itself again.
- In the browser playground (WebAssembly) the limit is 250 levels: there the run shares the browser's stack, about 1 MB, which the page cannot make larger. Chrome reaches about 1300 levels before that stack runs out, so the limit leaves a wide margin; `playground/test-depth.sh` checks it. Deeper than 250 gives the same error as above, never a crash.
- Each level is a normal `run`: its own values, its own result (§5.6).

### 5.11. `repeat while` (advanced)

When the number of rounds is not known in advance, `repeat while` runs its block again and again for as long as its condition is `yes`:

```prom
set col to 1
repeat while col is at most length of line:
    set c to characters col to col of line
    ...
    set col to col + 1
```

- The condition is checked before each round, so the block may not run at all. It is a yes/no condition, like `if` (E0255).
- There is no `break` or `continue`. To leave early, make the condition `no`, or end the flow with `finish` or `stop`.
- **Limit.** A loop whose condition never becomes `no` would run forever. Each `repeat while` may run at most 1,000,000 rounds per time it is reached; one more stops the run with an error naming the loop's line. Raise the limit in `prom.toml`:

  ```toml
  [run]
  max_repeat = 5000000
  ```

- Most loops do not need this: `for each ... in` and `for each ... from ... to` always end.

### 5.12. Tables (advanced)

A table looks a value up by a name: the price of a product, the type of a
variable, the number of times a word was seen. Its keys are text, or
integers for a table made `by integer` (below); its values all have one
type, given when it is made.

```prom
set prices to table of number          # a new, empty table
set prices["apple"] to 30000           # adds the key, or replaces its value
set prices["pear"] to 12000
if prices has "apple":                 # whether the key is there
    set p to prices["apple"]           # number, optional
    if p is not missing:
        set total to total + p
for each name in keys of prices:       # "apple", "pear": always sorted
    ...
remove "pear" from prices              # no error if the key is not there
set n to count of prices               # how many keys
```

- **Type.** `table of X` is a type like `list of X`, wherever a type is
  written: a field of a record, an input of a flow, `gives`, `list of table
  of text`, `table of list of order`. `X` can be any type, records, lists and
  tables included.
- **Making one.** `table of X` written as a value makes an empty table. There
  is no other way to write a table in a flow; keys are added one by one.
- **Reading.** `t["k"]` is the value of key `"k"`, or `missing` when there
  is no such key, so its type is `X`, optional: check it with
  `is not missing` before using it (W0280, E0250), like any optional value.
  The key is text (E0250). On a list, `x[i]` is still item number `i`;
  which one is meant follows from the type of `x`.
- **Changing.** `set t["k"] to v` adds the key `"k"`, or replaces its value.
  `v` must have the table's type, and cannot be `missing`: to take a key
  out, write `remove "k" from t`, which does nothing when the key is not
  there. Both lines work only on a table made in this flow with `set`, like
  `add` on a list (E0243: copy an input first, `set mine to given`). On
  anything that is not a table they are an error (E0256): an item of a
  list is changed with `set item i of xs to x` (§5.2).
- **Questions.** `t has k` is a yes/no condition: whether `t` has the key
  `k`. It is a comparison like `is`: `if t has "a" and not (t has "b"):`.
  `has` needs a table (E0256); to look for a value in a list, use
  `is one of` (§5.3).
- **Order.** `keys of t` gives the keys as a list of text, sorted by Unicode
  code point (so `"B"` before `"a"`, and `"Ä"` after `"z"`). Going through
  a table is written `for each k in keys of t:`, and the order is the same on
  every run. `for each` on the table itself is an error (E0254).
  `count of t` is the number of keys.
- **Values do not change behind your back.** Like lists, tables are values:
  after `set b to a`, `set b["x"] to 1` changes `b` only, and a flow given a
  table cannot change the caller's. Copies are made only when needed, so
  passing a large table around costs nothing.
- **JSON.** A table is a JSON object, its keys in the order above. A flow's
  input of type `table of X`, given with `--input`, takes a JSON object
  whose values all have type `X`; any other value stops the run. In a test,
  and in `run ... with`, a record written out stands for a table where the
  input is a table: `prices: { apple: 2, pear: 3 }`, or the block form, whose
  keys are names.
- **Keyed by integers.** `table of X by integer` is a table whose keys are
  integers: the line a name was declared on, the number of a type, an id.
  It is written wherever a type or a new table is, and works as above with
  integers where the keys were text:

  ```prom
  set names to table of text by integer
  set names[42] to "answer"
  set names[-1] to "none"
  if names has 42:                       # yes
      set name to names[42] otherwise ""
  for each id in keys of names:          # -1, 42: a list of integer, rising
      ...
  remove 42 from names
  ```

  A key of the other kind is an error (E0250: `names["42"]`). Looking an
  integer up builds no text, so such a table is the fast way to number
  things. `by integer` belongs to the nearest `table of` before it:
  `list of table of text by integer` is a list of tables keyed by integers,
  `table of table of text by integer` a table keyed by text of such tables.
  Anything else after `by` is an error (E0100). The two kinds of table are
  different types: one is never given where the other is expected (E0250).
  In JSON the keys are the integers' decimal text (`{"-1": "none", "42":
  "answer"}`), and an input takes only keys written that way (`"042"` and
  `"4.0"` stop the run). A record written out in a test cannot stand for
  such a table, as its keys are names.
- **Not an answer.** An `ask` cannot have a table as its answer, nor a list
  or record that holds one (E0257). The AI's answers are checked with
  structured outputs (§6.1), which need every key of an object written out in
  the schema (`additionalProperties: false`); the keys of a table are not
  known in advance. Ask for a list of records instead, and fill the table
  from it:

  ```prom
  price has:
      name: text
      amount: number

  ask found about message, answer is list of price:
      List every product and price in the message.
  set prices to table of number
  for each item in found:
      set prices[name of item] to amount of item
  ```

### 5.13. Choices with fields (advanced)

An option of a named choice (§4.2) can carry values of its own. Write
`has:` after the option and its fields below it, as for a record type
(§4.1):

```prom
step is one of:
    question "Ask the person something" has:
        name: text
        prompt: text, optional
    result has:
        value: text
    done                      # an option without fields, as usual
```

A value of `step` is one of the three options, with the fields of that
option and no others: a **variant record**. Use them for data whose shape
depends on what it is, like the nodes of a tree or the steps of a plan.

- **Making one.** Write the choice, a dot, the option, and its fields in
  braces, or as a block like any record (§4.5):

  ```prom
  set s to step.question { name: "kind", prompt: "What kind?" }
  set r to step.result:
      value: "ok"
  add step.done to steps
  ```

  An option without fields, or whose fields are all optional, is written
  without braces: `step.done`. The fields are checked as for a record:
  each one the option has, none it does not (E0252). A bare answer
  (`done`) is only for comparing (below): a value of a choice with fields
  is written with its type (E0250). `{ kind: question, name: "kind" }`
  also works where the type is clear from context, as in JSON.
- **Reading the fields.** A value of `step` may be any of its options, so
  its fields are read where the option is known: inside
  `when s is question:`, or after `if s is question` (also in the rest of
  an `and`), or after `if s is not question:` with a branch that ends the
  flow (§5.3). There, `name of s` is text and `size of s` is an error (E0251).
  Anywhere else, reading a field is an error (E0259), except a field that
  every option has with the same type, which can be read whatever the
  option is (`line of s`, when every option has a `line`).

  ```prom
  flow describe s as step, gives text:
      when s is question:
          finish with "ask: " + name of s
      when s is result:
          finish with "result: " + value of s
      when s is done:
          finish with "done"
  ```

  Only an arm with a single option makes the option known; in
  `when s is result or done:` it is not. `set s to ...` inside the branch
  forgets it, and so does a loop whose body sets `s`.
- **Comparing.** `s is done`, `s is not question`, `s is one of result,
  done`, and `when` compare the option, as for any choice. `when` must
  cover every option or have `otherwise` (E0260).
- **JSON.** A value is an object with a `kind`, the option, and the
  fields of that option: `{"kind": "question", "name": "kind",
  "prompt": null}`. So an option cannot have a field called `kind`
  (E0214). A flow's input given as JSON takes this form; the bare answer
  of an option whose fields may all be missing (`"done"`) works too.
- **As an answer.** A choice with fields can be the answer of an `ask`.
  The AI is held to it with structured outputs: the JSON Schema is an
  `anyOf` of closed objects, one per option, each with the `const` of its
  `kind`, which structured outputs accept. As for records, not when an
  option holds a table (E0257) or the choice itself (E0258). A reply whose
  `kind` is not an option goes to `otherwise` like an answer outside the
  list (§5.4).
- Options with fields may hold lists, tables, records and choices with
  fields, the choice itself included (`expr` with `left: expr`).

### 5.14. Copying a record: `with` (advanced)

`w with ends: yes, depth: depth of w + 1` is a copy of the record `w` with
those fields replaced; `w` itself does not change. Only fields of `w`'s
type can be given (E0247). On a choice with fields, it works where the
option is known (§5.13).

```prom
set w to w with depth: depth of w + 1
finish with w with ends: yes
```

The values after `with` run to the end of the line, like the values after
`run ... with` (§5.6), so a copy stands on its own only as a whole value:
of `set ... to`, `finish with`, `add ... to`, `stop with`, or a line of its
own. Anywhere else, inside a larger value, put it in parentheses: `[(w with
depth: 1)]`, `run walk with w: (w with depth: 1)`. Without them it is an
error (E0118). The same goes for the other `with`s: `ask ..., with docs`
is part of the `ask` line, and `run f with a: x` gives the values of a
flow's inputs; a copy inside those values needs parentheses.

### 5.15. More built-ins (advanced)

| Written | Gives | Meaning |
|---|---|---|
| `x otherwise d` | the type of `x`, not optional | `x` when it is not `missing`, otherwise `d`. `d` must have the type of `x` (E0250), and is only worked out when `x` is missing: `prices["apple"] otherwise 0` |
| `list sorted` | a list | a list of text, numbers or integers in ascending order: text by Unicode code point (as `keys`, §5.12: `"B"` before `"a"`), numbers by value |
| `list sorted by field` | a list | a list of records, ordered by a field of text, a number or an integer: `orders sorted by total` |
| `a div b` | integer | `a` divided by `b`, rounded down: `7 div 2` is 3, `-7 div 2` is -4 |
| `a mod b` | integer | what is left: `a - a div b * b`, with the sign of `b`: `7 mod 2` is 1, `-7 mod 2` is 1 |

- `sorted` keeps items that are equal in the order they had (it is stable),
  so sorting by one field and then by another orders by the second, then
  the first. The list itself does not change.
- `div` and `mod` take integers (E0250). Dividing by zero stops the run
  with an error.

**The integers as bits.** An `integer` is 64 bits, and `+`, `-` and `*`
stop the run past its range. Hashes, checksums and file formats need the
other arithmetic, on the 64 bits themselves, wrapping around (spec/system.md
§4):

| Written | Gives | Meaning |
|---|---|---|
| `a bit and b`, `a bit or b`, `a bit xor b` | integer | the bits set in both, in either, in one only: `12 bit and 10` is 8, `12 bit or 10` is 14, `12 bit xor 10` is 6 |
| `bit not a` | integer | every bit flipped: `bit not 12` is -13 (it sits with `-a`) |
| `a shifted left by n`, `a shifted right by n` | integer | the bits moved by `n` places, zeros brought in: `1 shifted left by 4` is 16, `-1 shifted right by 60` is 15. `n` must be 0 to 63, else the run stops with an error. A shift right that keeps the sign is `a div 2^n` (rounded down): write it with `div` |
| `a rotated left by n`, `a rotated right by n` | integer | the bits moved round, those that leave one end coming back at the other: `3 rotated right by 1` has the highest bit and the lowest set. `n` must be 0 to 63, as for shifts |
| `a wrapping plus b`, `a wrapping minus b`, `a wrapping times b` | integer | the result modulo 2^64, as a signed integer: `9223372036854775807 wrapping plus 1` is -9223372036854775808, where `+` stops the run |
| `a as unsigned text` | text | the 64 bits read as a number from 0 to 18446744073709551615, in decimal: `-1 as unsigned text` is `"18446744073709551615"` |
| `a as hex` | text | the 64 bits in 16 lowercase hex digits: `255 as hex` is `"00000000000000ff"`, `-1 as hex` is `"ffffffffffffffff"` |

```prom
# FNV-1a 64 over the characters of an ASCII text.
flow fnv t as text, gives text:
    set h to -3750763034362895579          # 0xcbf29ce484222325
    for each c in character codes of t:
        set h to h bit xor c
        set h to h wrapping times 1099511628211
    finish with h as hex
```

- They take integers (E0250) and sit with `div` and `mod` (§5.8): tighter
  than `+`, looser than `-a`, read from the left.
- prom has no hex literals: a constant is written in decimal, with a
  comment that says what it is.

### 5.16. Bytes (advanced)

`bytes` is a built-in type, like `text`: a sequence of whole numbers from 0
to 255, any length. It is what files and protocols carry; `text` is bytes
known to be UTF-8 and counted in characters (spec/system.md §5). Bytes are
counted from 1, like characters and items.

| Written | Gives | Meaning |
|---|---|---|
| `empty bytes` | bytes | no bytes: the start of a buffer |
| `t as bytes` | bytes | the UTF-8 of the text `t`: `"hé" as bytes` is the 3 bytes 104, 195, 169. It shares the text's memory |
| `l as bytes` | bytes | a list of integers, each 0 to 255; any other stops the run |
| `b as text` | text, optional | the bytes read as UTF-8, or `missing` when they are not UTF-8: check it with `is not missing`, as `t as number` |
| `b as hex` | text | two lowercase hex digits per byte: `[1, 171] as bytes as hex` is `"01ab"` |
| `digest of b` | bytes | the BLAKE3 hash of `b`, 32 bytes |
| `count of b` | integer | how many bytes: `count of (t as bytes)` is the size of `t` in UTF-8 |
| `byte i of b` | integer | byte number `i`, 0 to 255; a number outside stops the run, as `item i of l` does |
| `bytes a to b of data` | bytes | bytes `a` to `b`, both included, clamped as `characters a to b of t`; shares memory |
| `for each n in b:` | | each byte, as an integer |
| `a + b` | bytes | the two joined |
| `b starts with p`, `b ends with p`, `b contains p` | yes/no | as on text, `p` bytes too |
| `position of p in b`, `position of p in b from i` | integer, optional | where `p` first starts, counted in bytes |
| `a is b` | yes/no | the same bytes |

A variable made with `set` grows with `add`, as a list does (§5.2), and is
changed in place when nothing else holds it, so building bytes one piece
at a time costs no copies:

| Written | Meaning |
|---|---|
| `add b to buf` | appends the bytes `b` |
| `add byte n to buf` | appends one byte; `n` must be 0 to 255, else the run stops |
| `add <kind> n to buf` | appends `n` as an integer of fixed width (below); a value that does not fit stops the run |
| `<kind> at i of b` | the integer (a number for `float`) kept in the bytes that start at byte `i`; bytes past the end stop the run |
| `set <kind> at i of buf to n` | writes `n` over the bytes that start at byte `i`, which must be there |

**Integers of fixed width.** Files and protocols keep numbers in a fixed
number of bytes, in an order. The kind says the width and, past one byte,
the order, which a program must always write (E0404): a file written on
another machine says which order it uses.

```
<kind> ::= (signed | unsigned) (8 | 16 | 32 | 64) bit [little endian | big endian]
         | float (32 | 64) bit [little endian | big endian]
```

`unsigned 32 bit little endian` holds 0 to 4294967295 in 4 bytes, the
lowest first; `signed 16 bit big endian` holds -32768 to 32767 in 2 bytes,
the highest first; `unsigned 8 bit` and `signed 8 bit` are one byte.
`unsigned 64 bit` holds 0 to 9223372036854775807, the largest integer:
reading a larger value stops the run (read it as `signed 64 bit` to keep
its bits). `float 32 bit` and `float 64 bit` are IEEE 754 numbers; reading
one that is infinite or not a number stops the run.

```prom
# A header: a magic word, a version, the size of what follows.
flow header size as integer, gives bytes:
    set h to "PROM" as bytes
    add unsigned 16 bit little endian 3 to h
    add unsigned 32 bit big endian size to h
    finish with h

flow size_of h as bytes, gives integer, optional:
    if count of h is less than 10 or not (bytes 1 to 4 of h is "PROM" as bytes):
        finish
    finish with unsigned 32 bit big endian at 7 of h
```

- `byte i of`, `bytes a to b of` and `<kind> at i of` take an integer and
  bytes (E0250), and read as `item i of l`; `as bytes` takes text or a
  list of integers.
- A value of type `bytes` shows as a list of its numbers in JSON and in
  traces (`[104, 105] as bytes`). Tests cannot write bytes directly: give
  a flow text or a list of integers and turn it into bytes there.
- A project may still declare a type named `bytes`; it then means that
  type in that project.

### 5.17. Failure as a value: `outcome`, `try`, permissions (advanced)

Some operations can fail for reasons outside the program: a file is not
there, or the program may not read it. Written plainly, such a failure
stops the run with an error, as `read file` always did. Written after
`try`, the operation gives an **outcome** instead, a value the flow looks
into and decides on (spec/system.md §6).

| Written | Gives | Meaning |
|---|---|---|
| `read text of file p` | text | the content of the file `p`, which must be UTF-8 text |
| `read bytes of file p` | bytes | the content of the file `p`, any bytes (§5.16) |
| `file p exists` | yes/no | whether `p` is a file. A file that is not there is `no`; a path the project may not read stops the run |
| `try <operation>` | outcome of X | the operation's value, or what went wrong, as a value: `try read text of file p` is an `outcome of text` |
| `x or stop` | X | the value of the outcome `x`, or the run stops with its problem's message: `"data/a.txt": no such file in the project` |
| `x otherwise d` | X | the value of the outcome `x`, or `d` when it failed (§5.15) |

`p` starts at the project root, as `read file` does; a path outside the
project (a `..`, an absolute path, `~` for the home folder) is read only
where `prom.toml` grants it (below). `try` goes before `read file p` too.

An outcome is a built-in choice with fields (§5.13):

```
outcome of X is one of:
    done has:
        value: X
    failed has:
        problem: system problem

system problem has:
    kind: problem kind
    message: text                 "what the system said, in English"
    path: text, optional          "the file involved"
    code: integer, optional       "the system's own error number"

problem kind is one of:
    "not found", "not allowed", "already exists", "not a folder",
    "is a folder", "not empty", "not valid", "timed out", "closed",
    "interrupted", "no room", "too large", refused, "not available", other
```

`refused` is prom's own refusal: the path is outside the project and what
it is granted. `"not allowed"` is the system's. In S4 a file not there is
`"not found"`, text that is not UTF-8 is `"not valid"`, and an empty path
is `"not valid"` too.

```prom
flow config_of folder as text, gives outcome of text:
    set r to try read text of file folder + "/settings.txt"
    if r is failed and kind of problem of r is "not found":
        set r to try read text of file folder + "/defaults.txt"
    finish with r

flow config, gives text:
    set r to run config_of with folder: "config"
    when r is done:
        finish with value of r
    when r is failed:
        finish with "no config: " + message of problem of r
```

- Everything that works on a choice with fields works on an outcome:
  `when r is done:` / `when r is failed:`, `if r is failed`, and its fields
  read where the option is known. After `if r is failed:` with a branch
  that ends the flow, `value of r` is known; so is `problem of r` in the
  `otherwise:` of a `when` that handled `done`. This holds for every
  choice with fields of two options, and in `otherwise:` for the one
  option left.
- `finish with r` hands an outcome on as it is. To hand on the failure of
  an outcome of another type, make a new one: `finish with outcome.failed
  { problem: problem of r }`, and `outcome.done { value: n }` for a value;
  the type comes from where it goes.
- `x or stop` stops the run as `stop with` does, so a test expects it with
  `expect stop: "..."` (§8). Without `try`, a failure is the run's error:
  `` `read text of file "a.txt"`: no such file in the project ``.
- `try` goes only before an operation that can fail for reasons outside
  the program (E0401): not before a computation, a `run` or a `stop`. A
  line that starts with `try` and keeps nothing is an error (E0403): keep
  the outcome and look at it, or write `otherwise`. `or stop` needs an
  outcome (E0250).
- `try` is special only right before such an operation, and `outcome`,
  `problem` and `kind` are names everywhere else. A project that declares
  a type named `outcome` keeps it, and then writes the built-in options as
  `outcome of X` types only.

**Permissions.** A program may read the files of its own project, and
nothing else, unless its `prom.toml` grants more:

```toml
[permissions]
read = ["../shared", "~/.config/invoices", "/srv/data"]
```

- `read` lists folders the program may also read: relative ones start at
  the project root, `~` is the home folder, `"*"` is every folder. Paths
  are compared after links are followed, so a link out of a granted folder
  is refused.
- The checker finds which flows read files, as it finds which flows ask
  the AI: a path written out that leads outside the project and every
  granted folder is an error at its line (E0420), with the line to add.
  A path worked out while running is checked then: outside the grants, the
  operation fails with kind `refused`, or stops the run without `try`.
- `write` lists the folders the program may write, make, move, delete
  and lock files in (§5.18), relative ones from the project root as for
  `read`. Nothing is written without it, not even in the project: with no
  `write` grant, every operation that writes is an error (E0420). A folder
  granted to write may also be read.
- `[permissions]` also takes `environment`, `run`, `network`, `tasks` and
  `unsafe` (spec/system.md §7.2), for operations that come in later
  versions: they are checked now (E0209 for anything else) and grant
  nothing yet.
- A single file without `prom.toml` is granted more for one run with
  `prom run <file> --allow read=../shared` (several kinds: `--allow
  read=a,read=b`); the trace of the run names it. `--allow` is refused in
  a project with `prom.toml` (exit code 2): grant it there. No permission
  ever comes from an environment variable.
- `prom check` shows a flow that reads files, or runs one that does, as
  `system reads files` (`ai reads files` when it also asks the AI), as it
  shows `ai` for a flow that asks the AI (§6.3); likewise `writes files`,
  `uses the clock` and `uses random bytes` (§5.18).
- An executable made by `prom build` carries its project's `prom.toml` and
  works on the disk from the folder it is started in, as if the project
  were there: relative paths and the grants start there. `read file` still
  reads its own copies of the project's `.md` and `.txt` files.
- The playground reads only the project's own files, which it holds in
  memory, from `/`: it writes nothing, holds no lock and opens no file
  (E0421, §5.18).

### 5.18. Files and folders (advanced)

A program with a `write` grant (§5.17) writes files, makes folders, moves,
copies and deletes them, opens files to read or write them piece by piece,
and holds locks between processes (spec/system.md §8). Each operation that
can fail goes after `try` too (§5.17).

A path is text, written with `/` on every system. A relative path starts
at the project root, as for `read file`; `project folder` and `current
folder` give the folders as absolute paths.

| Written | Gives | Meaning |
|---|---|---|
| `write v to file p` | | `v` (text or bytes) becomes the whole content of `p`, created if needed. It replaces the file at once: written to a file of its own next to it, then renamed over it, so a reader sees the old content or the new one. Line endings are written as they are |
| `write v to file p, private` | | the same, readable and writable by its owner only |
| `append v to file p` | | adds `v` at the end of `p`, made if needed |
| `make folder p` | | makes `p` and the folders above it that are missing; nothing if it is there. `, private` as above |
| `move file a to b`, `move folder a to b` | | renames `a` to `b`; a file `b` is replaced |
| `copy file a to b` | | copies the content, replacing `b` at once as `write` does |
| `delete file p`, `delete folder p` | | removes a file, or an empty folder |
| `delete all of folder p` | | removes the folder and everything in it, links not followed |
| `touch file p` | | sets the time `p` was changed to now; `p` must be there |
| `folder p exists` | yes/no | whether `p` is a folder |
| `entries of folder p` | list of folder entry | what `p` holds, sorted by name |
| `details of file p` | file details | what `p` is, its size, when it changed, whether it is private |
| `folder part of p`, `name part of p` | text | `"a/b"` and `"c.md"` of `"a/b/c.md"`; the folder part of `"c.md"` is `"."` |
| `path parts of p` | list of text | the parts between `/`, empty parts and `.` left out |
| `p is an absolute path` | yes/no | whether `p` starts at the top of the disk (`/a`, and `C:/a` on Windows) |
| `p resolved` | text | the absolute path of `p`, links followed and `.` and `..` gone; it must be there |
| `project folder`, `current folder` | text | the project root, and the folder the run was started in |
| `temporary folder`, `user cache folder` | text | the system's folders for temporary files and for caches |
| `time now` | integer | milliseconds since 1970-01-01 UTC |
| `clock now` | integer | nanoseconds on a clock that only goes forward, for measuring |
| `n random bytes` | bytes | `n` bytes from the system's secure source |

```
folder entry has:
    name: text
    kind: entry kind              # file, folder, link or other; a link is not followed
    size: integer                 "bytes; 0 for a folder"
    modified: integer             "milliseconds since 1970-01-01 UTC"

file details has:
    kind: entry kind
    size: integer
    modified: integer
    private: yes/no               "only its owner may read and write it"
```

```prom
flow save_note folder as text and name as text and note as text:
    make folder folder
    write note to file folder + "/" + name

flow notes folder as text, gives list of text:
    set found to an empty list
    for each e in entries of folder folder:
        if kind of e is file and name of e ends with ".md":
            add name of e to found
    finish with found
```

A failure of one of them stops the run, naming the operation and the path
as written; after `try` it is an outcome (§5.17): `try write r to file p`
is an `outcome` (an `outcome of nothing`: `done` has no field). The kinds
of problem are those of §5.17, with the same message on every system: a
file not there is `"not found"`, a folder where a file should be `"is a
folder"`, a folder not empty `"not empty"`.

**Open files.** A file read or written piece by piece is opened as a
**stream**:

| Written | Gives | Meaning |
|---|---|---|
| `open file p for reading` | stream | the file `p`, to read from its start |
| `open file p for writing` | stream | the file `p`, emptied, or made |
| `open file p for appending` | stream | the file `p`, to write at its end, made if needed |
| `read line from s` | text, optional | the next line, without its line ending (`\n` or `\r\n`); `missing` at the end |
| `read up to n bytes from s` | bytes | the next `n` bytes, fewer at the end, none after it |
| `read all of s` | bytes | the rest of the file |
| `write v to s` | | writes `v` (text or bytes) |
| `flush s` | | makes sure what was written is in the file |
| `close s` | | flushes and closes it |

```prom
flow count_lines path as text, gives integer:
    set s to open file path for reading
    set n to 0
    set line to read line from s
    repeat while line is not missing:
        set n to n + 1
        set line to read line from s
    close s
    finish with n
```

A stream is one open file: it has one owner at a time, and is never
copied (spec/system.md §11). The checker holds a flow to that:

- `set b to s`, putting `s` in a list or a record, `add s to l` and `close
  s` give it away: using `s` after is an error (E0410), on any path that
  gets there. `set s to ...` makes `s` a new one.
- Reading from it and writing to it only lend it. Giving it to a flow with
  `run` lends it too, unless that flow gives it away (keeps it in a name
  or a list, closes it): such a flow *takes* it, and `s` is gone after the
  `run` (E0410 when used).
- A record or list that holds a stream is held to the same rules (§5.20).
- A stream is not compared (E0411).
- A stream made before a loop is not given away inside it (E0412).

A stream not closed is closed when the run ends with it.

**Locks.** Two processes that share a folder take turns with a lock:

```prom
flow sweep_once store as text:
    hold lock on file store + "/.sweep", if free:
        run sweep with store: store
```

- `hold lock on file p:` waits until no other process holds the lock on
  `p` (made if needed), runs its block, and lets the lock go when the block
  ends, however it ends: `finish`, `stop`, a failure.
- With `, if free`, it does not wait: when another process holds the lock,
  the block is skipped.
- A lock on another file may be taken inside the block; the same file
  again is an error (E0414), and at run time, worked out while running,
  a failure of kind `"not valid"`.

`prom check` shows what a flow does outside: `system writes files`, `uses
the clock`, `uses random bytes`. The playground has no disk: writing,
locks and open files are errors there (E0421); `time now`, `clock now` and
random bytes come from the browser, and `project folder` and `current
folder` are `/`.

### 5.19. Programs: arguments, environment and standard streams (advanced)

A prom program can be a command, run from a terminal with arguments
(spec/system.md §9). Its **entry flow** takes no inputs and gives an
integer, the exit code (0 to 255), and is named in `prom.toml`:

```toml
[program]
main = "/cli/main.main"   # the module, then `.` and the flow
```

```prom
flow main, gives integer:
    set args to program arguments
    if count of args is 0:
        write "usage: greet <name>\n" to standard error
        finish with 2
    write "hello " + item 1 of args + "\n" to standard output
    finish with 0
```

`prom run cli/main.prom --program -- Ada` runs it with the arguments after
`--` (a file without `[program]`: its flow `main`), prints nothing else,
saves no trace, and exits with the code it gives. A `stop` in it, or in a
flow it runs, prints the message on standard error and exits with 1. `prom
build` of a project with `[program]` makes an executable that runs the
entry flow with its own arguments (`--flow` still builds one flow).

| Written | Gives | Meaning |
|---|---|---|
| `program arguments` | list of text | the arguments after the program's name (none outside `--program` and a program's executable) |
| `program path` | text | the path of the running executable |
| `environment variable n` | text, optional | the variable named `n`, or `missing` when it is not set |
| `environment variables` | table of text | every variable the project may read, by name |
| `standard input`, `standard output`, `standard error` | stream | the process's standard streams |
| `s is a terminal` | yes/no | whether the standard stream `s` is a terminal (for colors) |
| `exit with code n` | | ends the program at once with code `n`, standard output flushed |

- **Environment variables need a grant**: `environment = ["HOME",
  "INVOICE_*"]` under `[permissions]` (`*` only at the end), or `prom run
  --allow environment=HOME` for a single file. Without one, both are an
  error (E0420); a name written out as text that no grant covers is too.
  A name worked out while running is checked then: outside the grants,
  `environment variable n` fails with kind `refused` (after `try`, an
  outcome), and `environment variables` leaves it out. A program cannot
  change its environment.
- **The standard streams** are streams (§5.18): `read line from standard
  input`, `read all of standard input`, `write v to standard output`,
  `flush standard error`. Standard input is read, the other two written.
  Standard output is buffered by lines and flushed when the program ends
  and at `exit`; standard error is not buffered. `close` on one flushes it
  and leaves it open. Held in a name, a standard stream follows the rules
  of streams (E0410 to E0412).
- **`exit with code n`** works in `prom run` and an executable; in a test,
  `prom serve` or the playground it stops the run with an error instead
  of ending the process.
- `prom check` shows `reads its arguments`, `reads the environment` and
  `uses standard streams` after `system`, as it shows `reads files`.
- **The playground** has no arguments, shows standard output and error in
  its output panel, and has no environment variables, standard input,
  program file or early exit (E0421). It uses standard output and error
  only written out as such (`write v to standard output`), not held in a
  name.

### 5.20. Running other programs (advanced)

A program can run other programs (spec/system.md §10): a compiler, `git`,
a converter. No shell is used: the program and its arguments are given
apart, so nothing in them is read as shell syntax.

```prom
flow version, gives text:
    set r to run command:
        program: "git"
        arguments: ["--version"]
    if exit_code of r is not 0:
        stop with "git failed: " + (errors of r as text otherwise "")
    finish with output of r as text otherwise ""
```

`command` and `finished command` are built-in records:

| Field | Type | Meaning |
|---|---|---|
| `program` | text | a name found on `PATH`, or a path from the project root |
| `arguments` | list of text, optional | its arguments |
| `folder` | text, optional | the folder it runs in, from the project root (the project root by default) |
| `environment` | table of text, optional | variables added to prom's own, which it inherits |
| `input` | bytes, optional | written to its standard input, which is then closed |
| `output_to`, `errors_to` | `"piped"`, `"inherited"`, `"discarded"`, optional | where its standard output and error go (`"piped"`: read into the result) |
| `exit_code` | integer, optional | of a `finished command`; missing when a signal ended it |
| `output`, `errors` | bytes | of a `finished command`: what it wrote, when piped |

| Written | Gives | Meaning |
|---|---|---|
| `run command c` | finished command | runs `c` to its end |
| `run command c, waiting at most 500` | finished command | the same, ending it after 500 ms (kind `"timed out"`) |
| `run command c with input: data` | finished command | runs a copy of `c` with those fields |
| `start command c` | process | starts it and goes on |
| `input of p`, `output of p`, `errors of p` | stream | its standard streams, to write to and read from (§5.18) |
| `wait for p` (`, waiting at most n`) | finished command | waits for it to end; what is left in its pipes is in `output` and `errors` |
| `end process p` | | ends it now |

`run command` and `start command` take a command, or its fields on the
next lines (`run command:`), like `finish with reply:`. A program that
runs and exits with 1 did not fail: read `exit_code`. `try` before them
gives an outcome that fails with kind `"not found"` (no such program, or
no such folder), `"not allowed"`, `refused` (not granted) or `"timed
out"`.

```prom
flow numbered lines as text, gives text:
    set p to start command { program: "cat", arguments: ["-n"] }
    write lines to input of p
    close input of p
    set ended to wait for p
    finish with output of ended as text otherwise ""
```

- **A program needs a grant**: `run = ["git", "tools/build.sh"]` under
  `[permissions]` (a name, a path from the project root, or `"*"` for
  any), or `prom run --allow run=git` for a single file. Without any, every
  `run command` and `start command` is an error (E0420), and so is a name
  written out that no grant has. A path, or a name worked out while
  running, is checked when it runs: not granted, it fails with kind
  `refused`.
- **A process is a handle**, like a stream: one owner at a time (E0410 to
  E0412). So is a record or list that holds a stream or a process: `set
  b to job` gives the whole record away, and so does taking a stream out
  of it (`set o to output of p`); reading through it (`read all of output
  of p`) only lends it. A process whose last owner lets go of it without
  `wait for` is ended and waited for.
- `prom check` shows `runs programs` after `system`. The playground runs
  no program (E0421).

### 5.21. Tasks, channels and shared cells (advanced)

A program can do several things at once (spec/system.md §12): a **task**
runs a flow beside the one that started it, a **channel** carries values
from one task to another, and a **shared cell** holds one value that
tasks change one at a time.

```prom
flow squares numbers as list of integer, gives integer:
    set jobs to channel of integer
    set results to channel of integer
    for each w from 1 to 4:
        start run square_all with jobs: jobs, results: results
    for each n in numbers:
        send n to jobs
    close jobs
    set total to 0
    for each n in numbers:
        set total to total + (receive from results otherwise 0)
    finish with total

flow square_all jobs as channel of integer and results as channel of integer:
    for each n in jobs:
        send n * n to results
```

| Written | Gives | Meaning |
|---|---|---|
| `start run f with ...` | task of X | runs `f` as a task, and goes on; `X` is what `f` gives |
| `wait for t` | X | waits for the task to end, and gives what it gave (it stops if the task stopped) |
| `channel of X` | channel of X | a channel with no limit |
| `channel of X, holding n` | channel of X | one that holds at most `n` values: `send` waits for room |
| `send v to c` | | puts `v` in the channel |
| `receive from c` | X, optional | the next value; `missing` once the channel is closed and empty |
| `receive from c, waiting at most n` | X, optional | the same, waiting at most `n` ms |
| `for each v in c:` | | each value, until the channel is closed and empty |
| `close c` | | no more values; `send` after it fails with kind `"closed"` |
| `shared v` | shared cell of X | a cell holding `v` |
| `change c as x:` | | one task at a time: `x` holds the value, and the cell holds what `x` holds at the end |
| `snapshot of c` | X | the value it holds now |

- **A task on a line of its own** (`start run f with ...`) belongs to the
  flow that started it, which waits for all of them as it finishes; if one
  stopped, the flow stops with its message. A task kept in a name is a
  handle (E0410): `wait for` it, or the program waits for it where it is
  let go.
- **`try`** goes before `send`, `wait for t` and `receive from c, waiting
  at most n`; they fail with kind `"closed"`, `"timed out"` or the task's
  own problem.
- **Nothing in a `change` block may wait** (E0415): no `send`, `receive`,
  `wait for`, other `change`, `start run`, files, programs or `ask`, in it
  or in the flows it runs. So cells never deadlock.
- **A deadlock is an error**: when every task waits on a channel or on
  another task, the run stops and names each wait (`every task is
  waiting, and none can go on: ...`).
- **Tasks need a grant**: `tasks = true` under `[permissions]`, or `prom
  run --allow tasks` for a single file (E0420 without). `prom check` shows
  `runs tasks` after `system`. The playground runs no task (E0421).

### 5.22. Sockets (advanced)

A program can talk to another over TCP (spec/system.md §13): it
**listens** on an address and accepts connections, or **connects** to
one. A connection is a stream (§5.19): it is read and written as a file
is, and closed when its owner is done with it. A server answers each
connection in a task of its own (§5.21).

```prom
flow serve, gives integer:
    set l to listen on "127.0.0.1:8080"
    write "listening on " + local address of l + "\n" to standard output
    for each conn in l:
        start run answer with conn: conn
    finish with 0

flow answer conn as stream:
    set line to read line from conn, waiting at most 5000
    write (line otherwise "") uppercased + "\n" to conn
    close conn
```

| Written | Gives | Meaning |
|---|---|---|
| `listen on a` | listener | listens on the address `a` (`"127.0.0.1:8080"`; port `0` for any free one) |
| `local address of l` | text | where it listens, with the port the system chose |
| `accept from l` | stream | the next connection, waiting for one |
| `for each c in l:` | | each connection, until the listener is closed |
| `connect to a` | stream | a connection to `"host:port"` |
| `close writing of c` | | no more writes; the other side reads to the end, and reads go on |
| `close l` | | no more connections: every task waiting to accept gives up |
| `..., waiting at most n` | | after `accept from`, `connect to`, `read line from`, `read all of`, `read up to n bytes from` and `write v to` a connection: fails with kind `"timed out"` when one wait takes more than `n` ms |

- **`try`** goes before each of them but `local address of`. They fail
  with kind `"timed out"`, `"refused"`, `"closed"`, `"already exists"`
  (the address is in use), `"not valid"`, `"not found"` or `"other"`.
- **A listener is shared**: several tasks may accept from the same one, as
  a pool of workers does. A connection is owned (E0410).
- **The network needs a grant**: `network = ["listen 127.0.0.1",
  "connect api.example.com:443"]` under `[permissions]` (a host, and a
  port if only that one; `*` for any host), or `prom run --allow
  "network=listen 127.0.0.1"` for a single file (E0420 without). `prom
  check` shows `uses the network` after `system`. The playground has no
  network (E0421).

### 5.23. `unsafe`: raw memory and calls to C (advanced)

The runtime of prom is written in prom too, and it needs what no other
program does: memory by address, and the functions of C (spec/system.md
§14). A project may hold such code only in the modules its `prom.toml`
lists under `[permissions] unsafe`, and only inside an `unsafe:` block;
the flows of such a module offer it to the others with ordinary types.

```prom
# kernel.prom, listed: `unsafe = ["/kernel"]`
foreign flow c_strlen s as address, gives unsigned 64 bit, named "strlen"

flow length_in_c t as text, gives integer:
    set n to 0
    unsafe:
        set z to (t as bytes) + ([0] as bytes)
        set n to run c_strlen with s: address of z
    finish with n

flow sum_of_bytes b as bytes, gives integer:
    set total to 0
    unsafe:
        set at to address of b
        for each i from 0 to count of b - 1:
            set total to total + unsigned 8 bit at address at + i
    finish with total
```

| Written | Gives | Meaning |
|---|---|---|
| `signed 8 bit` ... `signed 64 bit`, `unsigned 8 bit` ... `unsigned 64 bit`, `float 32 bit`, `float 64 bit`, `address` | | machine types: held as `integer` (`number` for a float), stored or passed to C at their width |
| `head has, in memory:` | | a memory record: its fields machine types, laid out as C lays out a struct |
| `allocate n bytes aligned to a`, `free a` | address | memory, zeroed, given back with `free` |
| `<kind> at address a`, `set <kind> at address a to n` | | a value read or stored at an address; a record too (`head at address a`) |
| `copy n bytes from address a to address b`, `bytes at address a, n of them` | | bytes moved, or copied into a new `bytes` |
| `address of v` | address | where the bytes of a text or bytes start; `v` is kept until the block ends |
| `atomically add n to <kind> at address a`, `atomically swap n into ...`, `atomically exchange ... from x to y`, `fence` | | atomics, for memory several threads share; `, relaxed`, `, acquire`, `, release` or `, acquire and release` after one says its order |
| `memory size of head` | integer | the size of a memory record in bytes |
| `foreign flow f ..., named "c_name"` (`, from "library"`) | | a C function, run with `run` |
| `flow f ..., exported as "name":` | | a flow C calls by name, with machine types only |

- Nothing checks the memory these read and write: their author answers
  for it, as in Rust. What prom checks of any value it still checks: a
  value that does not fit the kind it is stored as fails, as with `bytes`.
- Raw memory outside an `unsafe:` block is E0431; `unsafe:`, `foreign`
  and `exported` outside the listed modules are E0430; machine types
  there are E0432; an unsafe module has no `ask` and no `pretend` (E0433).
  The playground refuses all of it (E0421).

## 6. Execution semantics

This part is unchanged from M0, only the names are different.

### 6.1. Running an `ask`
1. Take the values listed in `about`.
2. Build the context (§7).
3. Send it to the model, asking for JSON that matches the `answer is` type.
4. Check the answer. If the type is wrong, ask again with the reason, up to 2 times. If it is still wrong, `stop` with an `AnswerError`.
5. Record it in the trace: what the AI saw, its answer, tokens and time. `prom run` saves the trace of each run to a file ([trace.md](trace.md)).

### 6.2. Reproducibility guarantee

> A **path** is the sequence of `ask` questions that ran, in order.
> Given the same inputs and the same answers to earlier questions, the next question is always the same.

Prom guarantees the path, not the exact words the AI returns. Answers are only guaranteed to have **the right type**.

So a run is reproduced exactly by giving it the same inputs and the same answers. `prom replay` does this from a saved trace, without calling the AI, and reports the first question where a changed program asks something else ([trace.md](trace.md)).

### 6.3. AI flows and deterministic flows
A flow that has `ask`, or calls a flow that has `ask`, is an AI flow. Every other flow is deterministic: the same inputs give the same result. A flow that reads files (`read file`, `read text of file`, ... §5.17), or calls one that does, also depends on the files it reads: the same inputs and the same files give the same result. `prom check` tells you which kind each flow is: `ai`, `fixed`, or `system` followed by what it does outside (`system reads files`).

---

## 7. Context of a question

The context sent to the AI contains **only** the following, in order:

1. The runtime's fixed instructions (answer with JSON of the right type).
2. The question's own prompt.
3. Definitions of the related types, with their description strings.
4. Documents listed in `with`.
5. The values listed in `about`.

The context does **not** contain other questions' prompts, earlier answers (unless passed in `about`), the content of other files, or documents not listed in `with`. Parts 1–4 are fixed, so the runtime can use the provider's prompt caching.

`run` of another flow does not grow the context of the current question. The called flow runs with its own questions and only returns one typed value.

---

## 8. Tests

Tests are written at the top level of a file, usually at the end.

```prom
test "large refunds always go to a person":
    ticket:
        subject: "Hoàn tiền"
        body: "Tôi bị trừ 2 lần cho đơn #1234"
    pretend topic is billing
    pretend billing.assess is assessment:
        eligible: yes
        reason: "Trừ tiền 2 lần"
        amount: 8_000_000
    expect steps: topic, billing.assess

test "an invoice whose lines do not add up is rejected":
    ...
    expect stop: "Tổng các dòng không khớp với cộng tiền hàng"

test "spam gets no reply" for reply:
    message: "You won a prize, click here"
    pretend kind is spam
    expect result: missing
```

- `test "<name>" [for <flow>]:`. Leave out `for` when the file has only one flow.
- Lines of the form `<input name>: <value>` give the input data. Records are written as blocks.
- `pretend <question> is <answer>` fixes an answer without calling the AI. A question in another flow is written `module.question`, or `module.flow.question` if needed to tell them apart. A question inside a loop takes several answers joined with `then`: `pretend account is office then software`.
- `expect steps: a, b, c` is the expected path. `expect result: <value>` is the expected result of the flow: a value written out (`"Dạ còn ạ"`, `12`, `yes`, an answer such as `spam` or `"needs reply"`), a list, a record (`{ total: 62 }`, or a block of fields under `expect result:`), or `missing` for a flow that ended without a result. `expect stop: "..."` is the expected error.
- A test has `expect steps`, `expect result`, or both; or `expect stop` alone. `expect stop` with `expect result` is an error (E0297): a flow that stops has no result. The result is compared as prom compares values (`is`): an answer equals text with the same spelling, numbers compare by value (`62` and `62.0` are equal), records field by field, a field left out being `missing`. On a failure, `prom test` shows the expected and the actual result.
- A test where every question on the path is covered by `pretend` is an **offline test**: it runs without a network, costs nothing, and always gives the same result.
- `prom check` counts offline tests without running them. For `expect steps`, every listed question needs a `pretend`. For `expect result` alone, every question the flow may ask does. For `expect stop`, only the questions on a path to that stop do: a `when` on a question with one pretended answer follows the branch it picks, while `if`, loops and flows called with `run` count every question they may ask.

---

## 9. Keywords

Keywords, which cannot be used as names:

```
use flow ask set add if else when otherwise for finish stop test
pretend expect knowledge and or not is yes no true false missing
together repeat
```

Words reserved for future use. They have no meaning yet and cannot be used anywhere, as names or otherwise (E0102), so that a later version can give them one without breaking programs. Why these words were chosen is in [stability.md](stability.md) §4.3.

```
break ensure wait
```

Contextual keywords, which are special only in their own position and can still be used as names elsewhere:

```
as gives has one of list optional about answer using with to
each in run hand over then steps from while table remove
```

`table` is special before `of` (`table of number`), `remove` at the start of
a line when a name or a text follows it, and `has` also between two values
(`prices has "apple"`, §5.12).

The built-in type names `text`, `number` and `integer` are not keywords, but they cannot be redeclared. The words of built-in phrases (`count`, `split`, `sorted`, `otherwise` after a value, ...) are not keywords either: they are special only where the rest of the phrase follows (§5.8), and are names everywhere else. So are the old names of built-ins (`count`, `read_file`, ...), special only when called with `(...)`, and the words of fields, items, comparisons and lists (`item`, `of`, `more`, `less`, `than`, `at`, `least`, `most`, `an`, `empty`): `item` is special only before a position and `of`, the comparison words only after `is` and in pairs, and `an empty list` only as the three words together.

---

## 10. Command line

| Command | What it does |
|---|---|
| `prom check` | Checks the whole project: syntax, names, types, `when` branch coverage, every path ends, tests are valid. `--json` prints the problems and the summary as one JSON document ([diagnostics.md](diagnostics.md)) |
| `prom check --selfhost` | The same check: `--selfhost` named the front end written in prom (`selfhost/`, built into `prom`) before it was the default, and is still taken and changes nothing. That front end is the only one: `prom check` and every command below that reads a program read and check it with the lexer, parser and checker written in prom ([typed.md](typed.md) §6.55). The Rust ones were removed after prom 0.16 (§6.62): `--rust-frontend` and `--selfhost=compare` are refused (exit code 2), and `PROM_FRONTEND` changes nothing. Only loading the project (finding its files, reading `prom.toml`) is in Rust. The front end written in prom runs on its machine code linked into `prom` whatever engine runs the program (`PROM_ENGINE` chooses the program's engine); in a build of `prom` without that code (no `native` feature), on the typed virtual machine |
| `prom run`, `prom test`, `prom replay`, `prom serve`, `prom build` | Read and check the program with the lexer, parser and checker written in prom, as `prom check` does, and use the trees of the parser written in prom: each module's declarations are read from its tree ([ast.md](ast.md) §7), its flows are lowered by `lower.prom`, and the runtime runs them (or `prom build` compiles them). The declarations are kept in the project's cache (`prom-decls`). With `--estimate`, the flows each flow runs or hands over to are those the checker written in prom finds. When the checker finds errors, they are shown as `prom check` shows them and nothing runs. An executable made by `prom build` carries its project lowered ([tir-codec.md](tir-codec.md): each module's declarations and the typed IR of its flows) and the flows each flow runs, so it reads, checks and lowers nothing when it starts |
| `prom run <file.prom> [text]`, `--input <json>`, `--flow <name>` | Runs a flow and saves its trace in `.prom-traces/` (`--no-trace` to skip) |
| `prom run <file.prom> --program [-- args]` | Runs the program's entry flow (`[program] main` in `prom.toml`, else the flow `main` of the file) with the arguments after `--`, and exits with the code it gives (§5.19). No trace is saved |
| `prom run ... --estimate` | Calls no AI and runs nothing: prints each question the run could ask, its estimated input and output tokens, and a price range per model (see below) |
| `prom run ... --reuse-answers` | For development: a question whose request is exactly the same as one answered before is answered from `.prom-cache/answers/` (see below). `--answers-older-than <age>` (`30m`, `12h`, `7d`) ignores older answers |
| `prom test [--offline]` | Runs tests. `--offline` runs only tests that need no AI. `--estimate` and `--reuse-answers` work as for `prom run`; `--estimate` counts only the tests that reach a question without `pretend` |
| `prom cache size [folder]` | Shows what the project's `.prom-cache/` holds (the saved answers, and the folders of the layout before the store, until a command retires them), the total, and in one line how much the store holds |
| `prom cache size --store [--json]` | Shows the store, shared by every project (below): this build's entries by kind (`selfhost`, `selfhost-typed`, `selfhost-project`, `prom-decls`, `typed`, `native`), each build of prom's folder with its size, the total and the size limit; `--json` gives the same as one JSON object (`folder`, `build`, `kinds`, `builds`, `files`, `bytes`, `limit`) |
| `prom cache clear [folder]` | Deletes the project's `.prom-cache/` except the saved answers; `--all` (or `--answers`) deletes those too. The project's entries in the store are not deleted: unused, they age out |
| `prom cache clear --store` | Deletes the store. Always safe: the next command makes again what it needs |
| `prom cache clear-answers [folder]` | Deletes the saved answers of the project (`.prom-cache/answers/`) |
| `prom fmt [file-or-folder] [--check]` | Rewrites the forms this release retires into the ones that replace them: calls of built-ins become phrases (`count(x)` becomes `count of x`, §5.8), and a `run` inside a larger value moves to a `set` line of its own before it (§5.6), named after what the flow gives (`set total to run total_of`); a `run` on the right of `and` in an `if` with no `else` moves into an `if` of its own, inside the first. It also writes the symbols in words (§5.8): `a.b` becomes `b of a`, `l[i]` becomes `item i of l`, `[]` becomes `an empty list`, `[a, b]` as the whole value of a line becomes `a, b`, and `>`, `<`, `>=`, `<=`, `==`, `!=` become `is more than`, `is less than`, `is at least`, `is at most`, `is`, `is not`. It keeps the symbol where the words would read differently: a field named like a phrase word (`invoice.lines`), a module path (`billing.handle`), a table's key (`t["k"]`), and fields and items inside a test, where `a.b` can name a question in another module. It changes nothing else: comments, spacing and line breaks stay. What it cannot rewrite safely it leaves as it is and says why, with the line (a `run` in an `else if` condition, a call with the wrong number of values, a file with syntax errors). `--check` changes no file: it lists those it would rewrite and exits with 1 if there are any. `prom fmt -` reads a program on stdin and writes it on stdout |
| `prom tokens <file.prom>` | Prints the tokens of one file as JSON Lines ([tokens.md](tokens.md)) |
| `prom ast <file.prom>` | Prints the parse tree of one file as JSON ([ast.md](ast.md)) |
| `prom lsp` | Starts a language server (Language Server Protocol, over stdin and stdout) for editors: the same diagnostics as `prom check` while you type, go to definition, hover, document symbols and completion. See [editors/README.md](../editors/README.md) |
| `prom lsp` (reading) | Diagnostics come from the checker written in prom, and the trees behind go to definition, hover, symbols and completion from the parser written in prom; what it publishes and answers is what the Rust front end did until prom 0.16. The client's `initializationOptions` `{"selfhost": ...}`, which chose a front end, is ignored, and `--selfhost` is still taken. After a keystroke only the edited file is read again, and the whole project is checked: about 6 ms per keystroke on a lone file of 2,000 lines and 36 ms on a file of 3,000 lines in a project of 8 files (release build, [typed.md](typed.md) §6.55) |
| `prom trace <trace.json>` | Shows a saved trace: the path, what each question saw, its answer and cost ([trace.md](trace.md)) |
| `prom replay <trace.json>` | Runs again with the answers in the trace, without calling the AI, and compares the path and the outcome. `--to-test` prints a `test` that pins those answers. |
| `prom serve <file-or-folder>` | Serves the flows over HTTP as a JSON API: `GET /` lists them, `POST /flows/<flow>` runs one, each run traced ([serve.md](serve.md)) |
| `prom build <file-or-folder> [-o out] [--flow name]` | Experimental. Makes a standalone executable that runs one flow the way `prom run` does (see below), or, for a project with `[program]` and no `--flow`, the program: its entry flow with the executable's own arguments, exiting with the code it gives (§5.19) |

**The engine.** `prom run`, `prom test`, `prom replay` and `prom serve` run flows, and `prom check` runs the checker written in prom, on the **typed engines** ([typed.md](typed.md) §6): each flow is lowered to a typed IR, whose values have fixed layouts known from the checker's types, and compiled to machine code with Cranelift (`native`, the default where it is built in), or run on the typed virtual machine (`vm`, the default in builds without the `native` feature, and in the browser playground; the release binaries have the native engine). Compiling runs on a thread of its own: a run starts on the typed virtual machine and moves to the machine code of each flow once it is ready. Every engine gives the same results, errors and traces (this is tested on every example, fixture and checker input). A flow the native engine does not compile (one with `together`) runs on the typed virtual machine, and a flow the typed engines do not run typed (one where the checker warned W0280, a value that may be missing used without a check, or one that runs such a flow) runs on them with every value `dyn`, each value checked where it is used, as before. The environment variable `PROM_ENGINE` picks another engine: `vm`, or `native` (as `--native` does). `tree`, the older tree interpreter, and `vm-dyn` and `native-dyn`, the dynamic virtual machine and native engine (the default before the typed engines), were removed after prom 0.17: `PROM_ENGINE=tree`, `vm-dyn` or `native-dyn` is refused, with exit code 2 and a line naming the engines there are. See [typed.md](typed.md) §6.9, §6.72 and §6.74.

The native engine keeps the machine code of each flow it compiles in the store (below), so the next run loads it instead of compiling the flow again. An entry is found by a fingerprint of the flow's IR and is used only by the same build of prom, for the same target, that wrote it; a corrupt entry is ignored and written again. `--no-cache` neither reads nor writes it. The code of the front end written in prom, when it is not linked into `prom` ([typed.md](typed.md) §6.50), is the same for every project, and is kept in the store with or without `--no-cache` ([typed.md](typed.md) §6.7).

**Building an executable (experimental).** `prom build <file-or-folder> [-o out] [--flow name]` checks the project, compiles all its flows to machine code ahead of time, and links them, with the project's files (its modules, `prom.toml` and documents) and the prom runtime, into one executable (named after the file unless `-o` says otherwise). `--flow` picks the flow when there are several; with a folder, it may be the flow of any module, as long as only one module has a flow of that name. The executable runs that flow the way `prom run <file> --flow <name>` does: it takes the same arguments (a text, or `--input <json>`, and `--no-trace`, `--estimate`, `--reuse-answers`), prints the same output with the same exit codes, asks the AI through the same providers ([providers.md](providers.md)), found the same way (`PROM_PROVIDERS`, next to the executable, then `PATH`), and saves the same trace. It does not need prom or the project's files to run. Differences:

- the project is the copy taken when it was built: documents and `read file` read the copies of the project's `.md` and `.txt` files, and `.prom-traces/` and `.prom-cache/answers/` are in the current folder;
- its flows run on the machine code compiled for them from their typed IR; a flow the native engine does not compile (one with `together`) runs on the typed virtual machine, which the executable carries. `PROM_ENGINE=vm` runs every flow on the typed virtual machine. `PROM_BUILD_DYN=1`, which compiled the dynamic IR instead until prom 0.17, is refused, with exit code 2.

It needs a build of prom with the native engine (the default features), the runtime library `libprom_rt.a` of the same build next to the `prom` executable (`cargo build -p prom-rt`, or `PROM_RT_LIB` naming it; the release archives do not hold it, so this means prom built from source), and a C compiler on `PATH` to link with (`cc`, `musl-gcc` for a prom built for musl, or the one `CC` names). An executable is about 5 MB (Apple silicon, release build), most of it the runtime. It runs on the same kind of system and processor as the one that built it. Not on Windows yet. See [ir.md](ir.md) §9.

**The parse cache and the store.** `prom check`, `prom run` and `prom test` keep what the parser and checker written in prom give for each file, so a file that has not changed is not read again: a second check of an unchanged project is several times faster. `prom run` and `prom test` also keep the declarations of all of a project's files, read from those trees, in one entry (`prom-decls`), and the typed program (`typed`). An entry is found by what it was made from (the file's content, and the version and build of prom, and of the selfhost programs, that made it); anything else, a corrupt or unreadable entry included, is ignored and written again. The cache never changes a result. `--no-cache` neither reads nor writes it.

These entries are kept in one **store** per user, shared by every project, checkout and worktree: `store/` in the user's cache (`~/Library/Caches/prom` on macOS, `%LOCALAPPDATA%\prom` on Windows, `$XDG_CACHE_HOME/prom` or `~/.cache/prom` elsewhere, or `PROM_CACHE_DIR`; set it empty to keep none). Two copies of a project (two worktrees of a repository) share their entries: the second one's first check reads the first one's. The store is written by `selfhost/store.prom`, a program written in prom ([system.md](system.md) §15, [typed.md](typed.md) §6.86). It cleans itself and stays small:

- Each build of prom keeps its entries in a folder of its own, `store/v<version>-<hash>/`, with a folder for each kind of entry under it, and each entry in a file named by the BLAKE3 digest of its kind, key and text (`<kind>/<2 hex digits>/<62 hex digits>`). An entry is written at the end of the command that made it, to a file of its own and then renamed into place, so another `prom` working at the same time (a language server and a test run, or two projects) sees a whole entry or none. Each entry holds its key and text in full and a checksum of its payload, all checked when it is read.
- An entry's time of last use is its file's modification time: writing it sets it, and reading it sets it again when it is more than 10 minutes old. A run that only reads the store does nothing else.
- After a command that wrote to the store, prom **sweeps** it when the last sweep was more than an hour ago, or when it is over the **size limit**; one `prom` sweeps at a time, and one that finds another sweeping does not wait. A sweep removes the folder of every other build of prom none of whose entries was used for 7 days (two builds used side by side, an installed prom and one being developed, keep theirs), files left half written by a process that stopped (more than an hour old), and, over the limit, the entries used least recently, until the store is at most four fifths of the limit. Removing an entry while another `prom` reads it is safe: that read is a miss.
- The size limit is 1 GB by default. The environment variable `PROM_STORE_LIMIT` sets another: a number of bytes, or a number with `KB`, `MB` or `GB` (powers of 1024: `500MB`, `2GB`), or `none` for no limit. A value that cannot be read is the default (`prom cache size --store` says so). With a limit smaller than what one run needs, every run is a cold run; results do not change.
- A project's `.prom-cache/` holds only `.prom-cache/answers/` (below), which belongs to you: it is not in the store, sweeps never touch it, and only `--answers-older-than`, `prom cache clear-answers` and `prom cache clear --all` deal with it. The folders of the layout before the store (`.prom-cache/v<version>-<hash>/`, and `.prom-cache/ast/` and the others directly under `.prom-cache/`) are removed by the first command that writes to the store for the project. `PROM_CACHE_LIMIT`, the limit of a project's `.prom-cache/` before the store, is no longer read.
- `prom cache size` and `prom cache size --store` show what the project and the store hold, and `prom cache clear` and `prom cache clear --store` delete them (see the commands above). The store is always safe to delete.

*One cache for every project*, considered and not done before, is now the store: [system.md](system.md) §15.3 says how it answers the reasons it was not done then. `prom lsp` keeps the same trees in memory instead: after an edit, only the edited file is read again, and the whole project is checked. With the front end written in prom (the default) it keeps in memory what that parser gives for each file, the same way.

**Reusing answers during development.** Asking the AI the same question while you work on the rest of a program costs time and money. `prom run --reuse-answers` and `prom test --reuse-answers` keep every answer a provider gives in `.prom-cache/answers/` in the project root, and answer a later question from there when its request is **exactly the same**:

- The key is a hash of the request as the trace records it ([trace.md](trace.md)): the provider, the model, the `system` parts (instructions, prompt, documents), the `input` (the values), the `schema` of the answer, and, for a later attempt, its `retry`. Changing any of them (a word of a prompt, a document, a value, the model, a field of the answer's type) asks the AI again. The entry holds the whole request and is used only when it matches in full; the hash only finds it.
- Each attempt is kept on its own, and only answers are kept, never errors. A reused answer is still checked against its type. In the trace, a reused answer has `"from": "cache"` and no `usage`; `prom run` prints `from the answer cache` and how many answers were reused.
- It is never on by default. Nothing is stale without you knowing: `--answers-older-than <age>` ignores answers saved longer ago, and `prom cache clear-answers` (or deleting `.prom-cache/answers/`) removes them all. Without the flag, the folder is neither read nor written.
- `prom serve` never uses it, unless started with `--unsafe-reuse-answers`, which is for trying a service locally: every caller who sends the same request gets the answer saved for it, so never use it in production.
- **Privacy.** The folder holds the AI's answers and the requests that produced them, which include the inputs of your runs (customer messages, for example) and your documents. prom makes it readable by its owner only where the system allows it (mode `0700` on Unix, `0600` for each file). Keep it out of version control, like `.prom-traces/`.
- It is off in the browser playground, which has no disk.

**Replay or the answer cache?** `prom replay <trace.json>` repeats **one recorded run**: the same questions in the same order, matched by name, even when a prompt has changed, and it tells you when the program now asks something else. Use it to reproduce a run, to check that a change kept the same path, and to turn a run into a test. The answer cache works on **any run**: it reuses an answer only for a byte-for-byte identical request and asks the AI for everything else. Use it while you edit the parts of a program that do not change the questions (fixed rules, later steps, tests), so the unchanged questions cost nothing.

**Estimating a run.** `prom run <file> --estimate` (with the same inputs as a real run) and `prom test --estimate` print, without calling any AI:

- each question that can be reached from the flow: every `ask` of the flow in every branch, and those of the flows it runs or hands over to. A run takes one branch of each `when`, so it may ask fewer; a question inside a loop is asked once per round, and is marked so;
- its estimated input tokens: the `system` parts, the schema of the answer, and the values known before running (the inputs given, and values passed on by name to the flows it runs). Values worked out while running, such as earlier answers, are not counted and are named;
- the output tokens, from the smallest answer of the right shape to the provider's limit per answer;
- per model, the tokens in all and a price range, from the price table of the model's provider.

Tokens are not counted with a tokenizer: they are estimated as characters ÷ 4, rounded up, and the output says so. Every figure is an estimate; a wrong-shaped answer is asked again (up to 3 times), which it does not include. Prices are not part of prom: each provider gives its own table (`prom-provider-<name> prices`, [providers.md](providers.md)), and a model without a price is shown without one. `prom test --estimate` first runs the tests with a stand-in that never answers, and counts only the tests that reach a question without `pretend`.

---

## 11. Open questions

1. **`ensure`**: conditions that must always hold, written in natural language. Who checks them?
2. **Questions translated once into deterministic logic** and then cached (`rule`).
3. **Letting the AI call other flows** from inside a question (tools).
4. **Large documents**: load only the relevant parts.
5. **Catching errors** after `stop`.
