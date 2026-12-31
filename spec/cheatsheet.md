# Prom: quick reference (spec 0.1)

Full definitions are in [`core.md`](core.md). Reserved words and what may change during 0.x: [`stability.md`](stability.md).

> The structure is written with English keywords. Prompts (the block under `ask ...:`) and description strings can be in any language.

## Comments

| Where | `#` means |
|---|---|
| In the structure (`flow`, `when`, `finish`, …) | a comment, to the end of the line |
| Inside a prompt block under `ask ...:` | prompt text, sent to the AI as written; so Markdown headings like `# Task` work in prompts |
| Inside a text `"..."` | the character `#` |

A comment cannot go inside a prompt: a line like `# TODO` there is sent to the AI. Put notes about a prompt above its `ask` line.

## Project

| Item | Where |
|---|---|
| Model, API key | `prom.toml`, section `[models.<name>]` |
| Module | each `.prom` file, named by its path from the project root: `/support/billing` |
| File and folder names | ASCII only: lowercase letters, digits, `_`, `-` |
| Import | optional, names are found automatically in the project |
| Folders read outside the project | `prom.toml`, `[permissions]` `read = ["../shared"]`; a single file: `prom run f.prom --allow read=../shared` |
| Folders written | `prom.toml`, `[permissions]` `write = ["out"]` (needed even inside the project); a single file: `prom run f.prom --allow write=out` |
| Environment variables read | `prom.toml`, `[permissions]` `environment = ["HOME", "INVOICE_*"]`; a single file: `prom run f.prom --allow environment=HOME` |
| A program's entry flow | `prom.toml`, `[program]` `main = "/cli/main.main"`: `flow main, gives integer:`, the exit code |
| Programs run | `prom.toml`, `[permissions]` `run = ["git", "tools/build.sh"]` (`"*"`: any); a single file: `prom run f.prom --allow run=git` |

## Declarations

| Written | Meaning |
|---|---|
| `use /support/billing` | gives the module the short name `billing` (optional) |
| `use /finance/vat as vat` | sets a short name of your choice |
| `ticket has:` + fields | record type |
| `email: text, optional "description"` | one field: type, may be empty, description for the AI |
| `category is one of:` + choices | named choices, reused in several places (advanced) |
| `step is one of:` + `question has:` + fields | a choice whose options carry fields: a variant record (advanced) |
| `knowledge policy from "docs/policy.md"` | document whose file name differs (advanced; not needed when the name matches) |
| `flow handle ticket, gives reply:` | a process |
| `flow refund ticket and order, gives reply:` | multiple inputs |
| `flow process document as text, gives result:` | input with a type different from its name |
| `flow reply message as text, gives text, optional:` | may also finish without a result (plain `finish`) |

## Statements in a flow

