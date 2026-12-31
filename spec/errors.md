# `prom check` error codes

`E` is an error: `prom check` exits with code 1. `W` is a warning: the program is still valid, but something is worth a second look.
Messages are printed in English so they are easy to search for. Each message comes with a suggested fix.

## Text (E00xx)

| Code | Meaning |
|---|---|
| E0001 | Character not allowed in the structure (for example a lone `!`; use `not` or `is not`) |
| E0003 | Tab used for indentation; use spaces only |
| E0004 | Indentation does not match any enclosing block |
| E0005 | Number too large: an integer literal past 9223372036854775807; a literal has no sign, so `-9223372036854775808` is one too (write `-9223372036854775807 - 1`) |
| E0006 | String missing its closing double quote |
| E0007 | Invalid escape after `\` in a string (only `\" \\ \n \t \r` and `\u{X}` with 1 to 6 hex digits naming a Unicode character) |

## Syntax (E01xx)

| Code | Meaning |
|---|---|
| E0100 | Something unexpected at this position |
| E0102 | Keyword used as a name, for example `ask stop`; or a word reserved for future use (`break`, `ensure`, `wait`) used anywhere |
| E0103 | Indentation at the top level of the file |
| E0104 | Module path in `use` does not start with `/` |
| E0107 | `test`, `pretend`, `expect` or `flow` placed inside a flow |
| E0108 | `ask` written right after `:` on the same line |
| E0109 | `ask` with no prompt below it |
| E0110 | A test has more than one `expect steps` or `expect stop` line, or more than one `expect result` line |
| E0112 | Chained comparison such as `a < b < c` |
| E0113 | `otherwise` or `else` not following `when` or `if` |
| E0114 | `ask`, `set`, `when`... placed outside a flow |
| E0115 | `one of` used somewhere other than `answer is` |
| E0116 | `when` does not test a name |
| E0117 | `run` inside a larger value, in parentheses or not: `run` is only ever a whole value (core.md §5.6). Give its result a name first: `set size to run size with line: x`, then `if size <= level:`. `prom fmt` does this for you |
| E0118 | `... with field: value` (a copy of a record) inside a larger value without parentheses: write `[(w with depth: 1)]`, `run f with w: (w with depth: 1)` |

## Project and declarations (E02xx)

| Code | Meaning |
|---|---|
| E0200 | File cannot be read |
| E0201 | `use` points to a module that is not in the project |
| E0204 | Two `use` lines set the same name |
| E0205 | File or folder name is not lowercase ASCII (a-z, 0-9, `_`, `-`) |
| E0206 | Name exists in several files, or several modules have the same short name; state which one (with `use ... as` for a module) |
| E0207 | Two names become identical once diacritics are removed (`chủ_đề` and `chu_de`) |
| E0209 | `prom.toml` is malformed, including a `[run] max_repeat` that is not a whole number above 0, and a `[permissions]` with a kind it does not take or a value of the wrong shape (`read = "data"` for `read = ["data"]`, `tasks = "yes"`; core.md §5.17), and a `[program]` that is not `main = "/module.flow"` (core.md §5.19) |
| E0210 | Duplicate declaration name in one file (the first declaration is the one used), or same name as a built-in type |
| E0211 | Type does not exist, or a flow input has no type |
| E0212 | Duplicate field name or duplicate choice |
| E0213 | Empty set of choices |
| E0214 | An option of a choice has a field called `kind`, which names the option in JSON (`{"kind": "ask", ...}`) |
| E0224 | Model in `using` is not in `prom.toml` or the built-in list |
| E0231 | File for `knowledge` not found |
| E0232 | `with` refers to a document that does not exist |

## Names, types and flow (E024x–E027x)

| Code | Meaning |
|---|---|
| E0240 | Name does not exist, including a name made in some branches of an `if` or `when` but not in every branch that goes on after it |
| E0241 | Name already used in the flow (an `ask` or `set` in a branch that never runs with the one that made it is not a second use: core.md §5.2) |
| E0242 | Two `ask` with the same name in one flow, unless they are in branches that never both run (core.md §5.2) |
| E0243 | Changing the value of an input, an `ask` answer, or a loop variable; or `add` to a list, `set t[k] to` or `remove ... from` a table, that has not been created |
| E0244 | `about` given something that is not a name or a field (`ticket`, `items of order`), or two values with the same name |
| E0246 | Two `ask` or `set` lines in branches that never both run make the same name with different types; the message names both |
| E0247 | `with` gives a field the record's type does not have, or is used on something that is not a record |
| E0250 | Wrong type, including a value of the wrong type given to a built-in, text joined with a number by `+` (use `n as text`), a `for each ... from ... to` with values that are not integers, or a bare answer (`done`) where a value of a choice with fields is made: write `step.done`. A phrase word given a record that has a field of that name (`lines of invoice`, where `invoice` has `lines`) gets a note: the phrase is always the built-in, and the field is read with a dot, `invoice.lines`. Also a field of a memory record, or an input or the result of a `foreign` or `exported` flow, that is not a machine type; `<record> at address` of a record that is not a memory record; `address of` a value that is not a name of a text or bytes (spec/system.md §14.3) |
| E0251 | Field does not exist, including a field the option of a choice with fields known here does not have |
| E0252 | Record is missing a required field, has an extra field, or sets a field twice; also a value of an option of a choice with fields (`step.question { ... }`) |
| E0253 | Call to a flow or function that does not exist, missing input, or a built-in given the wrong number of values |
| E0254 | `for each` over something that is not a list |
| E0255 | Condition is not yes/no |
| E0256 | `has`, `set t[k] to` or `remove ... from` used on something that is not a table; an item of a list is changed with `set item i of xs to x` |
| E0257 | An `ask` whose answer is a table, or a list or record holding one: structured outputs cannot describe an object whose keys are not known in advance; ask for a list of records and fill the table from it |
| E0258 | An `ask` whose answer holds a record type that holds itself (`stmt has:` with `body: list of stmt`), or a choice with fields that holds itself, directly or inside a list or another record: structured outputs do not take a recursive schema; give the answer a fixed depth |
| E0259 | A field of a value of a choice with fields read (or set with `with`) where its option is not known: read it inside `when x is <option>:`, or after `if x is <option>`. A field every option has, with the same type, can be read anywhere |
| E0260 | `when` misses an answer and has no `otherwise` |
| E0261 | Value in `when` or `is one of` is not a possible answer (quoted text that is not spelled like an answer included, also wherever a value of the choice is wanted (core.md §4.2), and a name made in the flow, which is its value there, not an answer), or `step.x` where `x` is not an option of `step` |
| E0263 | `when` on text or a number has no `otherwise:` (text and numbers have no closed list of values) |
| E0264 | `when` on text or a number compares with a name or an expression; write the values out, or use `if` |
| E0270 | A path in the flow does not end with `finish`, `stop` or `hand over to` |
| E0271 | `finish` has no value when the flow has `gives` (and it is not `gives ..., optional`), or has a value when the flow has no `gives` |

## `together` (E030x)

| Code | Meaning |
|---|---|
| E0300 | A line inside `together` that is not an `ask` or a `set` |
| E0301 | A branch of `together` reads a value made by another branch |
| E0302 | Two branches of `together` make the same name |

## Tests (E029x)

| Code | Meaning |
|---|---|
| E0290 | Test is missing an input, or has an input the flow does not take |
| E0291 | `pretend` on a question that does not exist |
| E0292 | `expect steps` lists a question that does not exist |
| E0293 | Test has no `expect` line |
| E0294 | Question is asked only once but `pretend` gives several answers |
| E0295 | `expect stop` is not a string |
| E0296 | Cannot tell which flow the test is for |
| E0297 | A test has both `expect stop` and `expect result`: a flow that stops has no result |

## System (E04xx)