| Written | Meaning |
|---|---|
| `ask topic, answer is one of a, b, c:` + prompt | asks the AI to pick one of the choices, the answer goes into the variable `topic` |
| `ask kind, answer is one of "needs reply", spam:` | an answer with spaces goes in quotes, and is used as written everywhere |
| `paint { tint: "light blue" }` | where an answer is wanted, quoted text spelled like one *is* that answer; other text is an error |
| `ask note, answer is text:` + prompt | asks the AI, answer is text |
| `ask x about ticket and order, answer is T:` | lets the AI see only `ticket` and `order` |
| `..., using fast` | uses the `fast` model from `prom.toml` |
| `..., with prices` | gives this question the document `prices.md` next to the file; nothing to declare |
| `..., with policy and faq` | adds several documents |
| `set total to sum of amount in lines` | assigns a variable |
| `set colors to "red", "green" and "blue"` | a list, when it is the whole value of the line (`["red", "green"]` anywhere) |
| `set found to an empty list` | an empty list (`[]` also works) |
| `set found to missing` | a variable with no value yet; the first value set later gives its type, and it stays optional |
| `add item to booked` | appends to the end of a list |
| `add to tokens:` + fields | appends a record written as a block (advanced) |
| `set item 2 of booked to line` | replaces item number 2 of a list, in place when nothing else holds it (advanced) |
| `set prices to table of number` | a new, empty lookup table (advanced) |
| `set prices["apple"] to 30000` | adds a key to a table, or replaces its value |
| `remove "apple" from prices` | takes a key out of a table; nothing happens if it is not there |
| `if ...:` / `else if ...:` / `else:` | branches on a condition |
| `when topic is billing: ...` | branches on an answer, must cover every branch or have `otherwise` |
| `when topic is billing or refund: ...` | one branch for several answers |
| `when kind is "needs reply": ...` | a quoted answer |
| `when c is "(" or "[": ...` | branch on text or a number; needs `otherwise:` |
| `otherwise:` | all remaining cases, and any answer the AI gives outside the list |
| `for each line in items of invoice:` | loop over a list |
| `for each n from 1 to count of items:` | count from 1 to `count of items`, both included |
| `repeat while col is at most size:` | repeat while the condition is yes, at most 1,000,000 rounds (advanced) |
| `set r to run billing.handle` | runs another flow, passing inputs with the same name automatically |
| `run billing.handle with ticket: t` | passes an input with a different name |
| `set size to run size with line: x` | a `run` is always a whole value; to use its result in a larger one, name it first |
| `together:` + `ask`/`set` lines | runs those lines at the same time, then waits for all (advanced) |
| `hand over to billing.handle` | hands over to another flow completely, takes its result |
| `finish with reply` | finishes, returns the result |
| `finish` | finishes without a result: a flow without `gives`, or with `gives ..., optional` |
| `ask draft` in two branches of one `when` (or `if`/`else`) | allowed: only one of them runs; same answer type; after the branches, usable if every branch that goes on makes it |
| `stop with "Reason"` | stops with an error |
| `set s to step.question { name: "x" }`, `step.done` | a value of a choice with fields: the option and its fields (advanced) |
| `when s is question:` + `name of s` | the fields of an option are read where the option is known; also after `if s is question` (advanced) |
| `set w to w with depth: depth of w + 1` | a copy of a record with some fields replaced; inside a larger value, in parentheses: `[(w with depth: 1)]` (advanced) |

## Conditions

| Written | Meaning |
|---|---|
| `a is b`, `a is not b` | equal, not equal (`==`, `!=` also work) |
| `a is missing`, `a is not missing` | empty, not empty |
| `a is one of "x", "y"`, `a is not one of ...` | equal to one of the values, or to none |
| `a is one of names` | `a` is an item of the list `names` |
| `prices has "apple"` | the table `prices` has the key `"apple"` (advanced) |
| `a is more than b`, `a is less than b` | larger, smaller (`>`, `<` also work) |
| `a is at least b`, `a is at most b` | larger or the same, smaller or the same (`>=`, `<=` also work) |
| `and or not` | and, or, negation |

## Types and values

| Type | Value |
|---|---|
| `text` | `"Xin chào"`; escapes `\" \\ \n \t \r \u{1F600}` |
| `number`, `integer` | `1.5`, `42`, `1_000_000` |
| `yes/no` | `yes`, `no` |
| `list of X` | `"a", "b" and "c"` as the whole value of a line, `["a", "b"]` anywhere, `an empty list` |
| `table of X` | `table of X` makes an empty one; text keys, values of type `X` (advanced) |
| `table of X by integer` | the same, keyed by integers: `names[42]`, `keys of names` gives a list of integer, rising (advanced) |
| empty | `missing` |
| record | an indented block under the type name, `{ a: 1, b: "x" }`, or `reply { a: 1, b: "x" }` |
| a field | `vendor of invoice`, `name of customer of order` (`invoice.vendor` also works). A field named like a phrase word (`lines`, `count`, `first`, ...) is read with a dot: `invoice.lines` |
| choice with fields | `step.question { name: "x" }`, `step.done`; JSON `{"kind": "question", "name": "x"}` (advanced) |