| Code | Meaning |
|---|---|
| E0401 | `try` before something that is not an operation that can fail for reasons outside the program: a computation, a `run`, a `stop` (core.md §5.17, spec/system.md §6.4) |
| E0403 | A line that starts with `try` and keeps nothing, so a failure would go unseen: keep the outcome (`set r to try ...`) and look at it, or write `otherwise` |
| E0404 | An integer of fixed width above 8 bits without its order: write `unsigned 32 bit little endian` or `unsigned 32 bit big endian` (spec/system.md §5.4) |
| E0410 | A handle (a stream, a process, a task, or a record, list or table that holds one) used after it was given away: given to another name (`set b to s`), put in a list or a record, added to a list, closed, taken out of a field of the record that holds it (`set o to output of p`), or given to a flow that takes it (core.md §5.18, §5.20, spec/system.md §11.2) |
| E0411 | A handle compared with `is` or `is not`: it is one open thing, not a value |
| E0412 | A handle made before a loop given away inside it, which would give it away once for each round |
| E0414 | `hold lock on file p:` inside a block that already holds the lock on `p`, written out the same way (core.md §5.18, spec/system.md §8.4) |
| E0415 | Inside a `change` block, or in a flow it runs at any depth, something that can wait: `send`, `receive` (and `for each` over a channel), `wait for` a task, another `change`, `start run`, `hold lock`, reading or writing files, running programs, the standard streams, or `ask` (spec/system.md §12.5). Reported at `change`, naming the flow that waits |
| E0420 | A path written out that leads outside the project and every folder `[permissions]` grants to read, or that is written in no folder it grants to write; an operation that writes when the project grants no folder to write; `environment variable n` or `environment variables` when the project grants no variable to read, or a name written out that no grant of `environment` covers; running a program when the project grants none to run, or a program's name written out that no grant of `run` has; `start run`, `channel of` or `shared` when the project does not grant `tasks`; `listen on` or `connect to` when the project grants no `network` line of that kind, or an address written out that none grants (core.md §5.17, §5.18, §5.19, §5.20, §5.22, spec/system.md §7.2). The note gives the line to add to `prom.toml`, or for a single file the `prom run --allow` that grants it |
| E0421 | An operation the browser playground cannot do: writing files, making folders, moving, copying, deleting, locks, open files, `temporary folder` and `user cache folder`; environment variables, standard input, `program path`, `exit with code`, a stream operation on anything but standard output or error written out as such; running, starting, waiting for and ending programs; tasks, channels and shared cells, and `wait for` and `close` on them; listening, accepting, connecting, `close writing of` and a time limit on a read or a write; everything of `unsafe`: `unsafe:` blocks, foreign and exported flows, machine types and memory records (spec/system.md §14, §16.3) |
| E0430 | `unsafe:`, a `foreign` flow or an `exported` flow in a module the root project's `[permissions] unsafe` does not list (spec/system.md §14.2). The note gives the line to add |
| E0431 | A raw-memory operation (`allocate`, `free`, `<kind> at address`, `set ... at address`, `copy ... bytes`, `bytes at address`, the atomics, `fence`, `memory size of`, `address of`) or the run of a foreign flow outside an `unsafe:` block (spec/system.md §14.2, §14.3) |
| E0432 | A machine type (`signed 32 bit`, `address`, ...) or a memory record written in a module the `unsafe` list does not list, or the run of a flow whose inputs or result have one from such a module (spec/system.md §14.2) |
| E0433 | `ask`, or a test with `pretend`, in a module the `unsafe` list lists: it is runtime code (spec/system.md §14.2) |

`or stop` on a value that is not an outcome is E0250, as any value of the
wrong type.

## Warnings

| Code | Meaning |
|---|---|
| W0120 | A built-in written the old way, as a call: `count(x)`, `value_or(x, d)`. The message names its phrase (`count of x`, `x otherwise d`, core.md §5.8). Old calls stop working in a later release; `prom fmt` rewrites them |
| W0245 | A question, input or variable is named `answer`, which reads like `answer is ...`; pick a name that says what it holds |
| W0262 | An answer is handled twice in `when` |
| W0271 | Line after `finish` or `stop` that can never be reached |
| W0272 | Line that does nothing |
| W0280 | Value that may be empty is used without first checking `is not missing` |

## When a run stops

Some problems can only be seen while a flow runs: a number that is 0, a list that is empty, a file that is not there. The run then stops with a message, and has no code. `prom run` prints it and exits with code 1; in a test it is the reason the test fails. Every engine (`vm`, `native`, the browser playground) gives the same text, word for word: they all take it from one place, `src/runtime/says.rs`. A built-in is named by its phrase, the way the program writes it (`a mod b`, `sorted`, `as text`), even where the program uses the old call (`rem(a, b)`, W0120). The wording is not stable (stability.md §2.3).

| What happened | Message |
|---|---|
| `a div b` or `a mod b` with `b` 0 | `` `a mod b`: can't divide by zero (the number after `mod` is 0) `` |
| `a / b` with `b` 0 | `` `a / b`: can't divide by zero (the number after `/` is 0) `` |
| Whole-number arithmetic past the largest or smallest whole number (also `-` of the smallest, and the smallest `div -1`) | `the number is too large: whole numbers go from -9223372036854775808 to 9223372036854775807` |
| `first of l` or `last of l` on an empty list | `` `first of`: the list is empty, so it has no first item `` |
| `item i of l` (or `l[i]`) with no item `i` | `there is no item 4: the list has 3 items, numbered from 1 to 3` (or `the list has 1 item`, `the list is empty`) |
| `t split by ""` | `` `split by`: the separator is empty text (""); to cut text into single characters, use `characters of t` `` |
| `character of n` where `n` is no character's number | `` `character of`: 1114112 is not the number of any Unicode character `` |
| `character code of c` where `c` is not one character | `` `character code of` needs one character, but the text has 2 `` (or `` ... but the text is empty ``) |
| `a shifted left by n`, `shifted right`, `rotated left`, `rotated right` with `n` outside 0 to 63 | `` `a shifted left by n`: can't move the bits by 64 (the number after `by` must be 0 to 63) `` |
| `byte i of b` with no byte `i` | `there is no byte 4: there are 3 bytes, numbered from 1 to 3` (or `there is 1 byte`, `the bytes are empty`) |
| `<kind> at i of b` or `set <kind> at i of b to n` past the end | `` `unsigned 16 bit big endian at`: there are no bytes 4 to 5: there are 4 bytes, numbered from 1 to 4 `` |
| A value that does not fit its kind (`add byte n`, `add <kind> n`, `set <kind> at`) | `` 256 does not fit in `unsigned 8 bit`, which holds 0 to 255 `` |
| `l as bytes` with an item that is not 0 to 255 | `` `as bytes`: item 2 of the list is 256, not a byte (0 to 255) `` |
| `unsigned 64 bit ... at` on a value above the largest integer | `` `unsigned 64 bit little endian at`: the value is above the largest whole number (9223372036854775807); read it as `signed 64 bit little endian` to keep its bits `` |
| `float ... at` on bytes that are infinite or not a number | `` `float 32 bit little endian at`: the bytes are not a number prom can hold (infinite, or not a number) `` |
| `read file p` refused or failed | `` `read file "notes.txt"`: no such file in the project ``, also `the path is empty`, `the path must be relative to the project root, not absolute`, ``the path must stay inside the project (no `..`)``, `the path leads outside the project`, `the file is not text in UTF-8`, `can't read it: ...` |
| `read text of file p`, `read bytes of file p` or `file p exists` refused or failed, without `try` (core.md §5.17) | `` `read text of file "notes.txt"`: no such file in the project ``, the same reasons as `read file`, and where the project grants folders outside it `the path is outside the project and the folders granted to read`, `the path leads outside the project and the folders granted to read`, `no such file` (outside the project). With `try` the same message is the `message` of the outcome's problem |
| An operation on files, folders or streams (core.md §5.18) refused or failed, without `try` | `` `write to file "out/a.txt"`: the project grants no folder to write (`write` under `[permissions]`) ``, also `the path is outside the folders granted to write`, `the path leads outside the folders granted to write`, `the path is empty`, and what the system said, in the same words on every system: `no such file or folder`, `the system does not allow it`, `something is already there`, `a part of the path is not a folder`, `it is a folder`, `the folder is not empty`, `the path is not valid here`, `there is no room left`; a stream: `the stream is closed`, `the stream was opened for writing, not reading` (or the other way). The built-in is named by its words, `v` and `p` left out (`write to file`, `delete all of folder`). With `try` the same message is the `message` of the outcome's problem |
| `hold lock on file p:` when the run already holds the lock on `p` | `` `hold lock on file "out/a.lock"`: this run already holds the lock on this file `` |
| `n random bytes` with `n` below 0 | `` `random bytes` needs 0 or more, not -1 `` |
| `x or stop` on an outcome that failed | `` "data/a.txt": no such file in the project ``: the problem's path in quotes, then its message. It is a stop, as `stop with` is: a test expects it with `expect stop` |
| A field of a value that is missing | `` can't read the field `total`: the value is missing; check it with `is not missing` first `` |
| A field of an option of a choice with fields, on a value of another option | `` can't read the field `name`: the value is not `question` `` |
| `set t[k] to x` with `x` missing | ``can't keep `missing` in table `t` (key "k"); use `remove` to take a key out`` |
| `when` with no `otherwise:` given a value none of its branches has | `` `when` has no branch for `x`, and no `otherwise:` `` |
| Flows that run each other too deep (core.md §5.10) | `flows ran each other more than 1000 levels deep; check that each flow that runs itself has a case that finishes without running itself again` |
| A `repeat while` past its limit (core.md §5.11) | ``the `repeat while` loop on line 12 of main.prom ran 1000000 times and was stopped; ...`` |

A program `prom check` accepts never meets a value of the wrong type while it runs. The engines still say it plainly if one does (a flow the typed engines do not run typed runs with every value `dyn`, and runs what it is given), in the same words as the checker: `` `sorted` works on a list, but this is a whole number ``, `` `count of` works on a list, text, bytes or a table, but this is a number ``, `` `as text` works on text, a number, yes/no or an answer, but this is a list ``, `` `characters a to b of` needs a whole number here, but this is text ``, ``can't add text and a whole number; to put a number in text, turn it into text first, like `"Total: " + n as text` ``, `can't compare text with a number: only numbers are more or less than each other`, `a condition must be yes/no, but this is text`.