## Text, lists, tables and files (advanced)

Never call the AI. See [`core.md` §5.10](core.md). Built-ins are phrases: `of` takes one value (`count of l + 1` is `(count of l) + 1`), phrases after a value (`as text`, `trimmed`, `div`) hold on tighter than `+ - * /`, `starts with` and `is a letter` sit with comparisons, and `otherwise` comes last. Parentheses only group. The old calls (`count(x)`) still work this release, with warning W0120; `prom fmt` rewrites them ([`core.md` §5.8](core.md)).

| Written | Gives |
|---|---|
| `"a" + "b"` | `"ab"`; text and a number do not mix, use `n as text` |
| `length of t` | number of characters |
| `characters of t` | list of one-character texts |
| `characters a to b of t` | characters `a` to `b`, counted from 1, both included: `characters 2 to 4 of "prompt"` is `"rom"` |
| `t starts with p`, `t ends with p`, `t contains p` | yes/no |
| `t split by ","`, `lines of t` | list of text |
| `list joined with ", "` | text |
| `t trimmed`, `t lowercased`, `t uppercased` | text |
| `x as text` | a number, yes/no or answer as text |
| `t as number` | a number, or `missing`; check `is not missing` |
| `t as integer` | a whole number (`42`, `-7`, `1_000`), or `missing`; check `is not missing` |
| `c is a letter`, `c is a digit`, `c is a mark` | yes/no: a letter, a digit, a combining mark (any script) |
| `t normalized` | `t` in Unicode NFC, the form names are compared in |
| `t decomposed` | `t` in Unicode NFD: each accented letter as its letter and its accents |
| `character of 13` | the character with that Unicode number |
| `character code of c`, `character codes of t` | the Unicode number of one character (65 for `"A"`), of each character of a text |
| `position of p in t`, `position of p in t from i` | where `p` first starts in `t`, from 1, or `missing` |
| `item i of list` | item number `i`, counted from 1 (`list[i]` also works); a field or phrase as the number goes in parentheses: `item (count of l) of l` |
| `first of list`, `last of list` | the first or last item |
| `items a to b of list` | items `a` to `b`, like `characters a to b of t` on text |
| `prices["apple"]` | the value of a key of a table, or `missing`: check `is not missing` |
| `keys of prices` | the keys of a table, sorted (Unicode code point order) |
| `count of prices` | how many keys a table has |
| `read file "data/words.txt"` | a UTF-8 file in the project, path from the project root |
| `prices["apple"] otherwise 0` | the value, or the default when it is `missing`; not optional |
| `list sorted`, `orders sorted by total` | ascending and stable: text by Unicode code point, numbers by value; records by a field |
| `a div b`, `a mod b` | integer division rounded down, and what is left: `-7 div 2` is -4, `-7 mod 2` is 1 |
| `a bit and b`, `a bit or b`, `a bit xor b`, `bit not a` | the 64 bits of integers, combined or flipped |
| `a shifted left by n`, `a shifted right by n`, `a rotated left by n`, `a rotated right by n` | the bits moved by 0 to 63 places (zeros brought in by shifts) |
| `a wrapping plus b`, `a wrapping minus b`, `a wrapping times b` | arithmetic modulo 2^64, never past the range |
| `a as unsigned text`, `a as hex` | the 64 bits as an unsigned decimal, as 16 hex digits |
| `empty bytes`, `t as bytes`, `[1, 2] as bytes` | bytes: no bytes, the UTF-8 of a text, a list of 0 to 255 |
| `b as text`, `b as hex`, `digest of b` | the bytes as UTF-8 text or `missing`; as hex digits; their BLAKE3 hash (32 bytes) |
| `count of b`, `byte i of b`, `bytes a to b of b`, `for each n in b` | how many bytes; byte `i` (from 1); a part; each byte |
| `add b to buf`, `add byte 10 to buf`, `add unsigned 32 bit little endian n to buf` | bytes appended in place |
| `unsigned 16 bit big endian at i of b`, `set signed 32 bit little endian at i of buf to n` | an integer of fixed width read, written over (the order is required past 8 bits) |
| `read text of file p`, `read bytes of file p`, `file p exists` | a file's text, its bytes, whether it is there (from the project root; outside it where `[permissions]` grants) |
| `set r to try read text of file p` | an `outcome of text`: `done` with `value`, or `failed` with `problem` (`kind`, `message`, `path`) instead of stopping the run |
| `when r is done:` / `if r is failed:`, `r otherwise d`, `r or stop` | look into an outcome; its value or `d`; its value or stop with its problem's message |
| `finish with outcome.failed { problem: problem of r }` | hand a failure on as an outcome of another type |
| `write v to file p`, `append v to file p`, `write v to file p, private` | a whole file replaced at once (text or bytes, line endings kept), added to, owner only |
| `make folder p`, `move file a to b`, `copy file a to b`, `delete file p`, `delete all of folder p`, `touch file p` | folders and files changed (also `move folder`, `delete folder` for an empty one) |
| `folder p exists`, `entries of folder p`, `details of file p` | whether it is a folder; what it holds, sorted by name (`name`, `kind`, `size`, `modified`); a file's `kind`, `size`, `modified`, `private` |
| `folder part of p`, `name part of p`, `path parts of p`, `p is an absolute path`, `p resolved` | paths as text: `"a/b"`, `"c.md"`, `["a", "b", "c.md"]`; whole path, links followed |
| `project folder`, `current folder`, `temporary folder`, `user cache folder` | folders of the system, absolute |
| `time now`, `clock now`, `16 random bytes` | milliseconds since 1970; nanoseconds for measuring; secure random bytes |
| `set s to open file p for reading` (`writing`, `appending`) | a stream: `read line from s` (or `missing`), `read up to n bytes from s`, `read all of s`, `write v to s`, `flush s`, `close s`; one owner at a time |
| `program arguments`, `program path` | a program's arguments (list of text) and its executable's path (core.md §5.19) |
| `environment variable "HOME"`, `environment variables` | a variable (text, optional), or all the project may read (table of text); needs `environment` under `[permissions]` |
| `write v to standard output`, `read line from standard input`, `standard error is a terminal` | the standard streams, streams like open files |
| `exit with code 2` | ends a program at once with that exit code |
| `set r to run command { program: "git", arguments: ["status"] }` | runs a program to its end (no shell): `exit_code of r`, `output of r`, `errors of r`; `, waiting at most 500` ends it after 500 ms (core.md §5.20) |
| `set p to start command c`, `wait for p`, `end process p` | a program that keeps running: `write v to input of p`, `read all of output of p`; one owner at a time |
| `set t to start run f with x: 1`, `wait for t` | runs a flow as a task beside this one, and waits for what it gives; on a line of its own, the flow waits for it as it finishes (core.md §5.21) |
| `set c to channel of text` (`, holding 10`), `send v to c`, `receive from c`, `for each v in c:`, `close c` | values from one task to another; `receive` gives `missing` once it is closed and empty |
| `set n to shared 0`, `change n as x:`, `snapshot of n` | one value tasks change one at a time; nothing in `change` may wait (E0415) |
| `set l to listen on "127.0.0.1:0"`, `for each conn in l:`, `close l` | a server: each connection accepted, until the listener is closed; `local address of l` says where (core.md §5.22) |
| `set c to connect to "host:443", waiting at most 5000`, `close writing of c` | a connection, read and written as a stream; `, waiting at most n` after its reads and writes too |
| `unsafe:`, `signed 32 bit at address a`, `allocate n bytes aligned to 8`, `foreign flow f ..., named "strlen"` | raw memory and calls to C, only in the modules `[permissions] unsafe` lists (core.md §5.23) |
| `hold lock on file p:` (`, if free`) | the block runs holding a lock other processes wait for (or skip it); let go when the block ends |
| `set r to try write v to file p` | an `outcome`: `done`, or `failed` with its `problem` |
| `set r to run count_down with n: n - 1` | a flow may run itself, up to 1000 levels deep (250 in the browser playground) |

## Tests

| Written | Meaning |
|---|---|
| `test "name":` | a test (add `for <flow>` if the file has several flows) |
| `ticket:` + fields | input data |
| `pretend topic is billing` | fixes an answer, does not call the AI |
| `pretend topic is "unclear"` | an answer outside the list, to test `otherwise` |
| `pretend billing.assess is assessment:` + fields | fixes an answer in another module |
| `pretend account is office then software` | a question inside a loop, one answer per iteration |
| `expect steps: topic, billing.assess` | expected path |
| `expect result: "Published"` | expected result: a value, a list, a record, or `missing`; may go with `expect steps` |
| `expect stop: "Reason"` | expected error (not with `expect result`) |

## Command line

| Command | What it does |
|---|---|
| `prom check` | checks the whole project |
| `prom run <file.prom> "text"` | runs the file's flow with one text input |
| `prom run <file.prom> --input '{"a": 1}' [--flow name]` | runs a flow with inputs given as JSON |
| `prom test [--offline]` | runs tests |
| `prom fmt [file-or-folder] [--check]` | rewrites old calls of built-ins as phrases, moves a `run` inside a value to its own line, and writes fields, items, lists and comparisons in words |
| `prom tokens <file>`, `prom ast <file>` | prints the tokens or the parse tree as JSON |
| `prom run <file.prom> --program -- a b` | runs the program's entry flow with arguments `a b`, exits with its code (core.md §5.19) |
| `prom run ... --no-trace` | runs without saving the trace in `.prom-traces/` |
| `prom run <file.prom> --allow read=../shared` | grants a single file without `prom.toml` more for one run (core.md §5.17) |
| `prom run ... --estimate` | prints the questions the run could ask, estimated tokens and a price range; calls no AI |
| `prom run ... --reuse-answers` | development only: reuses an earlier answer for exactly the same request (`.prom-cache/answers/`); `--answers-older-than 1d` ignores old ones |
| `prom test --estimate`, `prom test --reuse-answers` | the same, for the questions of tests without `pretend` |
| `prom cache size` | shows what `.prom-cache/` holds; `--store`: the store shared by every project, by kind and build, and its size limit (`PROM_STORE_LIMIT`, 1GB by default); `prom cache clear --store` deletes it |
| `prom cache clear` | deletes `.prom-cache/` but the saved answers (`--all`: those too) |
| `prom cache clear-answers` | deletes the saved answers |
| `prom trace <trace.json>` | shows what each question of a run saw, its answer, tokens and time |
| `prom replay <trace.json>` | runs again with the recorded answers, no AI calls, and compares |
| `prom replay <trace.json> --to-test` | prints a `test` that turns the run into an offline test |
| `prom serve <file-or-folder> [--port 8080]` | serves the flows over HTTP: `GET /` lists them, `POST /flows/<flow>` runs one ([serve.md](serve.md)) |
| `prom build <file-or-folder> [-o out] [--flow name]` | experimental: a standalone executable that runs one flow as `prom run` does, or a project's `[program]` (needs a C compiler; core.md §10) |

## Template

```prom
flow review request as text, gives text:

    ask verdict, answer is one of approve, reject:
        <prompt, in any language>

    when verdict is approve:  finish with "Đã duyệt"
    when verdict is reject:   finish with "Từ chối"


test "approve (offline)":
    request: "..."
    pretend verdict is approve
    expect steps: verdict
    expect result: "Đã duyệt"
```
