# Changelog

All notable changes to prom are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
the 0.x rules in [spec/stability.md](spec/stability.md).

## [Unreleased]

### Added

- Reads of standard input with a time limit (PROM-186, M12 S9b;
  spec/system.md *As built (S9b)*): `read up to n bytes from standard
  input, waiting at most d`, and `read line from` and `read all of`
  standard input with `, waiting at most d`, on both engines and in
  executables. The limit is for the whole read; one that runs out fails
  with kind `"timed out"` and keeps what came for the next read. Before,
  a limit was refused on any stream but a connection.
- `unsafe`: raw memory and calls to C, for the runtime written in prom
  (PROM-191, M12 S10; spec/core.md §5.23, spec/system.md §14,
  spec/typed.md §6.95). Only in the modules `[permissions] unsafe` lists
  (E0430), and only inside an `unsafe:` block (E0431): machine types
  (`signed 32 bit`, `unsigned 8 bit`, `float 64 bit`, `address`, ...,
  E0432 elsewhere), memory records (`head has, in memory:`), `allocate n
  bytes aligned to a`, `free a`, `<kind> at address a` and `set ... at
  address a to v`, `copy n bytes from address a to address b`, `bytes at
  address a, n of them`, `address of v`, `memory size of head`, atomics
  (`atomically add`, `swap`, `exchange`) and `fence`; `foreign flow f ...,
  named "strlen"` (`, from "library"`) calls a C function, and `flow f ...,
  exported as "k":` is a flow C can call. An unsafe module has no `ask` or
  `pretend` (E0433); the playground refuses all of it (E0421). Both
  engines run it. The first user: the kernel's text comparison is
  `selfhost/kernel.prom`, compiled as a C function and linked into prom in
  place of the Rust one (`PROM_KERNEL=rust` puts it back).
- Sockets (PROM-185, M12 S9; spec/core.md §5.22, spec/system.md §13,
  spec/typed.md §6.94). `listen on a` gives a `listener` (a shared
  handle: several tasks may accept from it); `accept from l` and `for each
  c in l:` give each connection, until `close l`; `connect to a` connects;
  `local address of l` says where it listens. A connection is a stream,
  read and written as a file is; `close writing of c` ends its writing
  alone. `, waiting at most n` (milliseconds) goes after `accept from`,
  `connect to` and a connection's reads and writes (kind `"timed out"`).
  The `network` permission is effective: `network = ["listen 127.0.0.1",
  "connect api.example.com:443"]` under `[permissions]`, or `prom run
  --allow "network=listen 127.0.0.1"` (E0420 without; an address worked
  out while running is refused when it runs). `prom check` shows `uses the
  network`; the playground refuses sockets (E0421). Both engines and
  executables run them.
- Tasks, channels and shared cells (PROM-182, M12 S8; spec/core.md §5.21,
  spec/system.md §12, spec/typed.md §6.92). `start run f with ...` runs a
  flow as a task and gives a `task of X`; `wait for t` gives what it gave
  (`try` too). A task on a line of its own belongs to the flow that started
  it, which waits for all of them as it finishes. `channel of X` (`,
  holding n` for one with a limit), `send v to c`, `receive from c` (`,
  waiting at most n`), `for each v in c:` and `close c` carry values from
  task to task. `shared v`, `change c as x:` and `snapshot of c` hold one
  value tasks change one at a time; nothing in a `change` block, or in the
  flows it runs, may wait (E0415). When every task waits on a channel or a
  task, the run stops with an error that names each wait. Tasks need
  `tasks = true` under `[permissions]` (`--allow tasks`), E0420 without;
  `prom check` shows `runs tasks`; the playground refuses them (E0421).
  Tasks run on a pool of threads, and so do the branches of `together`;
  both engines and executables run them.
- Running other programs, and handles everywhere (PROM-180, M12 S7;
  spec/core.md §5.20, spec/system.md §10 and §11, spec/typed.md §6.90).
  `run command c` runs a program to its end and gives a `finished command`
  (`exit_code`, `output`, `errors`); `, waiting at most n` ends it after `n`
  milliseconds (kind `"timed out"`). `start command c` gives a process:
  `input of p`, `output of p` and `errors of p` are streams, `wait for p`
  (with a limit too) gives its `finished command`, `end process p` ends it.
  `command` (`program`, `arguments`, `folder`, `environment`, `input`,
  `output_to`, `errors_to`) and `finished command` are built-in records;
  `run command:` takes the fields on the next lines. No shell is used. The
  `run` permission is effective: `run = ["git"]` under `[permissions]`, or
  `prom run --allow run=git` for a single file (E0420 when nothing is
  granted, or for a name written out that is not; a path or a name worked
  out while running is refused when it runs). `prom check` shows `runs
  programs`; the playground refuses them (E0421). The rules of streams
  (E0410 to E0412) hold for processes and for records, lists and tables
  that hold a stream or a process; a flow that gives away a handle it is
  given takes it, and the caller's name is gone after the `run`; a name
  that holds only standard streams is shared.
- Programs, their arguments, environment and standard streams (PROM-177,
  M12 S6; spec/core.md §5.19, spec/system.md §9, spec/typed.md §6.88). A
  project names its entry flow in prom.toml (`[program] main =
  "/cli/main.main"`, E0209 when malformed): a flow that takes no inputs and
  gives an integer, the exit code. `prom run <file> --program -- args` runs
  it (a file without `[program]`: its flow `main`), with no trace; a `stop`
  prints its message on standard error and exits with 1. `prom build` of a
  project with `[program]` makes an executable that runs it with its own
  arguments and exits with its code. New phrases: `program arguments`,
  `program path`, `environment variable n` (text, optional), `environment
  variables` (table of text), `standard input`, `standard output`,
  `standard error` (streams, read and written as open files are), `s is a
  terminal`, and the statement `exit with code n`. The `environment`
  permission is effective: reading a variable needs `environment = [...]`
  under `[permissions]` (`*` at the end of a name) or `prom run --allow
  environment=NAME` (E0420 otherwise; a name worked out while running and
  not granted is refused). `prom check` shows `reads its arguments`,
  `reads the environment` and `uses standard streams`. The playground
  shows what a program writes to standard output and error, has no
  arguments, and refuses environment variables, standard input, `program
  path` and `exit` (E0421). No word became a keyword.
- Files and folders (PROM-171, M12 S5; spec/core.md §5.18, spec/system.md
  §8, spec/typed.md §6.83). `write v to file p` (replaced at once, through
  a file of its own renamed over it; `, private` for the owner only),
  `append v to file p`, `make folder p`, `move file a to b`, `move folder a
  to b`, `copy file a to b`, `delete file p`, `delete folder p`, `delete
  all of folder p`, `touch file p`; `folder p exists`, `entries of folder
  p` (sorted by name, each a `folder entry`), `details of file p`; paths as
  text: `folder part of p`, `name part of p`, `path parts of p`, `p is an
  absolute path`, `p resolved`; `project folder`, `current folder`,
  `temporary folder`, `user cache folder`; `time now`, `clock now`, `n
  random bytes`. Open files: `open file p for reading` (`writing`,
  `appending`) gives a `stream`, read with `read line from s`, `read up to
  n bytes from s` and `read all of s`, written with `write v to s`,
  `flush s` and `close s`; a stream has one owner at a time, which the
  checker holds a flow to (E0410 used after it was given away or closed,
  E0411 compared, E0412 given away in a loop). Locks between processes:
  `hold lock on file p:` and `hold lock on file p, if free:` hold the lock
  for their block (E0414 the same file again inside it). Each of them can
  be tried, `try write v to file p` giving the plain `outcome`. The `write`
  permission is effective: nothing is written without a `write` grant in
  prom.toml (or `prom run --allow write=...`), even in the project (E0420).
  `prom check` shows `writes files`, `uses the clock`, `uses random
  bytes`. Executables made by `prom build` carry their project's grants
  and work on the disk from the folder they are started in. The playground
  reads its project's files only (E0421 for the rest), with the browser's
  clock and random numbers. A relative path still starts at the project
  root, for every operation. No word became a keyword.
- Tables keyed by integers and items set by position (PROM-173;
  spec/core.md §5.2 and §5.12, spec/typed.md §6.85). `table of X by
  integer` is a table whose keys are integers, written wherever a type or a
  new table is: `names[42]`, `set names[-1] to "none"`, `remove 42 from
  names`, `names has 42`, `count of names`, and `keys of names`, a list of
  integer, rising. Looking a key up builds no text and hashes one word.
  `set item i of xs to x` replaces item `i` of a list (from 1, as `item i of
  xs` reads it), in place when nothing else holds the list, inline in
  native code for items of integers, numbers and yes/no. A key of the other
  kind, or a value of another type, is E0250; anything but `integer` after
  `by` is E0100. In JSON the keys are the integers' decimal text. The
  types worked out in prom for lowering (`PROM_LOWER=prom`) use both. The
  AST's `table_type` and `new_table` gain `by_integer`.
- Failure as a value and permissions (PROM-168, M12 S4; spec/core.md
  §5.17, spec/system.md §6 and §7, spec/typed.md §6.81). `read text of file
  p`, `read bytes of file p` and `file p exists` read files; `try` before
  one of them (or before `read file p`) gives an `outcome of X` instead of
  stopping the run: `done` with its `value`, or `failed` with a `system
  problem` (`kind`, `message`, `path`, `code`), looked into with `when`,
  `if`, `r otherwise d` and `r or stop`, handed on by flows that `give
  outcome of X`, and made with `outcome.done { value: ... }` and
  `outcome.failed { problem: ... }`. E0401 (`try` before something that
  cannot fail for outside reasons), E0403 (a line that tries and keeps
  nothing). `[permissions]` in prom.toml grants folders outside the project
  to read (`read = ["../shared", "~/data"]`; `write`, `environment`, `run`,
  `network`, `tasks` and `unsafe` are checked and grant nothing yet); a
  path written out that no grant covers is E0420; a path worked out while
  running is refused then (kind `refused`). A single file is granted more
  for one run with `prom run --allow read=...`, named in the trace.
  `prom check` shows flows that read files as `system reads files`. After
  `if x is o` whose branch ends the flow, and in `otherwise:`, a choice
  with fields knows its one other option. Existing programs check and run
  as before: no word is a keyword, `read file` keeps its messages, and a
  path of it written out is still refused only while running.
- `bytes` (PROM-163, M12 S3; spec/core.md §5.16, spec/system.md §5,
  spec/typed.md §6.77), a built-in type for what files and protocols
  carry: `empty bytes`, `t as bytes` (the UTF-8 of a text, sharing its
  memory), `l as bytes` (a list of 0 to 255), `b as text` (UTF-8, or
  `missing`), `b as hex`, `digest of b` (BLAKE3, 32 bytes), `count of b`,
  `byte i of b` (from 1), `bytes a to b of data`, `for each n in b`, `+`,
  `starts with`, `ends with`, `contains`, `position of p in b`, `is`; `add
  b to buf`, `add byte n to buf` and `add <kind> n to buf`, which grow the
  bytes in place; and integers of fixed width, `<kind> at i of b` and `set
  <kind> at i of buf to n`, where a kind is `signed`, `unsigned` (8, 16, 32,
  64 bit) or `float` (32, 64 bit), and the order, `little endian` or `big
  endian`, is required past 8 bits (E0404). The same results and messages
  on every engine and in the playground. Each word is a phrase only where
  the rest of it follows, so no program changes meaning, and a project's own
  type named `bytes` stays its own.
- Character codes and positions, and the integers as bits (PROM-159, M12
  S1 and S2; spec/core.md §5.10 and §5.15, spec/typed.md §6.75):
  `character code of c` (the Unicode number of one character),
  `character codes of t` (stepped through in `for each` without making the
  list), `position of p in t` and `position of p in t from i` (where `p`
  first starts, counted in characters from 1, or `missing`); `a bit and b`,
  `a bit or b`, `a bit xor b`, `bit not a`, `a shifted left by n`, `a
  shifted right by n`, `a rotated left by n`, `a rotated right by n` (by 0
  to 63, else the run stops), `a wrapping plus b`, `a wrapping minus b`,
  `a wrapping times b` (modulo 2^64), `a as unsigned text` and `a as hex`.
  The same results and messages on every engine and in the playground.
  Each word is a phrase only where the rest of it follows, so no program
  changes meaning: `position of x` without `in` is still a field.
- Design: [spec/system.md](spec/system.md) (PROM-158, M12 T1), the system
  layer prom needs to write its own runtime: character codes, integers as
  bits, `bytes`, failure as a value (`try`, `outcome`, `or stop`),
  permissions in `prom.toml`, files and folders, the program's arguments,
  environment and standard streams, child processes, handles, tasks,
  channels and shared cells, sockets, `unsafe` blocks in listed modules, a
  build cache shared per user and bounded, how each runs on both engines and
  the playground, and a plan of PR-sized steps with the Rust each one lets us
  delete. Nothing of it is built yet; no program changes.

### Changed

- `prom lsp` speaks the Language Server Protocol in prom (PROM-186, M12
  S9b; spec/system.md *As built (S9b)*, spec/typed.md §6.98):
  `selfhost/lsp_server.prom` reads the editor's messages from standard
  input, frames them by their `Content-Length`, reads their JSON, keeps
  to the protocol's order, waits for the editor to pause before a check,
  and writes every answer and note byte for byte as before, with the
  same exit codes. What a message asks (the open files, their checks,
  the answers and their JSON) stays in Rust, and answers on the server's
  own thread: no thread stands between the editor and the server. Hover
  and definition answer at least as fast as before, completion and a
  file's outline faster; starting takes about 0.6 ms longer (the
  selfhost programs load before the first message, where they loaded at
  the first check). The Rust crates `lsp-server` and `lsp-types` are no
  longer used, nor
  `crossbeam-channel`, `crossbeam-utils`, `fluent-uri` and `serde_repr`,
  which only they brought. An error before `initialize` now says
  `expected initialize request, got <method>`, and the problems of
  several files are sent in the order of their URIs.
- `prom serve` is written in prom (PROM-185, M12 S9; spec/serve.md,
  spec/typed.md §6.94): `selfhost/serve.prom` listens, answers each
  connection on a pool of tasks, and reads, checks, routes and answers
  each request, with the same replies byte for byte and the same log
  lines. What a request runs (the project, `GET /`'s list, the runs and
  their traces) stays in Rust. When `prom serve` cannot listen, the reason
  is given in prom's words (`the address is in use`), not the system's.
- The build cache is one store per user, written in prom (PROM-175, M12
  C1; spec/system.md §15, spec/core.md §10, spec/typed.md §6.86). What
  `.prom-cache/` kept by content (`selfhost`, `selfhost-typed`,
  `selfhost-project`, `prom-asts`, `typed`, `native`) is kept in
  `store/` in the user's cache instead, shared by every project, checkout
  and worktree, written by `selfhost/store.prom` on threads of their own
  while a command runs, capped at 1 GB (`PROM_STORE_LIMIT`), and swept
  least recently used first; one `prom` sweeps at a time and none waits
  for it.
  `.prom-cache/` keeps only the saved answers. `prom cache size --store
  [--json]` shows the store by kind and by build of prom, `prom cache
  clear --store` deletes it. Checking this repository's selfhost programs
  leaves 24.2 MB instead of 71.7 MB; everything in it checked, tested and
  run, 35.0 MB instead of 159.7 MB; a second worktree doing the same adds
  0.7 MB instead of 155 MB. A project checked as several targets no longer
  keeps a copy of its typed modules for each (PROM-167). `PROM_CACHE_LIMIT`
  is no longer read; the layout before the store is removed by the first
  command that writes to it.

- The first part of lowering is written in prom (PROM-169, PROM-156 step
  7a; spec/typed.md §6.82): `selfhost/lower.prom` works out the types
  each flow is lowered with (the type table, the type of every value and
  `ask`, definite assignment and the joins of the variables) from the
  parser's trees and the checker's log, and hands them to Rust as `bytes`
  (spec/tir-codec.md §9). `PROM_LOWER=prom` lowers with them, `compare`
  works them out both ways and stops at the first difference, saying
  where it is; `rust`, the default, is lowering as before, and does not
  read `lower.prom`. No difference on every file and folder of the
  repository and of v0.9.0, v0.12.0 and v0.15.0. It is 12 to 16 times
  slower than the Rust code for now (94 ms against 7 ms on the selfhost
  project), which is why it is not the default. The browser playground
  leaves it out.
- The lowering in Rust is deleted (PROM-187, PROM-156 step 9; spec/typed.md
  §6.96): `selfhost/lower.prom` lowers every flow of every program, prom's
  own included, typed and with every value `dyn`. `src/runtime/tir/lower.rs`
  and the replay of the checker's types in Rust are gone (about 6,200
  lines). `PROM_LOWER=rust` and `PROM_LOWER=compare` are refused (exit code
  2), as `--rust-frontend` was; `PROM_LOWER` empty or `prom` changes
  nothing. `PROM_EVERY_FLOW_DYN=1` no longer runs prom's own programs that
  way, linked into it or not. Every program gives the same output as
  before.
- The browser playground lowers with `selfhost/lower.prom`, as `prom`
  does (PROM-188, PROM-156 step 9; spec/typed.md §6.96). Its module grew
  2.0% (brotli; 803 kB to 819 kB) rather than the 20% of linking
  `lower.prom` as it was: a program linked without machine code no longer
  carries its flows' registers and machine-code parts apart from their
  TIR (they are made from it), and the selfhost programs linked into the
  playground keep their calls (no small flow run in place) and leave out
  names only messages about the TIR show. Its answers are the same.
- The bootstrap seed carries what `selfhost/lower.prom` made of prom's
  own programs, their types and the TIR of every flow, instead of the
  checker's typing (PROM-187, PROM-156 step 9; spec/typed.md §6.96). A
  build of prom no longer lowers anything in Rust: the seed's programs run
  on the TIR it carries, and they lower the selfhost sources prom links.
  `scripts/refresh-seed.sh --check` checks lowering's fixed point too. The
  seed is 3.5% smaller (4.85 MB); `selfhost.image`, `selfhost.code` and
  `selfhost.text` are unchanged.
- The Rust syntax tree is deleted (PROM-192, PROM-156; spec/typed.md
  §6.97): `src/ast.rs`, its reader from the prom parser's trees
  (`ast_read.rs`) and its codec (`cache/ast_codec.rs`), with
  `lower_decls.rs`, `walk.rs` and `token.rs` (about 3,000 lines; 470
  added). Lowering's results are keyed by module and declaration, a
  module's declarations are read from the prom parser's tree, and `prom
  fmt` numbers values on that tree. The seed (format 3) and the project
  cache hold declarations in place of trees: the seed is 38% smaller
  (2.98 MB), `prom` 1.2 MB smaller and the playground 2.0% smaller
  (brotli), and a first `prom run` of a large project is faster (the
  selfhost lexer: 242 to 167 ms). The cache entries `ast`, `asts` and
  `prom-asts` of older versions are no longer read; `prom-decls` replaces
  the last. Every program gives the same output as before.
- `selfhost/lower.prom` lowers the flows that run tasks, channels, shared
  cells and sockets, and the flows that run with every value `dyn`, which were
  still lowered in Rust (PROM-184, PROM-156 step 9; spec/typed.md §6.93).
  `PROM_LOWER=compare` finds no difference on every file and folder of the
  repository and of v0.9.0, v0.12.0 and v0.15.0, on both engines, with and
  without every value `dyn`. The flows a project runs with every value
  `dyn` are lowered in one run of `lower.prom` for the whole project, the
  first time one is needed. `PROM_EVERY_FLOW_DYN=1` no longer runs prom's
  own programs that way, only the project's. The browser playground still
  lowers in Rust: linking `lower.prom` into it would make it 20% larger
  (brotli).
- A flow the typed engines do not run typed (the checker warned W0280, a
  value that may be missing used without a check; a value never of the type
  the checker gives its place; two inputs of one name; a flow that runs one
  of these; or a value given from outside with a field a closed record type
  does not declare) runs on the typed engines too, lowered with every value
  `dyn`, instead of on the dynamic virtual machine (PROM-157, M10 T7;
  spec/typed.md §6.74). It gives the same results, errors and traces.
- What `prom tokens` and `prom ast` print is written in prom (PROM-155,
  M10 T6; spec/typed.md §6.73). The JSON Lines of a file's tokens and the
  JSON of its tree moved from `src/tokens.rs` and `src/ast_dump.rs` to
  `selfhost/dump.prom`. That module prints straight from what the lexer and
  the parser written in prom read, so `prom ast` no longer reads the
  parser's tree back into the Rust syntax tree (`ast_read::tokens` is
  deleted too). The output is the same, byte for byte, errors included:
  4,692 commands (`tokens` and `ast`, colors on and off, from two folders,
  and the refused calls) over every `.prom` file and folder of the
  repository and of v0.9.0, v0.12.0 and v0.15.0, against main. Over 2,000
  broken copies of its files, 16,000 commands print the same, except one
  case where main failed: a text left open on a line ending in `\r\n`.
  There main's `prom ast` stopped with "no token ends at line L, column
  C", because the Rust read-back measured the text through the `\r`. Now
  it prints the tree and the syntax error like any other broken file.
  Rust keeps reading the file, writing the output, whether the terminal
  wants colors, and the exit codes. `prom ast` on `selfhost/parser.prom`
  is 37% faster and `prom tokens` 17%. Other commands start as before:
  the new module is linked in a part of its own, read only by these two.
  684 lines of Rust fewer. `prom` is 0.15 MB larger with the new module's
  code; the browser playground leaves it out (the same size within 0.1%).
- What `prom check` prints is written in prom (PROM-153, M10 T4;
  spec/typed.md §6.71): each problem in the layout compilers use (its file
  and place, the line, `^` under the range, the label and notes, in terminal
  colors), the summary of the modules and their flows, the counts, and the
  document of `prom check --json`, moved from `src/diag.rs`,
  `src/cli/mod.rs` and `src/check_json.rs` to `selfhost/output.prom`. `prom
  check` prints in the same run that checks the project, so the report no
  longer crosses into Rust; `prom run`, `test`, `build`, `serve` and
  `replay` print a project's errors with it, `prom tokens` and `prom ast` a
  file's, and the browser playground its Check, instead of a copy of its
  own. The output is the same, byte for byte, with colors and without, for
  people and as JSON: against main, 9,422 commands (`check`, `check --json`,
  `tokens`, `ast`, `run`, `test`, `build`, colors on and off) over every
  `.prom` file and folder of the repository and of v0.9.0, v0.12.0 and
  v0.15.0, and 47,675 over 2,000 broken copies of its files, print the same,
  and so do the playground's 880 answers on 176 files. Rust keeps whether
  the terminal wants colors, how a path is shown, and writing the output.
  The problems are written at once rather than two writes each: a check with
  many errors is 13% faster (17% with `--json`); a clean one takes as long
  as before. `prom` is 0.08 MB larger, the playground's module 0.8%
  (brotli).
- A command pays at its start only for the selfhost flows it may run
  (PROM-152; spec/typed.md §6.70): the flows of the tools written in prom
  (`prom fmt`, `prom lsp`'s answers, `--estimate`) are linked into `prom`
  in parts of their own, each read the first time one of its flows runs,
  instead of every command reading all 670 flows when it starts. `check`,
  `test` and `run` read the 361 flows of the front end, as before `prom
  fmt` moved to prom; `prom fmt` reads its own 126 more, `prom lsp` 179,
  `--estimate` 42, and a tool moved to prom later adds nothing to the
  start of the commands that do not run it. Reading the program linked
  into prom and putting its machine code in place take 105 µs of work
  instead of 151 (main), against 92 before `prom fmt` moved; every command
  prints the same. Reading a flow's registers when it is first entered is
  faster too.
- `prom run --estimate` and `prom test --estimate` are written in prom
  (PROM-151, M10 T3; spec/typed.md §6.69): which questions a run could
  ask, with their models, documents and values, the schema of each answer
  (written as a run sends it, character for character), the smallest
  answers, the tokens and the totals per model with the providers' prices,
  386 lines of Rust, moved to `selfhost/estimate.prom`, which works on the
  trees of the front end written in prom and the flows its checker finds
  each flow runs. The output is the same, byte for byte: the `--estimate`
  goldens pass as they were, and against main, on every `.prom` file of
  the repository and of v0.9.0, v0.12.0 and v0.15.0, with every flow,
  several inputs and five setups of providers (56,855 runs), and on
  2,144 broken copies of its files (78,012 runs), it prints
  the same. Rust keeps reading the documents, writing the values given as
  JSON, asking the providers for their prices, and printing. It takes as
  long as before, and `prom test --estimate` on a project where no test
  would call the AI no longer works out every flow's calls
  (2.6 times faster on `selfhost/`). The binary is 0.26 MB larger with
  the new module's code; the browser playground leaves it out.
- `prom lsp`'s answers are written in prom (PROM-150, M10 T2; spec/typed.md
  §6.68): go to definition, hover, the symbols of a file and completion,
  1,715 lines of Rust, moved to `selfhost/lsp.prom`, which is compiled
  into `prom` with the front end written in prom and works on that front
  end's trees and tokens as it reads them, with nothing read back into
  Rust. Every answer is the same: the LSP goldens pass as they were, and
  against main, driving `prom lsp` over all 591 `.prom` files of the
  repository and of v0.9.0, v0.12.0 and v0.15.0 (4.5 million answers) and
  over 1,200 broken copies of its files (400,000), it answers the same. Rust keeps
  the protocol (the messages, the open files, the diagnostics) and the
  editor's positions. It is also faster: on Apple M1 Max, the server's
  time for a hover or a definition in `selfhost/parser.prom` is 19 to
  27 µs instead of 180 to 190, a completion 301 instead of 425, the
  symbols 654 instead of 775, and on a small file every answer takes as
  long or less; a check after an edit in `selfhost/` takes 45 ms instead
  of 59, as the trees are no longer read back into Rust. The binary is
  0.6 MB larger (10.7 MB stripped) with the new module's code. The browser
  playground leaves out the tools it never runs (`prom fmt` and these
  answers), so its module is 0.8% smaller with brotli.
- `prom` is 16% smaller: 10.0 MB instead of 12.0 for aarch64-apple-darwin,
  stripped as released (PROM-149; spec/typed.md §6.67). The parts of the
  front end written in prom that `prom` reads only off its usual paths
  (their trees, the text of their sources, the TIR of their flows) are
  kept packed in the binary and unpacked the first time they are needed,
  which no usual command does; and the machine code of the front end is
  9% smaller, a drop of a value that is not the usual case now calling one
  function of the runtime instead of repeating that code at every drop.
  Every command and engine prints the same and is as fast as before. The
  browser playground is unchanged.
- The browser playground's module is 16% smaller (2.4 MB instead of 2.9;
  732 KB instead of 809 compressed with brotli), and a part of the front
  end written in prom that the playground never runs no longer makes it
  larger (PROM-148; spec/typed.md §6.66). The module now has only the
  flows of the selfhost programs that coloring and checking a file run,
  and not the text of the selfhost sources, which it never read. With
  `prom fmt` written in prom (PROM-147) it stays the same size, where it
  grew by 13% before. Check, Test, the list of flows and the colors give
  the same output as before.

### Fixed

- A `send` to a channel now wakes a task waiting in `receive from c,
  waiting at most n`; before, it waited out its whole limit unless a task
  waiting without a limit was there too (PROM-185).
- `prom run` of a file with no errors, in a folder without `prom.toml`
  where other files it does not use have errors, no longer crashes ("the
  TIR of flow `f` is not sound"). Those files are now never made ready to
  run, as `prom check <file>` already did not report them. The same crash
  is fixed in `prom test`, `prom replay`, `prom serve`, `prom build` and
  the programs it makes, on every engine. A program with errors still
  stops with the errors `prom check` shows and `cannot run: N error(s)`.
  Programs that `prom build` makes now carry a new format
  (`prom-program 4`). (PROM-137)

### Changed

- `prom fmt` is written in prom (PROM-147, M10 T1; spec/typed.md §6.65):
  its rewriting, both passes, moved from 2,100 lines of Rust to
  `selfhost/fmt.prom`, which is compiled into `prom` with the front end
  written in prom and works on that front end's tokens and trees as it
  reads them, with nothing read back into Rust. Its output is the same,
  byte for byte: the goldens of `tests/fmt.rs` pass as they were, and
  against 0.17.0, on every `.prom` file of the repository and of v0.9.0,
  v0.12.0 and v0.15.0 (on stdin, by file, by folder, and writing), on
  60,000 broken copies of them and on 4,800 small projects, it prints and
  writes the same. Rust keeps finding, reading and writing the files,
  running them on threads, and the project's types, which pass 2 asks
  for to tell a list from text. It is also faster: on Apple M1 Max
  (best / median, alternated with 0.17.0), `prom fmt --check examples`
  takes 7.4 / 8.7 ms against 8.5 / 10.9, `prom fmt --check selfhost`
  43.6 / 50.8 against 58.0 / 62.3, and `prom fmt -` on
  `selfhost/parser.prom` 32.7 / 36.5 against 37.0 / 40.2; other commands
  are unchanged. The binary is 1.0 MB larger (13.3 MB), as it carries the
  new module's code; the playground's module, which never formats, is
  the same size within 0.7%.

### Removed

- The dynamic IR and its engines, `PROM_ENGINE=vm-dyn` (the dynamic virtual
  machine, the default before the typed engines) and `native-dyn` (its
  native code), kept for one release after the typed engines became the
  default (PROM-157, M10 T7; spec/typed.md §6.74). The flows that ran on
  them under the W0280 rule run on the typed engines with every value
  `dyn` (above), with the same results, errors and traces. `PROM_ENGINE=vm-dyn`
  and `native-dyn` are refused, as `tree` is, with exit code 2 and a line
  naming the engines there are (`native`, `vm`), by every command and by
  the executables `prom build` makes; `PROM_BUILD_DYN=1`, which made
  `prom build` compile the dynamic IR, is refused by `prom build`;
  `PROM_IR_DUMP` prints nothing (`PROM_TIR_DUMP` prints the IR that runs);
  the playground's `set_engine("vm-dyn")` gives `false`. `prom-stage0`, on a
  building machine that is not 64-bit little-endian (none builds prom),
  runs the seed on the typed virtual machine instead of the dynamic one.
  The tests that compared the engines with the dynamic virtual machine
  compare `native` and `vm` with each other, with every flow run with
  every value `dyn`, and with the outputs kept. 7,107 lines of Rust fewer
  (the dynamic IR, its virtual machine and native code); `prom` is 397 KB
  smaller (10.77 MB stripped for aarch64-apple-darwin) and the browser
  playground's module 6.0% (5.5% with brotli). Programs whose flows all
  run typed are as fast as before; a program that runs flows with every
  value `dyn` pays about 0.3 ms more to start them, and a call of one
  costs about twice what it did on the dynamic virtual machine (spec/typed.md
  §6.74).

- The tree interpreter (`PROM_ENGINE=tree`, or `PROM_INTERP=tree`), the
  engine that walked the syntax tree and was kept only to compare the
  others with (PROM-154, M10 T5; spec/typed.md §6.72): the first step of
  moving lowering into prom, so that the Rust syntax tree can go.
  `PROM_ENGINE=tree` and `PROM_INTERP=tree` are refused, with exit code 2
  and a line naming the engines there are (`native`, `vm`, `vm-dyn`,
  `native-dyn`), by every command and by the executables `prom build`
  makes; the playground's `set_engine("tree")` gives `false`. The other
  engines print the same, byte for byte, and are as fast as before; the
  tests that compared five engines compare the four left, the dynamic
  virtual machine the reference. 1,634 lines of Rust fewer
  (`src/runtime/code.rs` and the half of `src/runtime.rs` that ran its
  code); `prom` is 66 KB smaller (11.02 MB stripped for
  aarch64-apple-darwin) and the browser playground's module 1.9%
  (1.3% with brotli).

## [0.17.0] - 2026-12-24

M9 is done: prom reads its programs only with the front end written in
prom. The Rust lexer, parser and checker are deleted (8,825 lines of
Rust), and `--rust-frontend` and `--selfhost=compare` are now refused.
Every command, `prom fmt` included, reads, checks and formats with the
lexer, parser and checker of `selfhost/`, with the same output, and even
building prom no longer needs a Rust front end: the selfhost programs are
compiled by themselves, starting from a seed kept in the repository. The
browser playground runs the same front end, on the typed VM, after a fix
to the typed VM in WebAssembly (pointers and texts were laid out wrong
there, so the playground could give wrong answers); its first Check is
about six times faster (about 40 ms instead of 215 in Node) and its module
is 12% smaller (2.9 MB). `prom fmt --check selfhost/` takes about 54 ms
where 0.16.0 took 102. On Apple M1 Max, alternated with 0.16.0 in the same
minutes (best / median): `prom check examples/shop` takes 5.0 / 5.6 ms,
against 4.8 / 5.5 ms, and `prom check --no-cache selfhost` 23.7 / 24.5 ms,
against 23.6 / 24.3 ms: the same within the noise. Program runs are within
1% of 0.16.0 on `native` and `vm`, the default engines, but for `tables`
on `native`, 2% slower. A few rows of the other engines are slower and
stayed slower when alternated: `fib` on `tree` +6%, `tables` on
`native-dyn` +4%, `loops` on `vm-dyn` +4%, `descend` on `tree` +2%; their
cause is not known yet. The recorded run
(`bench/results/0.17.0-darwin-arm64.json`, load average 8 to 10) puts
`scan` on `native` 10% and `startup` on `native` 5% slower and the
selfhost check 4% slower, but alternated runs put them within 1% of
0.16.0 (`startup` 3% faster): the machine was busy. The binary is 0.4 MB
smaller (12.2 MB).

### Fixed

- The typed VM gave wrong answers, or crashed, in the browser playground
  (PROM-143; spec/typed.md §3.1). WebAssembly has 4-byte pointers, and the
  typed VM's values are laid out in 8-byte words: pointers were written as
  4 bytes and read back as 8, with whatever the other 4 held, and a text
  took 20 bytes where its layout gave it 24. So in the playground (the
  typed VM is its default engine) a lookup of a key a table of texts does
  not have could give an empty text instead of `missing`
  (`capitals["peru"] otherwise "unknown"` gave `""`), `sorted` on a list
  of texts gave wrong texts or stopped with "memory access out of
  bounds", and the front end written in prom, run on the typed VM there,
  found false problems (E0207 for every option of `answer is one of`).
  Pointers are now written as whole words with their high half zero, a
  text is 24 bytes on every target, and the lengths of lists are 8-byte
  words. Native builds are unchanged. A new CI job (`scripts/wasm-vm.sh`)
  runs the offline tests of every project, the bench programs and the
  selfhost lexer and parser on the typed VM built for WebAssembly and
  natively, and fails if they print anything different.

### Changed

- The browser playground's first Check is about six times faster (PROM-145;
  spec/typed.md §6.63): the typed program of the front end written in prom
  is now made when the playground is built, as it is for `prom`, and linked
  into the module, instead of being lowered in the browser the first time a
  program is checked or colored. In Node the first Check of a short program
  takes about 40 ms instead of 215 (in Chrome about 10 instead of 130), and
  the first coloring when the page opens about 2 ms instead of 125 in
  Chrome; later Checks take as long as before. The module is also smaller:
  2.9 MB instead of 3.1 (811 KB instead of 921 compressed with brotli), as
  it no longer carries the selfhost programs' trees and types. Everything
  the playground shows is unchanged.

- `prom fmt` reads, rewrites and types programs with the front end written
  in prom only (PROM-144, M9 T61; spec/typed.md §6.61): the prom parser
  has a lenient reading (`parser.lenient_read_of`) that takes a `run`
  inside a larger value as prom did before 0.16, so fmt can move it to a
  line of its own, and fmt takes its tokens from the prom lexer. Its output
  is the same, byte for byte (tested on every `.prom` file of the
  repository and of v0.9.0, v0.12.0 and v0.15.0, on stdin, by file and by
  folder). fmt now reads each file once, on several threads, and two slow
  steps that had nothing to do with the front end are gone: `prom fmt
  --check selfhost/` takes about 54 ms where it took 114 (PROM-140, in
  part). With `PROM_NO_RUST_FRONTEND` set, reaching the Rust lexer, parser
  or checker stopped the process (tests used it) until PROM-123 deleted
  them (see Removed).
- `prom tokens` and `prom ast` print what the lexer and parser written in
  prom read (PROM-142, M9 T60; spec/typed.md §6.60), the same bytes as
  before on every `.prom` file of the repository: what the Rust ones printed
  is kept in `tests/fixtures/golden/` and tested against
  (`tests/golden.rs`). A build without the `native` feature now reads and
  checks with the front end written in prom too, on the typed virtual
  machine (whatever `PROM_ENGINE` says); `prom check examples/shop` there
  takes about 9 ms where the Rust front end took 4. A file read by the
  library (`project::load`, `from_memory`) is read by the prom parser, and a
  project nothing else typed is lowered with the prom checker's types; the
  selfhost programs made from their trees are lowered with the types built
  into prom with them; an executable `prom build` makes never parses or
  checks at start. Where the prom checker's types cannot be read (never, but
  for a bug), the process now stops rather than taking the Rust checker's.
  The tests that took the Rust front end as the reference compare with what
  it gave, kept in `tests/fixtures/golden/`. A text that runs on past a `\`
  at the end of its line (an error) now ends where the lexer ends it in the
  prom parser's tree too.
  The documents of a project are now in the order of their paths, so
  `prom check`'s note on two documents of one name (E0206) names them in
  the same order on every machine, not the order the file system lists
  them.
- The browser playground runs the front end written in prom on the typed
  VM, no longer the dynamic one (PROM-143; spec/typed.md §6.59): with the
  fix above it gives the same diagnostics and colors on all 161 `.prom`
  files of the repository. Each Check after the first takes about half
  the time, and coloring a long file no longer takes more than linear time
  (`selfhost/values.prom`, 92 KB: about 20 ms instead of 300 to 1,000 in
  Node). The first Check, which prepares the prom checker, takes longer
  (about 250 ms instead of 70 in Node). Programs too deeply nested for the
  checker are still those `prom check` finds too deep (198 nested `if`
  blocks).

- The browser playground reads, checks and colors programs with the front
  end written in prom, as `prom` does (PROM-141, M9 T59; spec/typed.md
  §6.59). Check, Test, Run and the editor's colors no longer use the Rust
  lexer, parser or checker, which now stop the playground if they are ever
  reached. Its diagnostics are those of `prom check`, in the same order (on
  five of 150 programs compared, two problems at the same place used to
  come the other way round); everything else it shows is unchanged.
  Programs nested too deeply for the checker (about 200 blocks) get the
  error `prom check` gives. The module carries the selfhost programs' trees
  and types and grows from 1.6 to 3.0 MB (660 to 1,167 KB compressed with
  gzip); the first check takes about 60 ms while it loads them, each one
  after that 1 to 3 ms.

- Building prom no longer uses the Rust lexer, parser or checker (PROM-138,
  M9 T57; spec/typed.md §6.57). The selfhost programs are compiled by
  themselves: `build.rs` starts from a seed kept in the repository
  (`stage0/seed/selfhost.seed`, 1.5 MB: the trees and the prom checker's
  types of the selfhost sources as an earlier build read them), runs it on
  the typed VM over the selfhost sources as they are now, and links what
  that reads. The trees, typed program and machine code linked into prom
  are the same bytes as before, so nothing prom does changes. The build
  script stops if the Rust front end is reached. `scripts/refresh-seed.sh`
  checks the fixed point (the programs built from the seed, used as a seed
  again, read the sources the same, byte for byte; CI runs it, and every
  `cargo test` checks it on the machine code of its target) and refreshes
  the seed. The build script takes about 0.7 s more in a release build and
  1 s more in a debug one.

- The front end written in prom no longer runs the Rust checker (PROM-136,
  M9 T56; spec/typed.md §6.56). The types the engines lower with (the
  type of each value, each `ask`'s answer, each flow's inputs and result,
  the fields of each record type) come from the checker written in prom,
  which writes them down while it checks, in the order the Rust checker
  worked them out, so the table of types is the same, id for id, and so is
  the code made with it. The check gives them only when the command may
  lower the program (`run`, `serve`, `replay`, `build`, and `test` when
  there is a test) and the typed program is not in the project's cache;
  `prom check` never pays for them. Where types are needed this is faster
  (on the 7,300 lines of `selfhost/` as a project, a run on `vm-dyn` 30.4
  → 27.9 ms, with an empty cache 1.6 to 4.3 ms less at best on every
  engine); elsewhere nothing changes. `--selfhost=compare` on `run`,
  `test`, `replay`, `serve` and `build` now also compares the types of both
  checkers and the IR and TIR made with each; over every program of the
  repository they were the same (`--selfhost=compare` went with the Rust
  front end: see Removed). The binary is 180 KB larger; no format of the
  cache changed.
- `prom fmt` and the executables `prom build` makes no longer run the Rust
  checker (PROM-139, M9 T58; spec/typed.md §6.58). `prom fmt` tells a list
  from text (`part`, `l[i]`) with the types of the checker written in prom,
  worked out only when a file needs them; its output is the same, byte
  for byte, on every example, fixture and `selfhost/`. `prom fmt -` now has
  those types too, so `part` and `l[i]` on a list are rewritten on stdin
  as they are in a project (it wrote `characters` before). An executable
  made by `prom build` carries what the front end written in prom made of
  its project (the trees, the flows each flow runs and the types), so it
  neither parses nor checks at start, and `--estimate` there follows the
  prom checker's calls; a start is the same or faster (5 ms less on the
  7,300 lines of `selfhost/`). The binaries without the selfhost programs'
  machine code, the browser playground, `prom tokens` and `prom ast`
  followed (PROM-141, PROM-142, above).

### Removed

- The Rust lexer, parser and checker (PROM-123, M9 T62; spec/typed.md
  §6.62), which M9 set out to replace: every command reads, checks,
  formats and prints programs with the front end written in prom alone,
  as it has by default since 0.16, with the same output. `--rust-frontend`
  and `--selfhost=compare` are refused, with exit code 2 and a line saying
  why, by every command that took them; `--selfhost` is still taken and
  does nothing; `PROM_FRONTEND` and the editor server's `"selfhost"`
  setting are ignored. 8,825 lines of Rust fewer, and a binary 0.6 MB
  smaller (12.2 MB on Apple silicon); timings are unchanged. The tests
  that compared the front end written in prom with the Rust one compare it
  with what the Rust one gave, kept in `tests/fixtures/golden/` (new:
  `prom check`, `run`, `test`, `replay` and `build` outputs, `prom fmt` on
  every `.prom` file, the editor server's answers, the server's listing).
  For users of the `prom` crate: the modules `lexer`, `parser` and `check`
  are gone, `fmt::format_target`, `format_text` and `format_text_typed`
  take no front end, `check_json` keeps only `write_document`, `sort` and
  `diagnostic_json`, `lsp::run` takes no arguments, and `lsp::analyze` and
  `analyze_cached` are gone (`lsp::analyze_selfhost` does their work).

## [0.16.0] - 2026-12-19

Programs read more like English: built-ins are written as phrases
(`count of x`, `t split by ","`, `x otherwise d`), and fields, items,
lists and comparisons can be written in words (`vendor of invoice`,
`item 2 of lines`, `a is more than b`). The old calls still work, with
a warning, and `prom fmt` rewrites old code into the new forms. When a
run stops with an error, the message now names what the program wrote
(`` `a mod b`: can't divide by zero ``), not prom's internal name for it.
The front end written in prom is now linked into `prom` when it is
built and is the default for every command that reads a program. The
Rust front end stays for this one release as a fallback:
`--rust-frontend`, or `PROM_FRONTEND=rust`. On Apple M1 Max, alternated
with 0.15.0 in the same minutes (best / median): `prom check
examples/shop` takes 5.2 / 5.7 ms, against 4.3 / 4.7 ms in 0.15.0 with
its Rust front end and 10.5 / 11.1 ms with its prom one (`--selfhost`);
`--rust-frontend` still takes 4.4 / 4.7 ms. `prom check --selfhost
--no-cache selfhost` takes 23.3 ms, down from 28.3 ms, and the same on
every engine (65.0 ms on `vm` before), since the front end always runs
as machine code. `scripts/bench.py`'s `startup` is 0.2 to 0.5 ms slower
on every engine (best of the alternated runs: 5.4 ms on `native`, 5.3
in 0.15.0), the cost of the prom front end. The `vm` engine is faster: `descend` -31%, `records` -21%,
`loops` -12%, `collatz` -6%. On `native` every program is within 3% of
0.15.0, and `text` is 3% faster. A few rows are slower and stayed slower
when alternated with 0.15.0: on `vm`, `tables` +5%, `names` +3% and
`text` +2%; on `vm-dyn`, `loops` +7%. The machine was busy during the
recorded run (`bench/results/0.16.0-darwin-arm64.json`, load average 8
to 12). Rust's own programs measured 4 to 9% slower there than in
0.15.0's run, so the other rows that look slower in that file are the
machine. Alternated runs put them within 3% of 0.15.0. The binary is
3.0 MB larger (12.5 MB). The cache's formats changed, so caches are
written again once.

### Added

- Built-ins are written as phrases (PROM-113, spec/core.md §5.8):
  `count of x`, `sum of amount in lines`, `x otherwise d`, `n as text`,
  `t starts with p`, `t split by ","`, `l joined with ", "`, `t trimmed`,
  `l sorted by total`, `characters 2 to 4 of t`, `items 1 to 3 of l`,
  `c is a letter`, `a div b`, `a mod b`, `read file p`, and the others in
  the table of §5.8. `of` takes one value, and reads from the right
  (`count of keys of t`); phrases after a value hold on tighter than
  `+ - * /`; `starts with`, `contains` and `is a letter` sit with the
  comparisons; `otherwise` is lowest, just above `and` and `or`.
  Parentheses only group. No word became reserved: each phrase word is
  still a name where the rest of its phrase does not follow. Each phrase
  is the call of its built-in, so nothing runs differently and the IR is
  the same. Both front ends read them alike (`--selfhost=compare`).
- `prom fmt [file-or-folder] [--check]` rewrites old calls of built-ins
  as phrases and moves a `run` inside a larger value to a `set` line of
  its own, keeping comments and layout; it says which lines it left for a
  person (spec/core.md §10). `prom fmt -` works on stdin. selfhost/,
  examples/, the benchmarks, the fixtures and the spec were rewritten
  with it.
- Fields, items, lists and comparisons in words (PROM-114, spec/core.md
  §5.8): `vendor of invoice` (`invoice.vendor`), `name of customer of
  order`, `item 2 of lines` (`lines[2]`), `item (count of l) of l`,
  `set colors to "red", "green" and "blue"` as the whole value of a line
  (`["red", "green", "blue"]`), `an empty list` (`[]`), and `a is more
  than b`, `is less than`, `is at least`, `is at most` (`> < >= <=`).
  The symbols still work, as the advanced form, with no warning. A word
  form is the same node of the tree as its symbol, so nothing runs
  differently. A built-in phrase word wins over a field of the same name
  (`lines of x` is always the built-in); the checker's message says to
  write `x.lines` for the field. Tables keep `t["k"]`. Both front ends
  read the new forms alike (`--selfhost=compare`).
- `prom fmt` writes the symbols in words, and names the result of a
  `run` it moves out after the flow's noun (`set total to run total_of`,
  not `set total_of to run total_of`); a `run` on the right of `and` in
  an `if` with no `else` goes into an `if` of its own instead of a
  yes/no name. selfhost/, examples/, the benchmarks, the fixtures and the
  spec were rewritten with it; examples/invoice's field `lines` is now
  `items`, since `lines of` is a phrase.

### Changed

- The front end written in prom is the default (PROM-122, M9 T55;
  spec/typed.md §6.55): `prom check`, `run`, `test`, `replay`, `serve`,
  `build` and `lsp` read and check programs with the lexer, parser and
  checker in `selfhost/`, compiled into `prom`, and run the prom parser's
  trees. The output is the same, byte for byte, problems included. The
  front end runs on its machine code linked into `prom` whatever engine
  runs the program: `PROM_ENGINE` and `--native` choose the engine of
  your program, not of prom's own front end. The Rust lexer, parser and
  checker are kept for this release as a fallback: `--rust-frontend` on
  any of those commands, `PROM_FRONTEND=rust`, or `{"selfhost": false}`
  in the editor's `initializationOptions`. `--selfhost` is still taken
  and changes nothing; `--selfhost=compare` works as before. A build of
  `prom` without that machine code (without the `native` feature, or for
  a target it is not linked for) keeps the Rust front end as its default
  for now, so that nothing gets slower there (`PROM_FRONTEND=prom` selects
  the prom one); the release binaries all have it. The browser
  playground, `prom tokens`, `prom ast` and `prom fmt` still use the Rust
  ones. A run keeps the prom parser's trees in the project's cache
  (`prom-asts`) and reads its typed program while it is checked. On an
  Apple M1 Max, warm, best / median over main, on `native` and
  `PROM_ENGINE=vm` alike: `prom check examples/shop` +0.46 / +0.49 ms
  (`vm` +0.57 / +0.48), `prom check examples/` +0.37 / +0.47, `prom run`
  +0.12 / +0.34, `prom test` +0.36 / +0.52; with an empty project cache
  +0.4 to +1.7 ms; `scripts/bench.py` `startup` 5.0 → 5.3 ms on both
  engines. The editor server checks a file of 2,000 lines in about 6 ms
  per keystroke (2 ms with the Rust front end). `PROM_NATIVE_STATS` no
  longer counts the front end's flows on commands that run flows. The
  binary is 22 KB larger.

- `run` is only ever a whole value (PROM-113, spec/core.md §5.6): in a
  larger value it is E0117, in parentheses too, and the message shows
  the rewrite (`set size to run size with ...`, then `size`). Before, a
  `run` in parentheses was allowed there. `prom fmt` moves it out.
- The checker's messages name the phrases (`` `count of` needs a list,
  text or a table ``, `` turn it into text with `n as text` ``).
- A run that stops with an error says so in plain words and names the
  phrase the program wrote, not the built-in's name inside prom
  (PROM-117, spec/errors.md "When a run stops"): `` `a mod b`: can't
  divide by zero (the number after `mod` is 0) `` (was `` `rem`: division
  by zero ``), `` `first of`: the list is empty, so it has no first item
  ``, `there is no item 4: the list has 3 items, numbered from 1 to 3`,
  `` `split by`: the separator is empty text ("") ... use `characters of
  t` ``, `` `read file "x.txt"`: ... `` (was `` `read_file("x.txt")` ``),
  `` `sorted` works on a list, but this is a whole number `` (was `` `sort`
  needs a list ``), `` `as text` works on ... `` (was `` `text_of` needs
  ... ``), and the others. Every engine (`vm`, `native`, `vm-dyn`,
  `native-dyn`, `tree`, the playground) takes the text from one place,
  `src/runtime/says.rs`; native code gets it from the kernel, never from
  text in the generated code. The checker names the phrases from the
  same table. Only the paths that fail changed: no change of speed.
- The selfhost programs are compiled when prom is built and linked into
  the binary (PROM-116, spec/typed.md §6.50): their typed program and, for
  `native`, their machine code, made by `build.rs` with the sources of
  `src/` (`stage0/`). `prom check --selfhost` reads nothing from the user's
  cache for them and verifies and compiles nothing: on `examples/shop`
  (M1 Max, best of 31) 11.4 → 7.6 ms warm (the Rust front end 4.1), the
  first command with an empty user cache 139 → 7.0 ms, `vm` 12.2 → 10.8
  ms. The binary is 2.0 MB larger (12.0 MB) and a clean release build
  12 s longer (86 → 99 s). On a target that is not 64-bit little-endian,
  without `native`, or with debug assertions set otherwise than the build
  script's, a build warning says what is not linked and prom makes it
  when it first runs, as before; `PROM_SELFHOST_LINKED=0` does the same.
- `prom check --selfhost` starts with less work and fewer waits
  (PROM-118, M9 T51; spec/typed.md §6.51). Machine code runs kernel
  functions, table sets and new tables without the flow's TIR, so a
  check of `examples/shop` decodes the TIR of 3 flows, not 30; the
  layouts are linked as made and the type table is read only when
  needed; the program is read first thing and the thread that runs the
  checker loads it (one thread fewer on `native`); the main thread
  decodes half the declarations, reads the cache's entries and lists the
  folder meanwhile. On an Apple M1 Max (load 11, alternated, best /
  median): `examples/shop` 4.79 / 5.61 → 4.03 / 4.64 ms warm (the Rust
  front end 3.13 / 3.51), 5.77 / 6.38 → 4.93 / 5.28 ms with empty caches;
  `examples/` 6.52 / 7.35 → 6.08 / 7.01 ms; `vm` not slower (8.75 → 7.61
  ms); `prom check --selfhost --no-cache selfhost` 25.4 → 24.4 ms;
  `scripts/bench.py`'s programs within 2.2%. Within 0.5 ms of the Rust
  front end is not reached (0.9 to 1.1 ms over on `examples/shop`, 1.7
  to 2.4 on `examples/`): §6.51 says what is left. The binary is 110 KB
  larger; no cache format changed.
- `prom check --selfhost` starts nearer the Rust front end (PROM-119, M9
  T52; spec/typed.md §6.52). What machine code needs of each flow's TIR
  (its inputs, texts, lists, unwinds, `switch` tables, the bytes of a
  frame to zero and the instructions it runs through the kernel) is
  linked apart from the TIR, so a check decodes no flow's TIR; only the
  declarations of the checker and the parser are decoded at start, the
  others when first read; the cache's entries are loaded as they are
  read, with no threads started for them; the folder is walked once; the
  program's entries are read without touching its TIR's pages, and each
  flow takes 296 bytes, not 1,152. On an Apple M1 Max (load 9,
  alternated, best / median): `examples/shop` warm 5.15 / 5.88 → 5.04 /
  5.68 ms (150 rounds; the Rust front end 4.34 / 4.94), with empty caches
  6.18 / 7.01 → 6.00 / 6.81; `examples/` warm 7.05 / 8.14 → 6.62 / 7.12
  (the Rust front end 5.27 to 5.37 / 6.08 to 6.14), with empty caches
  10.90 / 11.85 → 10.45 / 11.57; `vm` not slower; `prom check --selfhost
  --no-cache selfhost` 26.8 → 23.9 ms; `scripts/bench.py`'s programs
  within noise. Within 0.5 ms of the Rust front end is still not reached
  (0.65 to 0.80 ms over on `examples/shop`, 1.0 to 1.4 on `examples/`):
  §6.52 says what is left. The binary is
  139 KB larger; no cache format changed.
- `prom check --selfhost` starts nearer the Rust front end again
  (PROM-120, M9 T53; spec/typed.md §6.53). No declarations are decoded:
  the flow a check runs and the record it is given are found by name in
  the image linked into prom; the texts among the machine code's
  constants are those of the binary, not copied, and made in one block,
  as are the pools; the layouts' field names are those of the binary;
  each flow's registers are used where they are in the binary; the typed
  cache entries of a project's files are also kept in one entry
  (`selfhost-typeds`, as `asts` is for the Rust parser), written by the
  check after the one that wrote each file's, and loaded on two threads.
  On an Apple M1 Max (load 9, alternated, best / median): `examples/shop`
  warm 4.90 / 5.61 → 4.86 / 5.51 ms (150 rounds; the Rust front end 4.25
  / 4.86), with empty caches 6.03 / 6.88 → 5.85 / 6.53; `examples/` warm
  6.18 / 6.93 → 6.06 / 6.80 (the Rust front end 5.19 to 5.24 / 5.77 to
  5.85); from `main` to its end 0.82 → 0.70 ms on `examples/shop`, 2.07 →
  1.96 on `examples/`; 0.5 MB less memory touched. Within 0.5 ms of the
  Rust front end is still not reached (0.59 ms over on `examples/shop`,
  0.87 to 0.95 on `examples/`): §6.53 says what is left. The image's
  format is 4; the binary is 165 KB larger; no format of the existing
  cache entries changed.
- `prom check --selfhost` reads the project's typed entry while the
  project is read, and the prom checker does less where nothing is
  reported (PROM-121, M9 T54; spec/typed.md §6.54). The typed entry of a
  whole project is now found by the target checked (`selfhost-project`,
  which replaces `selfhost-typeds`) and holds the texts it was written
  for: the checker's thread reads it, and loads its modules, as soon as
  the root and target are found, before any file is read; what was
  loaded is used only when the modules' texts are those it was written
  for, in order, and the entry is now kept for a project of one module
  too. The prom checker works out how a choice is shown, and where a
  test's name and a `pretend`'s question are, only for the problems that
  print them; `decomposed` of an ASCII text no longer goes through
  `Value`s; the table of flows by place is hashed with a cheap hash, not
  SipHash. On an Apple M1 Max (load 13 to 15, alternated, best /
  median): `examples/` warm 6.11 / 6.78 → 5.75 / 6.43 ms (300 rounds; the
  Rust front end 5.14 / 5.68), with empty caches 6.33 / 6.86 → 6.05 /
  6.68; `examples/shop` the same as before within the noise; the run of
  `examples/` in one process 0.73 → 0.68 ms; `prom check --selfhost
  --no-cache selfhost` 24.3 → 23.5 ms. Within 0.5 ms of the Rust front
  end is still not reached (`examples/` 0.47 to 0.69 ms over at best,
  0.52 to 0.91 at the median; `examples/shop` 0.42 to 0.61 and 0.58 to
  0.88): §6.54 says what is left. The binary is 20 KB larger; no format
  of the existing cache entries changed.
- The `vm` engine (also the browser playground's) is faster where it
  was furthest from Rust (PROM-107, M9 T46; spec/typed.md §6.46), on an
  Apple M1 Max: `descend` 171.4 → 115.0 ms (14.2x → 9.5x Rust, -33%),
  `records` 156.3 → 123.3 ms (11.8x → 9.3x, -21%), `loops` -12%,
  `collatz` -6%, `fib` -2%, the other programs and the `native` engine
  as before within the noise, the same memory. Profiled first: about 28%
  of the time went to dispatching operations, and many of them only
  moved values for the next one (constants and worked-out fields written
  to registers, then copied into records). Now:
  - a record kept in place has the fields worked out just before it
    written straight into it, and is made in the room of the record it
    is given to; constants are part of its plan;
  - a `with` of word fields writes them as words;
  - values written just before a `finish` that does not give them are
    left out;
  - more operations are joined: constants added to lists in a row, two
    sums of fields next to each other, `rem` of a sum, a copy and its
    comparison, the entry of a `repeat while`, two records in a row,
    and others;
  - integers are compared as integers when both have 53 bits or fewer,
    and the engine keeps the next operation's address.

  `descend` now runs 3.4 million operations where it ran 6.3. The
  cache's formats are unchanged.
- `-9223372036854775808` is said to be E0005 in the spec (PROM-108):
  a literal has no sign, so it is `-` applied to `9223372036854775808`,
  which is too large (E0005); the least integer is written
  `-9223372036854775807 - 1`. Both front ends already gave E0005 for it;
  spec/tokens.md §2.4, spec/ast.md and spec/errors.md now say so, and the
  fixture `tests/fixtures/errors/integer_bounds.prom` checks the Rust and
  the prom front end against each other on it.
- The prom lexer is faster on `native` as `prom lsp --selfhost` and
  `prom::selfhost::Session` run it (PROM-109, M9 T47; spec/typed.md
  §6.47), on an Apple M1 Max: its phase on `selfhost/` 6.81 → 5.42 ms
  (2.8x → 2.3x the Rust lexer, -20%), 19.2 → 16.4 ms on `vm` (-15%);
  the lexer and parser together -10% on `native`, -6% on `vm`; the
  checker, the bench programs and the largest memory as before.
  Profiled first: making its tokens `Value`s and letting them go took
  about 40% of the run, the allocator and thread-local lookups much of
  it. Now:
  - a list of records whose fields are integers, yes/no or texts is made
    `Value`s in one loop, and let go of in one, the thread's kept
    blocks of records found once for the list;
  - a thread keeps up to 8 MiB of record blocks (2 before; threads that
    ended leave at most 8 MiB in all), enough for a file's tokens;
  - `selfhost/lexer.prom` reads a name in its line loop, testing for a
    letter first.

  The 2x target is not reached: the lexer's own code is now most of
  the time. The cache's formats are unchanged.
- The prom lexer is faster again on `native` (PROM-110, M9 T48;
  spec/typed.md §6.48), on an Apple M1 Max: its phase on `selfhost/`
  5.43 → 4.79 ms (2.3x → 2.0x the Rust lexer, -12%); the lexer and
  parser together -5%, `prom check --selfhost` in one process -5%;
  `vm`, the checker, the bench programs and the largest memory as
  before (`text` and `scan` 4-5% faster on `native`). Profiled first:
  the loop that reads a name made each character a text and tested it
  as one, and read the line's start, length and data back from the
  stack each round. Now, in native code:
  - a text register only ever one character or none (`part(t, i, i)`)
    is held in one word, and `is_letter`, `is_numeric`, `is_mark`, `is`
    with a constant, `when` and its drop read that word alone;
  - an input text read a character at a time has the address of its
    bytes and its length found once where the flow starts, when it is a
    view all ASCII: a character is one comparison and one load;
  - the fields of records made `Value`s in a batch are read side by
    side.

  The cache's formats changed (`prom-cache 21`, `typed-native flow
  21`): native code compiled before is compiled again.
- `prom check --selfhost` starts sooner (PROM-112, M9 T49;
  spec/typed.md §6.49), on an Apple M1 Max, `native`:
  - the first command with an empty user cache now waits, once its
    report is written, for the selfhost programs' machine code to be
    compiled and kept whole (about 100 ms more for that command). Before,
    a command on a small project ended first, so the code was never kept
    whole and every command compiled again: from an empty cache, the 24
    commands after the first on `examples/shop` took 13 ms (median) and
    now take 10; the command after the first on `selfhost/` 33.1 → 19.3
    ms;
  - with the code whole, the kept flows are read and verified while the
    selfhost programs' trees are made, and the code is put in place
    before the run: `examples/shop` 9.59 → 9.14 ms (best of 31),
    `examples/` 10.27 → 10.10, `selfhost/` 18.14 → 17.86; `vm` and the
    programs of `scripts/bench.py` within noise.

  The target of 3 ms over the Rust front end on a small project is not
  reached (5.3 ms over it here): reading and verifying the selfhost
  program's 327 kept flows, which stays, is most of what is left. The
  cache's formats are unchanged.

### Deprecated

- The Rust lexer, parser and checker as a front end, and
  `--rust-frontend` and `PROM_FRONTEND`: kept for this release as a
  fallback, removed in the next one (spec/typed.md §6.55).
- Calls of built-ins (`count(x)`, `value_or(x, d)`, `text_of(n)`, ...)
  still work in this release, with a new warning, W0120, that names the
  phrase; they stop working in a later release. `prom fmt` rewrites
  them. `item(l, i)` is now written `item i of l`.

## [0.15.0] - 2026-12-15

Programs that build and walk large lists and records are faster on
`native`. On Apple M1 Max, measured the same way as 0.14.0
(`bench/results/0.15.0-darwin-arm64.json`): `records` 24.0 → 18.8 ms
(1.8x → 1.4x Rust), `choices` 62.2 → 49.7 ms (1.4x → 1.15x), `descend`
32.7 → 27.0 ms (2.7x → 2.3x), `scan` 41.6 → 29.8 ms, `lists` -4%,
`tables` -4%; on `vm`, `scan` -9% and `choices` -6%. Memory stays within
3% of 0.14.0 on every program. The machine was busy during this run: Rust's own
front end measured 16% slower than in 0.14.0's run, `startup` 6.8 ms
and `prom check --selfhost` 28.3 ms. Alternated runs of 0.14.0 and
0.15.0 in the same minutes found both the same (`startup` 5.1 and 5.2
ms in the median on `native`, `prom check --selfhost` 26.9 and 27.0 ms).
No program is slower than in 0.14.0 beyond the machine's noise. The
cache's formats changed, so caches are written again once.

### Changed

- `records` is faster on `native` (PROM-106, M9 T45; spec/typed.md
  §6.45): 23.5 → 18.9 ms on an Apple M1 Max, 1.8x → 1.4x Rust, with
  every other program and the `vm` engine as fast as before and the
  same memory. Profiled first: the loop runs about 8 instructions a
  cycle, so its time is its instructions, and each round compared the
  depth of flows running each other and tested, for its `add`, that the
  list is held once and has room. Now:
  - a loop that makes room in its lists before it starts, counts its
    rounds with a step of one and uses its lists only to add to them
    runs a copy whose `add`s check nothing, when a test before it finds
    every list held once with room for all its rounds (else the loop as
    it was, now laid out apart, cold);
  - a flow with flows put in place in it checks its depth once at its
    start, and runs on the typed engine where it is so deep that one of
    them would fail (there each is checked where it is, so it fails as
    before).

  The cache's formats changed (`prom-cache 20`, `typed-native flow
  20`): what earlier versions kept is made again.
- The memory that pages faulted in ahead cost is bounded (PROM-105, M9
  T44; spec/typed.md §6.44). With the pages faulted in ahead of the
  entry below (§6.43), a large list on macOS grew by a quarter of its
  room with all of it faulted in, so a list that stopped growing kept
  up to a quarter of its room in memory unused (`scan` 190 → 224 MB). Now a large list grows by
  at most 512 KB at a time (or to what it needs), and the 512 KB past its
  end are faulted in ahead while it is written: at most 1 MB of a list
  is faulted in and never used. Measured on an Apple M1 Max: the largest
  memory of every bench program within 3% of 0.14.0's (`scan` +0.5%,
  `choices` +0.6%, `descend` +2.1%, `lists` +2.7%), and the time gained
  by faulting pages in ahead kept (`descend` on `native` 26.6 → 26.3 ms,
  `scan` 30.1 → 29.3; on `vm` 94-95% of the gain). The cache's formats
  are unchanged.
- `descend` is faster on `native` (PROM-104, M9 T43; spec/typed.md
  §6.43). Profiled first: of its run, about a third was `make_cursor`
  filling two large lists, half of that page faults (each new page of
  memory found and zeroed by the kernel the first time it is written);
  in the parse, each copy of the cursor's always-empty `errors` list
  took three branches to find that its count never changes, and
  positions were compared as numbers. Now:
  - on macOS, the new pages of a large list (2 MB or more) are faulted
    in ahead on a thread of their own while the list is written, and a
    large list grows by a quarter of its room at a time (or to what it
    needs), so that few pages are faulted in that it never uses;
  - two integers compared in a branch are compared as integers first,
    and as numbers only when that does not settle it (two integers of
    2^53 or more may be the same number);
  - counts of lists and of choices with fields test first for the empty
    list and options without fields, whose counts never change.

  Measured on an Apple M1 Max (alternated runs): `descend` on `native`
  2.8x → 2.2x Rust (best of four `scripts/bench.py` rounds; -13% in
  the median, 5% fewer instructions), `scan` -20%, `choices` -12%,
  `lists` -4%; on `vm`, `scan` -9%, `choices` -5%, `descend` -4%.
  `text` is 2% slower in cycles on both engines, with the same
  instructions and native code: a hot loop of the Rust kernel's
  `integer_of` moved across a 4 KB boundary of the binary. Programs
  with large lists use up to 18% more memory (`scan` 199 →
  235 MB). The cache's formats changed (`prom-cache 19`, `typed-native
  flow 19`), so caches are written again once.

## [0.14.0] - 2026-12-08

The front end written in prom gives its results back to Rust for much
less, as `prom lsp --selfhost` runs it, and calls are cheaper on the
typed virtual machine, which the browser playground runs. On Apple M1
Max, measured the same way as 0.13.0
(`bench/results/0.14.0-darwin-arm64.json`): on `native`, the lexer phase
of `selfhost/` 14.4 → 6.9 ms (6.0x → 2.9x Rust), the parser 12.9 → 8.1
ms (3.8x → 2.4x), the checker 14.2 → 10.2 ms (3.1x → 2.2x); on `vm`, the
lexer 25.1 → 18.5 ms, the parser 28.0 → 23.4, the checker 22.6 → 18.6,
and `fib` 10.0x → 8.4x Rust. A process that runs the lexer again and
again no longer grows. `prom check --selfhost`, which makes no tree a
`Value`, is 25.8 → 25.0 ms on `native`. Quoted text spelled like an
answer is that answer on every engine. `choices` measured 5-7% slower
in this run, with Rust's own `choices` 3% slower; the alternated series
of each step found it within the machine's noise. No other program is
slower than in 0.13.0 beyond the machine's noise. The cache's formats
changed, so caches are written again once.

### Changed

- The prom lexer is faster as `prom::selfhost::Session` runs it (PROM-100,
  M9 T40; spec/typed.md §6.40). Profiled first: of the lexer's 14.4 ms on
  `native`, about two thirds were not the lexer but making its tokens
  `Value`s for Rust (each record's fields put in a list, sorted, then
  copied into the record, one allocation each), and every run's tokens
  stayed alive in the program's crossings, so memory grew by about 26 MB
  a run of the lexer. Now:
  - a record without extra fields is made a `Value` field by field, in
    the order of its names, straight into the record;
  - at the start of a run, what the crossings keep that nothing else
    holds any more is let go (a long `prom lsp --selfhost` session or a
    loop of reads no longer grows);
  - each thread keeps up to 2 MiB of the blocks of records it let go
    (32 blocks of each size before), and a thread that ends leaves them to
    the next one;
  - native code reads `first` and `last` of a list, `x + y` of lists one
    of which is empty, and the length of a long text, without calling the
    kernel.

  Measured on an Apple M1 Max (best of three alternated series): the
  lexer phase of `selfhost/` on `native` 14.2 → 6.9 ms (6.0x → 3.0x
  Rust), the checker -3%, `prom check --selfhost` -2% to -3%; on `vm`
  the lexer -21%. A process that runs the lexer 100 times stays at 47 MB
  (2.67 GB before). The other programs are within the machine's noise.
  The cache's formats changed, so caches are written again once.

- The prom parser is faster as `prom::selfhost::Session` runs it
  (PROM-101, M9 T41; spec/typed.md §6.41). Profiled first: of what
  `parser.read_of` took on `native`, nearly half was making its result
  `Value`s for Rust, and most of that was the tree's nodes, choices with
  fields, each made by putting its answer and fields in a list, sorting
  it and copying it into the record; then the typed tree was walked a
  second time to free it. Now:
  - a choice with fields is made a `Value` field by field, its answer
    `kind` written among its fields where its name goes, straight into
    the record;
  - what a run gives back is taken apart as it is made a `Value`: each
    block held only by the result is read, its texts moved rather than
    counted again, and freed at once, in one walk;
  - fields of integers, yes/no and texts are made without looking at
    their type, and written straight into the record's room.

  Measured on an Apple M1 Max (best of three alternated series):
  the parser phase of `selfhost/` on `native` 12.7 → 8.0 ms (3.8x →
  2.4x Rust), on `vm` 27.8 → 22.4 ms; the lexer phase -1%. The other
  programs and `prom check --selfhost`, which never makes the tree a
  `Value`, are within the machine's noise.
  No cache format changed.

- The prom checker is faster as `prom::selfhost::Session` runs it on
  files read before (PROM-103, M9 T42; spec/typed.md §6.42), as
  `prom lsp --selfhost` does. Profiled first: of the checker's run on
  `native`, 42% was making the files' trees typed from the `Value`s the
  session kept, each record's fields looked up by name in a hash map
  and marked in a list allocated for the record. Now a record's fields
  are walked beside its type's, both in the order of their names, with
  no lookup and no list; integers, yes/no and texts are written straight
  from the field.

  Measured on an Apple M1 Max (best of three alternated series): the
  checker phase of `selfhost/` on `native` 13.4 → 9.9 ms (3.0x → 2.2x
  Rust), on `vm` 22.2 → 18.5 ms. `prom check --selfhost`, which reads
  and checks in one run with no tree made a `Value`, and the other
  programs are within the machine's noise.
  No cache format changed.

- Calls are cheaper on the typed virtual machine (PROM-99, M9 T39;
  spec/typed.md §6.39). Profiled first: a `Call` ran about 110
  instructions and a `Ret` about 40, finding the callee through the
  program's flows, reading two `OnceLock`s, and keeping the caller's
  place on a separate list. Now:
  - a flow that runs itself keeps its operations, frame size and bytes to
    zero, with nothing to look up (`CallOwn`);
  - the caller's place is written just before the callee's frame, and a
    `Ret` reads it from its own frame; the separate list is gone;
  - a `Ret` copies its value first, and a call's plan holds its callee's
    address.

  Measured on an Apple M1 Max (best of three alternated series, `vm`):
  `fib` -17% (10.2x → 8.5x Rust; 2.44 → 2.07 billion instructions), two
  flows running each other -11%, `descend` -2%, `records` -2%, the
  selfhost check -1%; the rest within 1.7%. In the playground's
  WebAssembly (Node): `fib` -24%, two flows running each other -15%,
  `descend` -2%, `records` +3%, the rest within 1%. `native` is
  unchanged. No cached format changed.

### Fixed

- Quoted text spelled like an answer, where a value of a choice without
  fields is wanted, is that answer on every engine (PROM-102; spec/core.md
  §4.2). `paint { tint: "green" }` with `tint: colour` passed the checker
  and ran on `tree` and `vm-dyn`, but stopped on `vm` and `native` (the
  default) with `expected an answer, got text`; the same for a copy made
  with `with`, items of a list, `add`, values given to a flow, `finish
  with`, `set`, `value_or` and fields of an option. Now the typed engines
  make it the answer, and the dynamic ones (`tree`, `vm-dyn`,
  `native-dyn`) do too, where before they kept a text that showed in
  quotes in a failed test's result.
- Quoted text that is not spelled like an answer, where a value of a
  choice is wanted, is E0261 (`` `"purple"` is not one of the answers
  (colour) ``), as in `when`; it was E0250. A text that is not written
  out (a variable, `"gr" + "een"`) is still E0250, now with a note that
  only quoted text spelled like an answer is that answer. The prom
  checker (`selfhost/`) gives the same.
- The cache's formats changed (`prom-cache 18`, `typed-native flow 18`),
  so caches are written again once.

## [0.13.0] - 2026-12-07

The typed virtual machine, which the browser playground runs, is much
faster again, and native code passes and keeps records more cheaply. On
Apple M1 Max, measured the same way as 0.12.0
(`bench/results/0.13.0-darwin-arm64.json`): on `vm`, collatz 14.3x →
7.9x Rust, records 34.4x → 10.7x, fib 13.5x → 10.0x, descend 22.1x →
15.1x, choices 8.8x → 5.3x, text 5.6x → 3.8x, lists 4.1x → 2.5x; on
`native`, descend 3.2x → 2.7x, records 2.2x → 1.7x, scan 0.8x → 0.6x,
and the selfhost check 27.3 → 25.8 ms. Rust's `records` was slow in that
run (14.9 ms; usually 13.1), so its two ratios read low: against the
usual time, `records` is about 12x on `vm` and 1.8x on `native`. No
program is slower than in 0.12.0 beyond the machine's noise. The cache's formats changed, so caches
are written again once.

### Changed

- The typed virtual machine no longer waits on its branches (PROM-98, M9
  T38; spec/typed.md §6.38). Profiled first: each branch operation chose
  its next place as a value, so the next operation, and every frame word
  it read, waited for the test even when the processor guessed it right.
  Branch operations are now real branches, with the unlikely side kept
  out of the way. Also:
  - a branch whose two ways each set one integer and then go on the same
    way computes both values and keeps one, without a branch
    (`collatz`'s `if x is even`);
  - a call finds its callee's first operation, and a return its
    caller's, without a chain of loads;
  - `a + b` appends to `a` in place when `a` is not used again;
  - `part(t, i, i)` of an ASCII text and a switch on a text of up to 14
    bytes are read where the text is, without a call.

  Measured on an Apple M1 Max (a busy shared machine, best of three
  alternated series, `vm`): `collatz` -45% (14.3x → 7.9x Rust), `records`
  -36%, `choices` -35%, `text` and `scan` -31%, `lists` -29%, `fib` -26%,
  `descend` -11%, `names` -9%, `loops` -7%. In the playground's
  WebAssembly (Node): `records` -37%, `collatz` -33%, `text` -32%,
  `choices` -24%, `fib` -19%, `scan` -18%, `lists` -11%, the rest within
  2%. `native` is unchanged. No cached format changed.
- The typed virtual machine joins more operations (PROM-97, M9 T37;
  spec/typed.md §6.37). A range test, a loop over a list's items with its
  test, a `repeat while` on a yes/no with its count of rounds, and a
  comparison of a list's text item with a constant are each one
  operation; short blocks are joined to the block before them; copies are
  forwarded straight into the fields of a record being made, and only
  the words no copy writes are zeroed. `bench/programs/records.prom`'s
  loop went from 10 operations a round to 6. Measured (`vm`): `records`
  -45% (34x → 19x Rust), `descend` -20%, `lists` -12%, `choices` -10%,
  `scan` -6%, `text` -3%; in the playground: `records` -39%, `descend`
  -14%. No cached format changed.
- Large lists grow in place on macOS, and a run from the cache starts
  sooner (PROM-96, M9 T36; spec/typed.md §6.36). A block of 2 MB or more
  gets a mapping of its own with room after it, so a list that grows
  stays where it is, or has its pages moved rather than copied; the
  system allocator's `realloc` had moved them and touched each page
  again. `descend` touches 27% fewer pages. Other systems keep the
  allocator as before. A project's parsed files are kept in one cache
  entry instead of one per file; native code bound to the kept typed
  program is installed without computing its fingerprints again; the
  kept program is read while the project is checked; `prom run` no
  longer frees its trees and code piece by piece before it exits.
  Measured (`native`): `descend` -6% (2.8x Rust), `lists` -4% (now a
  little faster than Rust), `startup` about 0.3 ms faster, `prom check
  selfhost/` 3% faster. The cache's formats changed (`prom-cache 16`).
- Records that no value from outside can widen have no `extra` word
  (closed records; PROM-95, M9 T35; spec/typed.md §6.35). A record type
  is closed when, the whole program considered, no value made from a
  dynamic value (an input, an answer, a flow on the dynamic engine) and
  no wider record can reach it. In `selfhost/` 90 of 96 record types are
  closed. A run given a value with a field a closed type does not
  declare runs that flow on the dynamic engine, with the same result.
  Measured (`native`): `records` -17% (2.2x → 1.8x Rust), `scan` -22%
  (0.6x Rust); `vm` `scan` and `descend` -6%. The cache's formats changed
  (`prom-cache 15`).
- Native flows give their results where the caller wants them, and read
  large record inputs where they are (PROM-94, M9 T34; spec/typed.md
  §6.34). The register a flow gives back most is made in the caller's
  room for the result, so `finish with` copies nothing; records of 32
  bytes or more are passed by address and read in place when the callee
  only reads them; a text comparison is compiled with its branch; a run
  of `add`s to one list makes its room once. Measured (`native`):
  `descend` -10% (3.3x → 2.9x Rust). The cache's formats changed
  (`prom-cache 14`).

## [0.12.0] - 2026-12-06

The typed virtual machine, which the browser playground runs, is faster
on every bench program, and native code moved closer to Rust where it was
furthest away. On Apple M1 Max, measured the same way as 0.11.0
(`bench/results/0.12.0-darwin-arm64.json`): on `vm`, collatz 21.6x →
14.3x Rust, descend 28.6x → 22.1x, records 38.8x → 34.4x, loops 4.5x →
3.9x; on `native`, descend 3.8x → 3.2x, records 2.4x → 2.2x, collatz 1.6x
→ 1.5x, choices 66.8 → 58.2 ms; no program is slower than in 0.11.0
beyond the machine's noise.
`.prom-cache/` now cleans itself: each prom build writes into its own
folder, other builds' folders and old entries are removed, and a project's
cache stays under 100 MB by default (`PROM_CACHE_LIMIT`). `prom cache
size` and `prom cache clear` show and empty it. The cache format changed,
so caches are written again once and the old ones are removed.

### Added

- `.prom-cache/` cleans itself and stays small (PROM-91; spec/core.md
  §10, the parse cache). Each build of prom keeps its entries in a
  folder of its own (`.prom-cache/v<version>-<hash>/<kind>/`). After a
  command that wrote to the cache, at most once an hour (and on a new
  build's first write) or when the cache goes over its size limit, a
  sweep removes other builds' folders
  unused for an hour, the folders of the layout before, files left half
  written, and, over the limit, the entries used least recently. The
  limit is 100 MB per project by default; `PROM_CACHE_LIMIT` sets
  another (`500MB`, `2GB`, `none`). A run that only reads the cache does
  no more work than before. `.prom-cache/answers/` is never swept. The
  user's cache (the selfhost programs' code) is kept the same way: on
  the machine this was made on it had grown to 660 MB over many builds,
  and the first sweep left 3 MB. The first sweep of a cache in the
  layout before removes it whole, which can take a few seconds once.
- `prom cache size [folder]` shows what the cache holds by kind, other
  builds, the saved answers and the limit; `prom cache clear [folder]`
  deletes everything but the saved answers (`--all`: those too).
  `prom cache clear-answers` is unchanged.

### Changed

- Native code is faster in loops (PROM-93, M9 T33; spec/typed.md
  §6.33). `bench/programs/records.prom` was profiled first. Its loop was
  bound by how fast the core takes in instructions. Each record moved
  wrote three values to memory and read them back, only because the
  failure paths of its overflow checks called the kernel while those
  values were still needed. Native code now writes what a failing check
  must clean up to the frame before it reports the failure. That keeps
  the loop's values in registers. Native code also now:
  - tests a range such as `x < 0 or x > 10000` with one comparison;
  - lays out a loop's body right after its test, so that a round takes
    one jump, not two;
  - moves the slow path of `add ... to`, and the code for fields a
    record's type does not declare, out of the way.

  Overflow checks are unchanged. Measured on an Apple M1 Max (a busy
  shared machine; best of three alternated series):
  - `records` on `native` is 11% faster (2.4x → 2.2x Rust; 12% fewer
    cycles);
  - `collatz` is 8% faster, `choices` 5% and `descend` 4%;
  - the other programs are the same;
  - on `vm`, whose code did not change, `collatz` is 2-3% slower
    because of where the binary's code falls.

  The cache's formats changed (`prom-cache 13`); entries written by
  earlier versions are misses.
- Records of up to 80 bytes of fields, texts among them, are kept in place
  instead of in a block of their own (64 bytes before; PROM-90, M9 T32;
  spec/typed.md §6.32). A recursive descent's result, such as
  `bench/typed/kernels.prom`'s `parsed` (a yes/no, a position with a list
  of errors, and a node with a text), is no longer made and freed on
  every call. Earlier tries at this limit were slower; profiling found
  why: in native code a record was written as a word then a byte over it
  and copied at once, and the copy's load waited for the byte's store.
  Native code now puts such a word together in a register and stores it
  once, and makes a record that a flow gives back right away where the
  caller asked for it; the typed virtual machine reads a field of a field
  in one copy and drops records field by field without its general path.
  Measured (Apple M1 Max, a busy shared machine, best of three
  alternated series): `descend` 13% faster on `native` (3.8x → 3.3x Rust)
  and 9% on `vm`; the other programs the same, except on `vm`, where
  `text` is 2-3% slower and `fib` about 1% slower although their
  operations did not change (where the binary's code falls), and
  `startup` about 0.1 ms slower. Short texts are left as they are: they
  are already kept in the value and compared inline, and what they cost
  in `descend` is their 24 bytes in memory. The cache's formats changed
  (`prom-cache 12`); entries written by earlier versions are misses.
- The typed virtual machine (`vm`, what the browser playground runs) is
  faster again (PROM-88, M9 T30; spec/typed.md §6.30). Profiled first:
  most of each run is the loop's dispatch and the work inside operations
  that pass values through memory, not the number of operations. Each
  operation now reads its operands where it uses them (the loop's head
  is half as long); copies of 16-64 bytes and zeroing are a few register
  moves, not a loop or a call; records made with `with` or written out
  are made right in the list they are added to; `rem` by a power of two
  and its branch, `3 * x + 1`, a `repeat while`'s count of rounds and the
  branch back to it, and a field of a record copied out of a block are
  each one operation; a switch on a constant choice is a jump; and each
  flow with `deep` checks has a second copy of its code without them for
  frames that cannot fail them. Small text helpers are inlined in the
  playground's WebAssembly, which is built for size. Measured on the
  bench programs (Apple M1 Max, a busy shared machine, best of three
  alternated series, `vm`): `collatz` -35% (22.5x → 14.6x Rust),
  `descend` -20%, `loops` -17%, `records` -16%, `fib` -13%, `choices`
  -10%, `scan` -8%, `text` and `tables` -7%, `lists` -5%, `names` -4%;
  in the playground's WebAssembly (Node) every bench program is 9-42%
  faster (`text` -42%, `scan` -30%, `descend` -26%), for a file 0.5%
  larger compressed. `native` is unchanged. No cached format changed.

### Fixed

- `prom build` removes its folder in the system's temporary folder
  (`prom-build-<pid>`, the object file it links) on every way out; it
  was left behind when the object file could not be written.
- Internal: `cargo test --workspace` no longer leaves folders in the
  system's temporary folder (PROM-92). Every test's scratch folder is
  removed when the test ends, failed or not (`tests/common/temp.rs`;
  `PROM_KEEP_TEST_DIRS=1` keeps them); before, each run left 146
  `prom-*` folders, and one machine had gathered 31,000 of them (9 GB).
  `scripts/temp-check.sh` runs the tests with an empty temporary folder
  of their own and fails if anything of prom's is left in it; CI runs
  it.

## [0.11.0] - 2026-12-06

Typed native code got closer to Rust on the programs that were furthest
from it, and a run starts sooner. On Apple M1 Max, measured the same way
as 0.10.0 (`bench/results/0.11.0-darwin-arm64.json`): records 3.3x → 2.4x
Rust, choices 1.8x → 1.4x, descend 4.1x → 3.8x, startup 2.0x → 1.5x
(7.0 → 5.3 ms), and lists now matches Rust (1.0x); tables (0.9x) and scan
(0.8x) stay faster than Rust; no program is slower than in 0.10.0 beyond
the machine's noise.
Choices whose options hold only integers, numbers and yes/no are kept in
place, without a block per value; a loop that fills a list makes room
first; hot loops are aligned in memory on aarch64; and constants and the
frame's address no longer hold registers that a loop's values need. The
cache format is `prom-cache 11`, so caches are written again once.

### Changed

- Native code no longer holds the frame's address, or a constant used
  after a call, in a register for a whole flow (PROM-87, M9 T29;
  spec/typed.md §6.29). Found first from each flow's code (the new
  `PROM_NATIVE_CLIF=<folder>` writes each flow's CLIF and its machine
  code with registers allocated): the address of a flow's frame was one
  value, held from the entry to the end, and `tables`' second loop kept
  its total in the frame since T28. Flows with loops are now optimized by
  Cranelift first, then each address in the frame given to a call is made
  right before it from the stack pointer, and each constant is made in
  the block that uses it after the last call before the use; the
  function is then compiled without optimizing again, which would merge
  them back. This replaces T28's pass for the cold paths, and the
  context's word that is always 0 is gone. Measured on the bench programs
  (Apple M1 Max, a busy shared machine, best of three alternated series,
  `native`): `tables` 247.1 → 242.8 ms, back to its time before T28;
  `lists`, `records` and `collatz` keep their times; the other programs
  are the same within the noise; the selfhost front end's code reads and
  writes the stack 13% less. The cache formats changed (`prom-cache 11`):
  earlier entries are misses.
- The cold paths of native code (failures, unwinds) now make their own
  constants (PROM-86, M9 T28; spec/typed.md §6.28). Found first from each
  flow's code: Cranelift merges equal constants across a flow and places
  the one a loop uses before that loop, so the 0 every loop's failure
  paths passed to the kernel was held in a register calls keep from the
  first loop to the end, and `lists`' last loop kept its sum in the frame
  since T26. Each constant a cold block stores, passes or jumps with is
  now made in that block from a word of the context that is always 0.
  Measured on `scripts/bench.py` (Apple M1 Max, a busy shared machine,
  best of three alternated series, `native`): `lists` 60.7 → 54.4 ms
  (back to Rust's time), `records` 38.2 → 32.9 ms (2.7x → 2.35x Rust);
  `collatz` keeps T27's time; `tables` is 1.5-2% slower (the register
  freed went to the frame's address, and its second loop's total to the
  frame); the other programs are the same within the noise. The cache
  formats changed (`prom-cache 10`): earlier entries are misses.
- The head of each flow's hottest loop now starts a line of the cache in
  native code on aarch64 (PROM-85, M9 T27; spec/typed.md §6.27). Measured
  first: moving every flow's code by 4 bytes at a time made `collatz` 8%
  faster or slower, with the same instructions. Cranelift has no setting
  that aligns loops, so the loops are found from the branches of each
  flow's code, and padding that is never run is put before the code so
  that the head of the loop in the most loops falls on a multiple of 64
  bytes. Measured on `scripts/bench.py` (Apple M1 Max, a busy shared
  machine, best of three alternated series, `native`): `collatz` 245 →
  228 ms, back to where it was before T26; `records` keeps T26's gain;
  the other programs are the same within the noise. `lists`, 10% slower
  since T26, turned out not to be placement: its last loop keeps its
  total in the frame since T26 (a register allocator's choice), which is
  left as it is. x86_64 is unchanged. The cache formats changed
  (`prom-cache 9`): earlier entries are misses.
- Lists that loops fill are made with their room, and loops step for
  less (PROM-84, M9 T26; spec/typed.md §6.26). Profiled first. Before a
  loop whose body adds to a list on every round (an `add` at the body's
  own level), the typed engines now make room in the list for the loop's
  items (at most 16 MiB), so the list is not grown and copied item by
  item; nothing a program can see changes. The step of a loop's counter,
  which cannot overflow, is no longer checked; a copy of a record's
  `extra` word is counted in native code without a call; lists of records
  and of texts are freed four items at a time. Measured on
  `scripts/bench.py` (Apple M1 Max, a busy shared machine, best of 7
  alternated, `native`): `records` 51.4 → 40.5 ms (3.7x → 2.9x Rust).
  `descend` and the other programs are unchanged within the noise, but
  `collatz` (7%) and `lists` (10%) are slower with the same loop code
  placed a few bytes earlier (a build where the new instruction does
  nothing at run time is as slow). The cache formats changed
  (`prom-cache 8`): earlier entries are misses.
- Choices with fields are kept in place when their options hold only
  integers, numbers and yes/no, and a run starts sooner (PROM-83, M9 T25;
  spec/typed.md §6.25). Profiled first. A value of such a choice (each
  option's fields at most 48 bytes) is now kept where it is, in a list's
  items, a record's fields or a register, as a record kept in place is:
  its option word, its `extra` word, then the option's fields. Making one
  allocates nothing, and a list of them is freed without a block for each
  item. Every engine, the cache's images and their check, and the
  conversions to and from JSON handle it; a choice with an option that
  holds a text, a list or any other value is kept in a block as before.
  A project's typed program (its type table and every flow's TIR) is now
  kept in its `.prom-cache/`, as the selfhost programs' already was, so a
  run no longer lowers, owns and verifies every flow of the project; the
  machine code is read and loaded on a thread of its own meanwhile; and
  the native engine's stack is no longer zeroed when it is made. Measured
  on `scripts/bench.py` (Apple M1 Max, a shared machine, best of 10, ratio
  to Rust on `native`): `startup` 6.4 → 4.9 ms (2.1x → 1.6x; `vm` 5.8 →
  4.6 ms), `choices` 81 → 63 ms (1.8x → 1.4x), and every other program
  about 1.3 ms sooner; `descend` 48.7 → 47.5 ms (4.1x → 4.0x). `records`
  is 3-4% slower (48.4 → 50.5 ms when timed alone) with the machine code
  of its loop unchanged (where its lists fall in memory, as far as can be
  told). The selfhost check and compile time are unchanged. Why `startup`
  grew from 6.0 ms (0.9) to 7.0 ms (0.10.0): mostly the machine; run side
  by side, 0.9 starts 0.2 ms sooner, the time the typed program took to
  make then (now read from the cache instead). The cache format changed
  (`prom-cache 7`): earlier entries are misses.

## [0.10.0] - 2026-12-05

prom is measured against Rust now, not only against itself: twelve small
programs, each with an idiomatic Rust twin, run on every engine and must
print Rust's checksum (`scripts/bench.py`, in CI). On Apple M1 Max with
typed native code, five of them are within 1.3x of Rust or faster (tables
0.9x, scan 0.8x, lists 1.0x, loops 1.3x, names 1.4x), and the slowest are
records (3.6x) and descend (4.3x). The typed virtual machine, which runs
the browser playground, is faster on every program and no longer slower
than the old one anywhere. One fix matters for programs that recurse to
the depth limit: on the typed engines a run one level past it could go on
(see Fixed). The cache format is `prom-cache 6`, so caches are written
again once. The entries below keep the numbers measured when each step
landed; `bench/results/0.10.0-darwin-arm64.json` has the whole table.

### Changed

- Calls cost less in typed code (PROM-82, M9 T24; spec/typed.md §6.24).
  Profiled first. A small flow that runs itself (and no other flow) is now
  put in place in itself once, so `fib` makes about two fifths of its calls;
  the calls in such a copy are made one level below the flow's own, and
  every typed engine counts that level, so where flows fail too deep does
  not move. Native code keeps a flow's frame of up to 4 KB on the
  machine's stack, so making and letting go of a frame costs nothing
  beyond the function's own frame. Measured on `scripts/bench.py` (Apple
  M1 Max, a shared machine, best of 10): `fib` 57 → 35 ms on `native`
  (2.6x → 1.6x Rust) and 410 → 318 ms on `vm`, `descend` 54 → 53 ms;
  the selfhost check and compile time unchanged; `text` on `vm` 2% slower
  with its code unchanged (code placement). Each flow's machine code is
  now aligned to 64 bytes, so where its loops fall no longer depends on
  the flows loaded before it.
  The cache format changed (`prom-cache 6`): earlier entries are misses.

- Records, choices and the loops that make them cost less in typed code
  (PROM-80, M9 T22; spec/typed.md §6.23). Profiled first. A flow of up to
  48 instructions, or one that makes records kept in place with `with`, is
  now put in place where it is the only flow a loop runs (a `step` that
  moves a record each turn no longer passes and returns six words through a
  call). In native code, integer constants are no longer held in registers
  across a flow; a block is carved from the thread's arena without the
  kernel when its list is empty; a record or an option with fields is
  written once instead of zeroed first; and a list of choices with fields
  is freed with each option's size found once. Measured on
  `scripts/bench.py` (Apple M1 Max, a shared machine, best of 10, ratio to
  Rust on `native`): `records` 80 → 49 ms (5.9x → 3.7x), `choices` 111 →
  85 ms (2.4x → 1.8x), `scan` 79 → 60 ms, `descend` 56 → 52 ms, `collatz`
  247 → 228 ms; on `vm` `records` 732 → 544 ms and `scan` 324 → 272 ms.
  `fib` unchanged; `lists` on `vm` 3% slower with its code unchanged (code
  placement). `prom check --selfhost --no-cache selfhost` the same with the
  user cache (28.0 → 27.5 ms) and 1-2% slower without it. The cache
  format is unchanged.

- The typed virtual machine (`PROM_ENGINE=vm`: the browser playground and
  every platform without native code) is faster (PROM-81, M9 T23;
  spec/typed.md §6.22). Profiled first: `div` and `rem` went through the
  general instruction runner (half of `loops`), each comparison and each
  copy of a value of a size not known in advance dispatched through a
  table of its own, and `with`, `add`, `when` on a choice, fields of
  options, narrowings and tables left the loop. Now `div` and `rem` are
  operations (by a constant above zero without checks, by a power of two a
  shift or a mask), the step of `for each i from a to b` is one operation,
  comparisons and copies have no table, those instructions run in the
  loop (several `with`s on one record as one), switches on options go by
  a table and on texts by a hash, a test of `missing` and its branch are
  one, a copy read once is read in place further on, a jump to a short
  block is replaced by it, and calls and returns look up less. Measured on
  `scripts/bench.py` (Apple M1 Max, a shared machine, best of 10, ratio to
  Rust on `vm`): `loops` 1,543 → 420 ms (16.7x → 4.6x), `collatz` 5,316 →
  3,066 ms (38.5x → 22.2x), `choices` 838 → 454 ms, `records` 1,118 → 750
  ms, `lists` 382 → 237 ms, `tables` 487 → 361 ms, `scan` 447 → 329 ms,
  `names` 470 → 375 ms, `text` 736 → 644 ms, `descend` 446 → 395 ms,
  `fib` 430 → 416 ms; the typed VM is now faster than the dynamic one on
  every program. `prom check --selfhost --no-cache selfhost` on `vm` 99.6
  → 85.3 ms, warm 33.6 → 29.4 ms. The playground's WebAssembly is 0.7%
  larger. `PROM_OPS_DUMP=flow` prints a flow's operations. The cache
  format is unchanged.

- Texts, lists and records built in a loop cost less in typed code
  (PROM-79, M9 T21; spec/typed.md §6.21). Profiled first. `for each c in
  characters(t)` walks the text without making the list of its
  characters; `a + b` appends to `a` in place when `a` is let go there
  (`set line to line + ","`, the parts of `a + b + c`), as a `String`
  grows, instead of copying it each time; `integer_of` and `text_of` go
  from native code straight to the kernel, and `integer_of` reads a plain
  number without the general number reader. A flow whose values fit in
  machine registers makes a frame only on the way out of a failure that
  needs one. Each thread keeps the last large list block it lets go, and
  the next list that grows to at least a quarter of it takes it rather
  than being moved by `realloc` at each doubling. Lists of records and of
  boxed values are freed with their type looked at once; an option
  without fields is made without the typed engine; the subject a `when`
  without `otherwise` shows when nothing matches is given a copy, so the
  items of a list walked by such a `when` are no longer counted and
  dropped on every turn. Measured on `scripts/bench.py` (Apple M1 Max, a
  shared machine, best of 10, ratio to Rust on `native`): `text` 441 →
  181 ms (4.1x → 1.7x), `records` 107 → 79 ms (8.0x → 5.9x), `choices`
  124 → 107 ms (2.7x → 2.3x), `names` 264 → 227 ms, `tables` 276 → 239
  ms (now under Rust's), `text` on `vm` 812 → 729 ms; `fib` and `descend`
  unchanged; no program slower. `prom check --selfhost --no-cache
  selfhost` 28.4 → 27.8 ms, warm 19.5 → 18.9 ms. The cache format is
  unchanged.

- Flow calls and records cost less in typed native code (PROM-78, M9 T20;
  spec/typed.md §6.20). Profiled first. Compiled flows now take the
  values given and the depth of flows running each other in machine
  registers and return a value of one word in one; each makes its own
  frame with a bump of the stack's top, or none at all when every value it
  holds fits in machine registers (`fib`), and a failure is told in the
  context. The frame stack's first chunk is made once per run (every call
  made by the first flow went through the kernel to make one). Small
  blocks are made and freed in generated code from the thread's arena,
  found once per run. `div` and `rem` by a constant need no check (a shift
  or a mask by a power of two), `+` and `-` of a constant are checked by
  a comparison, and `sort` of integers or texts no longer goes through
  dynamic values. Measured on `scripts/bench.py` (Apple M1 Max, a shared
  machine, best of 10, ratio to Rust on `native`): `records` 185 → 105 ms
  (13.8x → 7.8x), `descend` 91 → 53 ms (7.5x → 4.4x), `fib` 93 → 56 ms
  (4.5x → 2.7x), `collatz` 549 → 247 ms (4.0x → 1.8x), `lists` 242 → 55
  ms (4.5x → 1.0x), `loops` 2.2x → 1.3x; `lists` on `vm` 554 → 374 ms; no
  program slower. `prom check --selfhost --no-cache selfhost` 30.1 → 28.5
  ms, warm 20.1 → 19.1 ms; compiling the selfhost programs 69 → 67 ms.
  The cache format is unchanged.

- Generated code keeps more values in machine registers (PROM-77, M9 T19;
  spec/typed.md §6.18). Profiled first: the lexer's and the parser's
  generated code, 60% of a check in one process, wrote each character
  and each record it made to the frame and read it straight back. Now
  texts, optional texts and records kept in place of up to 80 bytes are
  held in Cranelift variables, a word each, and written to the frame only
  where the kernel, the typed engine, an unwind or the end of a flow reads
  them there; a register most of whose instructions go to the kernel, and
  an input a flow never writes, stay in the frame. Measured (Apple M1 Max,
  a shared machine): `prom check --selfhost --no-cache selfhost` 32.8 →
  30.2 ms on `native` (32.7 → 29.8 ms in a second series), cold 39.4 →
  36.8 ms, in one process 22.3 → 19.1 ms; `vm`, warm and a small project
  the same within the noise. Compiling the selfhost programs takes about
  10% longer (60 → 67 ms), so a check without a user cache is about 6 ms
  slower (110 → 116 ms). The cache format is unchanged.

### Fixed

- In typed code, a flow put in place inside a flow that was itself put in
  place checked the depth limit one level too high, so a run one level
  past the limit through it went on on `vm` and `native` and failed on the
  dynamic engines (PROM-82). The dynamic virtual machine's call took two
  mutable borrows of its register stack, which Miri's Stacked Borrows
  rejects; it now takes one pointer.

### Added

- A benchmark harness against Rust (PROM-62, M9 T11; spec/typed.md
  §6.19): programs of every common shape in `bench/programs/` (integer
  loops, `repeat while`, recursion, lists, records with `with`, tables
  with text keys, text building and splitting, choices with fields and
  `when`) plus the kernels of `bench/typed/`, the same programs in safe
  Rust in `bench/rust/`, and `scripts/bench.py`, which runs each on every
  engine, checks each prints Rust's checksum, and times them and the
  selfhost front end (by step with `--phases`) against Rust. CI runs it
  as the `bench programs` job and keeps the JSON as an artifact, with no
  thresholds; a release commits it to `bench/results/`. First numbers
  (Apple M1 Max, `native`, wall time of the process against Rust's): tables
  with text keys and lists of records 1.1-1.6x, integer loops 2.2x,
  choices 3.0x, recursion, lists, text and `repeat while` 4.0-4.5x, a
  recursive descent threading records 6.4x, records remade with `with`
  in a loop 13.2x; the selfhost check 1.6x. No engine disagreed with Rust.
  The profiles of the worst two point at adding to lists through the
  kernel, records copied for each `with`, and blocks made and freed for
  short-lived records.
- `PROM_NATIVE_DUMP=<folder>`, with `PROM_PERF_MAP=1`, writes each flow's
  machine code to the folder, for profiling prom itself.

## [0.9.0] - 2026-12-04

The front end written in prom gets close to the Rust one. On Apple M1 Max,
release build, best of 15: `prom check --selfhost selfhost` takes 19.8 ms
with its caches warm (36 ms in 0.8.0) and 33.6 ms after an edit
(`--no-cache`; 73 ms in 0.8.0), against 14.8 ms for the Rust front end.
Peak memory of a warm check went from 75 MB to about 48 MB. The cache
format is now `prom-cache 5`, so every cache is written again once. The
entries below keep the numbers measured when each step landed.

### Changed

- `prom check --selfhost` after an edit is a little faster again (PROM-76,
  M9 T18; spec/typed.md §6.17). Profiled first, this time the command
  itself as well as the check in one process: a fresh process got most of
  its small blocks from `calloc` (about 10% of the run), which a process
  that checks many times hides; freeing during the run called a function
  for each item of a list; cutting a name out of its line and every
  `split` went to the kernel, `split` through the typed engine; integer
  comparisons converted both sides to `f64`. Built: small blocks are
  carved from chunks a thread takes, and kept on lists of their size when
  freed; the items of a list are dropped in one loop; a few characters of
  an ASCII text are cut in generated code; `split` and `lines` write their
  pieces straight into the list, called straight from generated code; an
  integer comparison is made as integers where one side is known to be
  strictly between -2^53 and 2^53, which gives the same answer in every
  case (`tests/fixtures/offline/comparisons.prom`, on every engine).
  Measured (Apple M1 Max, a shared machine):
  `prom check --selfhost --no-cache selfhost` 35.7 → 34.7 ms on `native`
  (36.0 → 33.1 ms in a second series) and 102.6 → 101.1 ms on `vm`, cold
  43.1 → 40.4 ms and 108.5 → 106.0 ms; warm, without a user cache and on
  a small project the same within the noise. Small blocks are no longer
  given back to the system once freed (they are kept for blocks of their
  size), but memory stays bounded by the most held at once: each thread
  keeps at most 64 free blocks of a size and hands the rest to the other
  threads. The lexer's and parser's own code is still the largest part of
  the run.

- `prom check --selfhost` after an edit is faster again (PROM-75, M9 T17;
  spec/typed.md §6.16). Profiled first: freeing was the largest cost, a
  third of it the end of the run letting go of every file's tokens and
  trees, most of the rest the parser's 18-field result record, made and
  dropped by nearly every flow of the parser. Built: the parser reads
  values, names and statements into small results kept in place (no
  allocation for them); the typed VM makes records by a plan worked out
  once and finds the case of a long switch on texts by a search; a
  command that ends right after its check leaves the files' tokens and
  trees to the end of the process; the checker takes the lines the parser
  split rather than splitting each file again. The tokens, trees and
  errors are the same. `file_read` has one field more, so the cache
  format is `prom-cache 5`. Measured (Apple M1 Max, a shared machine):
  `prom check --selfhost --no-cache selfhost` 41.8 → 35.3 ms on `native`
  and 123.7 → 100.3 ms on `vm`, cold 49.1 → 43.9 ms and 130.4 → 110.2 ms;
  warm, without a user cache and on a small project the same within the
  noise. Integer comparisons still go through `f64`, the lexer's own code
  is now the largest part of reading a file; both left for later.

- The lexer and parser written in prom read a file faster, which is what
  `prom check --selfhost` does for every file after an edit (PROM-73, M9
  T16; spec/typed.md §6.15). Profiled first, with the flows' machine code
  named (`PROM_PERF_MAP=1`, new, for `samply` and `perf`): every token was
  copied into five lists (the line's, the statement's, the file's, the
  chunk's and the cursor's); each character went to the kernel; a line
  not all ASCII indexed the characters of its whole file; switches on
  texts compared every case; text literals were joined a character at a
  time. Built: the parser reads each chunk in place in the file's tokens
  and the lexer adds tokens to the file's list in place; one character of
  an ASCII text, `normalize` of a short one, and a switch on texts by its
  first word are made by the native code; texts are compared with
  constants by their words; a long line not all ASCII is a string of its
  own; `split` and `lines` look for the separator eight bytes at a time;
  names, numbers and text literals are read in the line; freeing a
  structure finds the cache of blocks once. The tokens, trees and errors
  are the same; no format changed (`prom-cache 4`). Measured (Apple M1
  Max, a shared machine): `prom check --selfhost --no-cache selfhost`
  54.3 → 44.2 ms on `native` and 134.3 → 127.7 ms on `vm`, cold 63.6 →
  52.4 ms, the lexer and parser in the process about 30 → 18.5 ms; warm
  and small projects within 1-2 ms. Tried and dropped: a sorted table of
  cases for switches in the typed VM (the VM's loop slower), Cranelift at
  `speed` for every flow (no faster). A test that needs blocks counted
  (`the_interpreter_sees_leaks_and_double_frees`) runs only in debug
  builds, where they are (it failed under `cargo test --release`).

- `prom check --selfhost` starts the checker's run sooner (PROM-72, M9
  T15; spec/typed.md §6.14). Profiled first, the whole command: the run
  started 10 ms after `main`, behind the selfhost programs' trees, the
  kept program's types, its flows read and verified, then their
  operations, one after the other; the verifier's count balance allocated
  for every register and block, and every thread reading a flow waited on
  one lock. Built: the trees built into prom are decoded in parts on
  threads; the kept program's types are read while they are; the hash of
  the selfhost sources is worked out when prom is built; the count balance
  keeps a part's state in a word and allocates once per flow (6.1 → 4.3
  ms for the selfhost programs on one thread); the shapes of record types
  are behind a read-write lock; a flow's operations for the typed VM are
  made when first needed (on `vm`, on threads while the run starts);
  images check their texts and blocks faster; `prom check` writes its
  summary at once. No format changed (`prom-cache 4`). Measured (Apple M1
  Max, a shared machine): `prom check --selfhost selfhost` warm 24.6 →
  21.2 ms on `native` and 35.6 → 33.0 ms on `vm`, `--no-cache` 55.7 →
  51.2 ms, cold 60.0 → 56.0 ms, `examples/support` warm 12.9 → 10.1 ms;
  the time of all threads of a warm check 72 → 57 ms, its peak memory 53
  → 48 MB. Tried and dropped: a one-call SipHash (no faster), the
  checker's `check_run` without its default record (the same); a faster
  allocator and not verifying kept flows on `native` (each about 1 ms)
  are left for a decision of their own.

- The run of the checker written in prom is shorter (PROM-71, M9 T14;
  spec/typed.md §6.13). Profiled first: whole walks kept before each
  `if`, `when` and loop made the checker copy its state, tables and lists
  thousands of times a run; a third of the run went through the typed
  VM's slow path; SipHash was 8%. Built: a flow takes an input it copies
  whole instead of borrowing it; fields are lifted out of records kept in
  place too; tables of at most 8 keys keep them in a list instead of
  hashing them; `split` by one ASCII character and `lines` cut a text in
  one pass, `integer_of` and `is one of` on texts work on typed values,
  lists written out and `-x` are made by the native code; the checker
  keeps only what a walk knows (`known`) and the lines that made a name as
  records, its output the same. Measured (Apple M1 Max, a shared machine):
  the checker's run 12.3 → 9.6 ms on `native` (24.0 → 21.6 ms on `vm`);
  `prom check --selfhost selfhost` warm 26.7 → 24.1 ms (`vm` 38.0 → 35.3
  ms), `--no-cache` 60.4 → 57.4 ms, cold 66.0 → 62.4 ms; small projects
  within the noise. The verifier now refuses a kept program whose
  `together` branch is out of range instead of panicking.

- The typed program kept in the user's cache and its machine code are ready
  sooner (PROM-70, M9 T13; spec/typed.md §6.12): the verifier's count
  balance and the frames' zeroing no longer allocate for each block and
  instruction, each kept flow is verified as soon as it is read, the
  largest first; a flow's code is found by a fingerprint fed by `Hash`
  instead of its `Debug` text, and the code of a whole program is kept in
  one entry of `.prom-cache/native/` (read ahead, while the program is
  made), used only when every flow compiled is the one it was written for.
  Every entry of `.prom-cache/` and of the user's cache is now
  `prom-cache 4`. Measured (Apple M1 Max): `prom check --selfhost
  selfhost` warm 30.7 → 26.5 ms on `native` and 40.3 → 37.0 ms on `vm`,
  `--no-cache` 64.9 → 58.6 ms, `examples/support` warm 15.3 → 12.7 ms; a
  fresh user cache within the noise. The code of a program takes twice
  the room in the cache (its flows' entries and the pack).

- `prom check --selfhost` keeps what the prom parser gives for each file
  typed on the typed engines (PROM-69, M9 T12; spec/typed.md §6.11): in
  `.prom-cache/selfhost-typed/`, as images of typed memory that load
  straight back into it (one copy, each pointer fixed in place, every
  block and string checked to be a value of its type first, or the file
  is read again), given to the run as they are; the run's reads of files
  not kept yet are taken from it typed, never made `Value`s. The selfhost
  programs built into prom are loaded on threads. Every entry of
  `.prom-cache/` and of the user's cache is now `prom-cache 3`: entries
  written by an earlier prom are read again once. Measured (Apple M1
  Max): warm 33.9 → 30.6 ms (`vm` 44.1 → 39.9 ms), with
  `.prom-cache/selfhost/` empty 86.1 → 67.7 ms, `examples/support` warm
  16.7 → 15.5 ms, peak memory of a warm check 75 → 56 MB; `--no-cache`
  within 1 ms. The images of `selfhost/` take 9.2 MB on disk instead of
  3.2 MB. `vm-dyn`, `prom run --selfhost`, `prom test --selfhost` and
  `prom lsp --selfhost` keep `.prom-cache/selfhost/` as before.

- The typed engines are faster on the selfhost front end (PROM-61, M9
  T10; spec/typed.md §4.8). Blocks freed are kept for the next block of
  their size on the same thread (`PROM_BLOCK_CACHE=0` turns it off);
  `a + [x]` adds to `a`'s list in place when nothing else holds it; a
  field of a record held once that is changed and given back with `with`
  is handed over instead of copied (`set vars to w.vars`, then `w with
  vars: vars`); small flows (at most 24 instructions, running no other
  flow, changing nothing in place) are run in place in the flows that run
  them, with the same depth limit; `split`, `lines`, `trim` and `join` work
  on typed texts; `add` past a list's room, `table[key]`, `has` and
  options of choices with fields no longer go through the typed VM from
  native code; native code is compiled at Cranelift's `speed` level for
  flows with a loop (`PROM_NATIVE_OPT=loops`, the new default; `none` and
  `speed` still set every flow). Kept typed programs and native code in
  the user's cache are of a new format and are made again. Closed record
  types and hoisted bounds checks were measured and not built (about 3%
  and nothing at best). Measured (Apple M1 Max): `prom check --selfhost
  --no-cache selfhost` 72.6 → 65.3 ms (`vm` 142.6 → 134.2 ms), warm 35.7 →
  33.9 ms, the front end in one process 53.1 → 42.8 ms and its checker
  21.1 → 18.7 ms; the Rust front end takes 17.5 ms. Slower: a short
  `prom check --selfhost` of a small project by about 1.5 ms (the selfhost
  program is 41% larger), and a run with no user cache by about 4%.

### Fixed

- `add` to a list held twice gave the copy twice the room of the list it
  was copied from, not of its items, so a list copied on every `add`
  doubled its room each time and a run could fail to allocate (typed
  engines; found by PROM-61).

## [0.8.0] - 2026-12-04

The typed engines (M9) are the default, and the release binaries carry the
native engine: `prom check --selfhost --no-cache selfhost` takes 0.09 s
instead of 0.22 s, and 36 ms with its caches warm (Apple M1 Max). The
entries below keep the numbers measured when each step landed.

### Added

- Typed native code (PROM-58, M9 T7; spec/typed.md §6.2.1),
  `PROM_ENGINE=native` (named `typed-native` before it became the
  default; see Changed): each flow's typed IR compiled by Cranelift, on the typed
  virtual machine's frames, with integers, yes/no and addresses in machine
  registers, fields at fixed offsets, overflow and bounds checks branching
  to cold blocks with today's messages, short texts compared as two words,
  `when` on a choice as a jump table, counts changed inline, calls through
  each flow's `Env` with a status and an out pointer, and the typed VM's
  functions for the rest. A flow not compiled runs on the typed VM (or, by
  the W0280 rule, on the virtual machine). The code holds no address, so it
  is kept in `.prom-cache/native/` (keyed by the layouts of the project's
  types too) and written into executables by `prom build`. By default the flows are compiled on a thread of
  their own while the program starts on the typed VM
  (`PROM_NATIVE_BACKGROUND=0` compiles first); Cranelift's `none` level,
  chosen by measuring (`PROM_NATIVE_OPT=speed` picks the other).
  Measured: `prom check --selfhost --no-cache selfhost` 201 ms on the
  virtual machine, 183 ms on typed native code (compiling the 308 flows
  takes about 50 ms, 5 ms from the cache); the front end in one process
  168 → 106 ms; the *descend* kernel 65 → 12 ms. `tests/engines.rs` runs
  every example, fixture and checker input on it (compiled, then from the
  cache), its `prom run`s and its `prom build` executables against the
  virtual machine; `tests/typed_proto.rs` benchmarks the real engines
  against the hand-written model.

- The typed virtual machine (PROM-57, M9 T6; spec/typed.md §6.6),
  `PROM_ENGINE=vm` (named `typed` before it became the default; see
  Changed): it runs each flow's typed IR, with
  ownership explicit, over frames of typed slots at fixed offsets (one
  flat list of operations per flow, layouts worked out once), calls in one
  loop with today's depth limit, failures returned and unwound flow by
  flow. A run starts through the flow's bridge, with today's checks and
  messages. A flow where the checker warned of a value that may be
  missing (W0280), a flow that runs one, a flow with two inputs of one
  name, and a flow with `together` whose branches run at the same time,
  run whole on today's virtual machine, so output, messages, exit codes
  and traces stay the same. Values that cross between typed memory and
  `Value`s are kept, so one that crosses again is not converted again.
  The TIR of a project is made on threads (about 22 ms for the selfhost
  programs). The playground runs on it. Measured: `prom check --selfhost --no-cache
  selfhost` 204 ms on the virtual machine, 243 ms on the typed one; the
  *descend* kernel 659 → 433 ms. `tests/engines.rs` runs every example,
  fixture and checker input on it, with every block counted, and `prom
  run` of each test's flow compares output and traces; each instruction
  is tested against the virtual machine on generated values.

### Changed

- The release binaries include the native engine (PROM-67; spec/typed.md
  §6.9), so flows run as machine code by default on every platform prom
  is released for: Linux x86_64 and arm64 (musl), macOS arm64 and x86_64,
  Windows x86_64 (`prom check --selfhost --no-cache selfhost` 0.16 s on
  the typed virtual machine, 0.09 s native, Apple M1 Max). CI now runs the
  test suite, a check that every flow is compiled, and `--selfhost=compare`
  on the native engine on each of them, and the release workflow checks
  each binary it builds runs native code. `prom` grows by 2.9 MB (arm64)
  to 6.2 MB (x86_64). `prom build` still needs prom built from source, and
  is still not supported on Windows.

- The selfhost programs' typed program (the type table and the verified
  typed IR of their 320 flows) is kept in the user's cache next to their
  machine code (PROM-66; spec/typed.md §6.10), so a process that finds it
  makes neither the Rust checker's types nor the typed IR: about 8 ms
  instead of 27. Read back, it is checked (the table against the
  project's declarations, the flows against the project's, and every flow
  through the verifier again); a missing, cut, changed, old or another
  build's entry is a miss, made and written again. Measured: `prom check
  --selfhost examples/support` 32 → 14 ms, opening a file in `prom lsp
  --selfhost` 29 → 13 ms (T9's regression), a warm `prom check --selfhost
  selfhost` 50 → 36 ms on `native` and 60 → 46 ms on `vm`.

- A cached `prom check --selfhost` is faster (PROM-65; spec/typed.md
  §6.8). The entries of `.prom-cache/selfhost/` are read, decoded and
  written on several threads; an entry's checksum is summed eight bytes at
  a time instead of FNV-1a's one, so the format of cache entries is now
  `prom-cache 2` (entries of earlier versions are misses and are written
  again); the typed engines make what the cache kept typed while the
  typed program is being made, instead of at the start of the run; the
  values read are let go on another thread. `prom check --selfhost
  selfhost` with a warm cache: `vm` 71.5 → 56.1 ms, `typed` 75.8 →
  60.6 ms, `typed-native` 65.4 → 50.1 ms; with a cold one 238 → 222,
  199 → 183 and 127 → 111 ms. `--no-cache` is unchanged.

- The typed engines are the default (PROM-60, M9 T9; spec/typed.md §6.9).
  `PROM_ENGINE=vm` now means the typed virtual machine and
  `PROM_ENGINE=native` (and `--native`) typed native code; flows run on
  typed native code where prom is built with the `native` feature, and on
  the typed virtual machine elsewhere (the release binaries, the
  playground). The dynamic virtual machine and native engine stay for one
  release as `PROM_ENGINE=vm-dyn` and `PROM_ENGINE=native-dyn`, and the
  typed engines still run on the dynamic virtual machine the flows they do
  not run typed (W0280); `typed` and `typed-native` still name the typed
  engines. `prom build` compiles the typed IR (`PROM_BUILD_DYN=1` compiles
  the dynamic IR, for one release; `PROM_BUILD_TYPED` is gone).
  `PROM_TIR_DUMP` and `PROM_TYPES_DUMP` print on the typed engines too.
  Measured (Apple M1 Max, release build, best of 5): `prom check
  --selfhost --no-cache selfhost` 212 ms before, 89 ms now (136 ms with an
  empty user cache; 161 ms on the typed virtual machine of the release
  binaries); cached 58 → 52 ms (60 ms on the typed virtual machine); `prom run`, `prom check` and `prom test`
  of the examples the same within a few milliseconds; `prom lsp
  --selfhost` 75 → 54 ms per keystroke on `selfhost/checker.prom`; the
  playground's kernels 10-25% faster. Making the typed program of the
  selfhost programs costs about 14 ms more once per process, so `prom
  check --selfhost` of a small project (18 → 32 ms) and opening a file in
  `prom lsp --selfhost` (19 → 30 ms) are slower. CI times `prom check
  --selfhost --no-cache selfhost` on the default engine against a
  baseline per runner OS (`bench/selfhost-baseline.json`) and fails above
  1.5 times it.

- An optional field left out of a record stays left out when the record
  is given to a flow (core.md §4.4): it still reads as `missing`, but the
  record now shows without it, where the check of a flow's inputs used to
  add it (`"note": null` in `prom run`'s output). The typed engines kept
  it left out; all engines now agree.

- The front end written in prom runs as one typed run (PROM-64;
  spec/typed.md §6.7). The checker's types of the tree list every field of
  every kind of node, and `selfhost/parser.prom` makes its nodes as values
  of them, so the tree goes to the checker as it is; `prom check
  --selfhost` runs `checker.check_sources`, which reads each file with the
  prom lexer and parser and checks the project in one run, so the typed
  engines no longer convert tokens and trees into `Value`s and back
  between phases (Rust gives texts in and takes the report out; what was
  read comes back only where it is kept). The tree each file gives, the
  diagnostics and every output are unchanged. The machine code of the
  selfhost programs is kept in the user's cache (`PROM_CACHE_DIR`, else
  the platform's cache folder), with or without `--no-cache`, for
  `typed-native` and `native`; the program an engine needs is made on a
  thread while the project loads (`Runtime::prepare`); the typed engines
  take what the front end gives them without checking it first; `split`,
  `lines` and `normalize` work on typed values. `prom check --selfhost
  --no-cache selfhost`: `typed-native` 161 → 90 ms (123 ms with no code
  cached), 111 → 45 MB; `typed` 198 → 161 ms, 84 → 41 MB; the virtual
  machine 201 → 212 ms (the parser makes a little more per node). With the
  cache: `typed-native` 97 → 65 ms, `typed` 104 → 76 ms, the virtual
  machine 80 → 71 ms.

- Counts that are not atomic (PROM-59, M9 T8; spec/typed.md §4.7). The
  blocks of typed memory and the strings of long texts carry a signed
  count (`value::count`): above zero a block is one thread's and is
  counted with a plain load, add and store (inline in typed native code
  and the typed VM, with a sign test); below zero it is shared between
  threads and counted atomically; zero is immortal. Long text constants of
  typed IR are immortal (made once per process), so ownership no longer
  copies them (selfhost: 873 → 793 `Dup`s). A flow with `together` now
  runs on the typed engines with its branches on threads of their own,
  the values they read marked shared first, instead of falling back to
  the virtual machine. Texts are still always shared (they go into
  `Value`s freely). Tested with a stress flow sharing lists, records,
  tables, choices and texts across branches, under ThreadSanitizer and
  Miri. Measured: no change on `prom check --selfhost` (typed 201.5 →
  200.2 ms), up to 5% on the kernels of `bench/typed/`; the 20-30% the
  design estimated is not there, as atomics cost little on the machines
  measured and the typed engines' time goes elsewhere.

- The typed engines are faster and smaller (PROM-63; spec/typed.md §6.6,
  *Made faster*). The types lowering reads join more sharply (records of
  different fields join to the declared type both widen to, `[]` written
  as a field fits a list of any type, a variable of one record shape takes
  the declared type that has exactly its fields), so 99.7% of the
  repository's instructions are typed (99.1% before) and the selfhost
  programs cross into `dyn` 17 times instead of 118. The typed virtual
  machine fuses comparisons with their branch, constants into the
  operations that read them, copies read once, and jumps to loop tests
  (25% fewer operations run); its bridges share the project's shapes; the
  crossings keep only lists and tables near the top of a value; the
  ownership pass allocates less. `prom check --selfhost --no-cache
  selfhost`: `typed` 232 → 197 ms (the virtual machine: 198 ms), 121 →
  79 MB; `typed-native` 188 → 170 ms, 146 → 107 MB. Output is unchanged.

- Ownership in the typed IR (PROM-56, M9 T5; spec/typed.md §4.6), made
  only when asked and run by no engine yet: every flow's TIR says where a
  value is handed over, copied (`Dup`) or dropped, field by field for
  records kept in place, what to drop when an instruction fails, which
  inputs each flow takes and which it borrows (worked out over the flows
  it runs), and which `with`, `add`, `set t[k]` and `remove` change a value
  known to be held once. The verifier checks that counts balance on every
  path. The selfhost project's TIR has 870 copies where a copy at every
  read would make 14,261, and 3,163 drops against 9,277. `PROM_TIR_DUMP`
  prints the TIR with ownership explicit. Tested with a reference
  interpreter of TIR over typed memory that counts every block: the
  hand-written cases and 1,228 flows of the repository run on it with no
  block left and none freed twice. Output and speed are unchanged.
- The typed IR (PROM-55, M9 T4; spec/typed.md §2.7), made only when asked
  and run by no engine yet: every flow can be lowered to blocks of typed
  instructions over registers with fixed layouts and frame offsets, with
  `dyn` registers and today's operations for what is not typed, explicit
  conversions where typed values meet `Value`s, a bridge per flow for
  calls between typed and dynamic code, and a verifier (registers in the
  frame, operand types, blocks that end). `PROM_TIR_DUMP=flow` prints it.
  Over every flow of the repository, 99.2% of the instructions are typed
  (the selfhost project: 99.3%; 15 of 16,803 work on `dyn`). The checker's
  types are a little sharper on the way (a record written without a type
  has its values' types where the checker left holes), which gives the
  virtual machine a few more typed instructions; output is unchanged, and
  so is speed (`prom check --selfhost --no-cache selfhost`: 2.328 → 2.330
  billion instructions, 195 ms both).
- Typed layouts and conversions (PROM-54, M9 T3; spec/typed.md §3.10),
  used by no engine yet: every type of a project gets a fixed layout
  (size, alignment, offsets, where its counted pointers are, how
  `missing` is told apart in `T, optional`, records in place or boxed),
  with copy, drop and compare driven by it, and `ToDyn`/`FromDyn` between
  typed memory and today's values, with today's checks of outside values
  and their messages. Tested on every type of every program of the
  repository, and under Miri. `value::Text` has a fixed `repr(C)` layout
  (24 bytes; the address of a shared string at byte 16, null for a text
  kept in place), so generated code can read texts; output is unchanged,
  and so is speed (`prom check --selfhost --no-cache selfhost`: 197 → 190
  ms, best of 7, within noise).
- Lowering takes the types of values from the checker instead of inferring
  them again (PROM-52, M9 T1; spec/typed.md §2.6, spec/ir.md §4). The
  checker keeps the type of every expression, the type each record written
  out is made as (or its structural type: its fields), and for each
  variable the join of what it is given and where it may have no value
  yet; where it knows nothing, the types around fill the hole. Over every
  program of the repository lowering makes 3,063 typed integer additions
  instead of 2,633 and 4,210 typed integer comparisons instead of 4,161.
  The output is the same, byte for byte; `prom check` and its `--json`
  are unchanged. With `--selfhost`, the Rust checker works the types out
  on the prom parser's trees for lowering only. Per step on `selfhost/` in
  one process (`tests/selfhost_bench.rs phases`): lexer 58 → 59 ms, parser
  86 → 84 ms, checker 31 → 30 ms, the three 183 → 176 ms; but each
  `--selfhost` command is about 5 ms slower (`prom check --selfhost
  selfhost`: 2.28 → 2.35 billion instructions), as the types of the
  selfhost programs are worked out once per process. `prom check` itself
  is unchanged.
  `PROM_TYPES_DUMP=flow` prints the types of a flow's names; debug builds
  check that the checker's types are never weaker than the old inference
  (`PROM_TYPES_CHECK=1` in a release build).
- Tables are hash tables (PROM-53; spec/typed.md §3.6, T2): finding,
  setting and removing a key no longer walks a sorted tree. Every order a
  program or a person sees is unchanged: `keys`, JSON, printing, traces,
  the requests sent to the AI and the caches give the keys sorted by
  Unicode code point, whatever the order they were added in, and two
  tables are equal when they hold the same entries. The hasher is
  SipHash-1-3 keyed at random, so tables read from untrusted JSON
  (`prom serve`) cannot be flooded with keys chosen to collide. The
  *names* kernel of `bench/typed/kernels.prom` (200,000 counts in a table,
  200,000 lookups) runs in 65 ms instead of 103 on the virtual machine
  and 62 ms instead of 100 on the native engine (Apple M1 Max, release
  build, best of 7); the selfhost steps are unchanged. All three engines
  give the same output, byte for byte.
- The virtual machine does less work per instruction (PROM-50; spec/ir.md
  §1, §3, §5), with the same output, byte for byte, on all three engines.
  `prom check --selfhost --no-cache selfhost/` takes 2.28 billion
  instructions instead of 2.95 (−23%) and 0.60 billion cycles instead of
  0.72 (−17%; Apple M1 Max, release build, best of 21). Per step on
  `selfhost/` (`tests/selfhost_bench.rs phases`, best of 9, processor
  time): lexer 63 → 58 ms, parser 111 → 83 ms, checker 32 → 30 ms; the
  three in one session 212 → 173 ms, the whole command 230 → 193 ms. The
  default front end and the native engine's code are unchanged. What
  changed:
  - A record keeps its fields in one block of memory with its count of
    holders and its shape (`value::Record`), instead of a shared payload
    and a list: one allocation per record instead of two, a field one load
    closer. The values of `{ ... }` go straight to their fields as they
    are worked out. Each thread keeps a few blocks of each small size it
    let go of for its next records (at most 32 of each size up to 12
    fields, about 130 KB, given back when the thread ends); a record
    held once is let go of without an atomic read-modify-write, and its
    fields that free nothing (numbers, yes/no, short texts) are not
    dropped one by one.
  - The loop reaches the registers of the running frame by address,
    without a check of bounds: the IR of each flow is verified once, when
    it is made (release builds too, `Ir::verify`), to name only registers
    of its frame and labels of its instructions, and a flow whose IR does
    not is a panic naming it (about 1.5 million instructions, 0.07%, on
    `selfhost/`). It writes a value over one that frees nothing without
    moving the old one out; a temporary or a variable read for the last
    time is looked at in place and let go after, instead of being moved
    out first.
  - A `run` checks its inputs from the IR alone (the flow's declaration
    is read only to report an error), makes its frame without filling it
    one register at a time, and the inputs of a flow run in place are
    checked from a compact list.
  - Short texts are compared whole, as two words; `Switch` finds a short
    text in a table by those words; `part` of a view that is all ASCII
    copies the bytes straight; one-field paths (`s.at`) are read in place;
    `part`, `list[i]`, `count`, `length` and the tests of a character read
    their operands once.
  Tried and left out: giving records written in a flow the shape of the
  type they are given as (`finish` of a flow that gives a record, a value
  given to an input, a field of such a record), so that they are not
  checked again when given to a flow: it halved the checks of inputs, but
  checking each record as it is made cost more than it saved (+4%
  instructions). Building with one code unit made no difference.

### Fixed

- Found by running the test suite on more platforms (PROM-67): on
  Windows, `prom check --json` gave the project root as an absolute
  `\\?\` path instead of relative to the current folder, and `prom lsp`
  did not match the paths of open files to the project's; `prom build`
  failed to link on musl (the unwinder; `libprom_rt.a` now carries the
  toolchain's, and it links with `musl-gcc -static`) and with an Intel
  prom under Rosetta 2 (it now passes `-arch`); a `prom check --selfhost`
  on the native engine that finished before its machine code was made
  could leave the typed program unwritten in the user's cache.

- Found by running the whole test suite on the typed engines (PROM-60):
  an `ask` without `about` inside a loop whose item has the name of an
  input was asked about the input instead of the item; a value that can
  never be of the type the checker gives its place (`with` giving an
  integer field a text), or a record holding values of no known type
  written for a flow's input, failed with "a value of another type than
  the checker's" instead of today's message where the value is checked.
  `tests/fixtures/offline/gaps.prom` keeps them on every engine.

- `-` of the least integer fails with `number too large` on every engine,
  as `+`, `-` and `*` past the integers do; the virtual machine's debug
  build panicked on it, and its release build, the tree interpreter and
  the typed engines gave the least integer back.

## [0.7.0] - 2026-12-03

### Added

- The front end written in prom on every command (PROM-48; spec/core.md
  §10, selfhost/README.md): `--selfhost` and `--selfhost=compare` now also
  work with `--estimate` (on `prom run` and `prom test`), `prom replay` and
  `prom build`, with the same promise as on `prom run`: the output and exit
  code of the default path, byte for byte, and `same:` or `differ:` on
  stderr with `--selfhost=compare`. With `--estimate`, the flows each flow
  runs or hands over to come from the checker written in prom too (its new
  flow `calls_of`; `check` and `calls_of` share the walk of the
  declarations, `walk`), and `--selfhost=compare` compares them with the
  Rust checker's. `prom build --selfhost` compiles the flows of the prom
  parser's trees; the executable is the same program. `prom lsp
  --selfhost` (or `"selfhost": true` in `initializationOptions`) takes its
  diagnostics from the prom checker and its trees from the prom parser,
  keeping what the parser gave for each unchanged file; it publishes and
  answers what `prom lsp` does. After a keystroke it checks a lone file of
  2,000 lines in about 44 ms and `selfhost/parser.prom` (2,061 lines, in a
  project of 7,200) in about 103 ms, against 2 and 7 ms (release build), so
  the Rust front end with its parse cache stays the default for `prom lsp`.

- `--selfhost` and `--selfhost=compare` on `prom run`, `prom test` and
  `prom serve` (PROM-44; spec/core.md §10, spec/ast.md §7,
  selfhost/README.md): the program is read and checked by the lexer,
  parser and checker written in prom, and the trees of that parser are
  run. Each is read back into the Rust tree, span for span, from the
  `prom ast` format and the tokens of the prom lexer (`src/ast_read.rs`);
  then lowering and every engine run as before. The output and exit code
  are those of the default path, byte for byte; when the prom checker
  finds errors, its report is shown and nothing runs. The Rust lexer and
  parser read no file of the project (nor, now, on `prom check
  --selfhost`, which never used their trees). `--selfhost=compare` reads
  the project with both front ends, compares the checkers' documents and
  every module's tree, and says `same:` or `differ:` on stderr; on a
  difference nothing runs. `tests/selfhost_tree.rs` compares the trees on
  every `.prom` file of the repository and on inline cases (and, ignored
  by default, on 12,000 randomly broken files: all the same); CI runs
  `prom test --selfhost=compare --offline` on every example and on
  `selfhost/`. On an example, `prom test --selfhost` takes about 16 ms
  instead of 5 ms (release build).

- `prom build <file-or-folder> [-o out] [--flow name]` (PROM-43,
  milestone M7 part 3; experimental; spec/core.md §10, spec/ir.md §9):
  a standalone executable that runs one flow the way `prom run` does, with
  the same arguments (`--input` JSON or a text), output, exit codes,
  traces and providers. Every flow is compiled ahead of time to an object
  file with `cranelift-object`, which also carries the project's files,
  and the system's C compiler links it against the prom runtime as a
  static library (`libprom_rt.a`, the new `prom-rt` crate; build it with
  `cargo build -p prom-rt`). A flow the native engine does not compile
  (`together`) runs on the virtual machine the executable carries. It
  needs a build with the `native` feature and a C compiler on `PATH`; a
  hello-world executable is about 5 MB (Apple silicon, release build) and
  builds in under 0.1 s. Not on Windows yet. `tests/engines.rs` builds
  the flow of every test of every example and fixture and compares each
  run with `prom run` on the virtual machine, trace included.
- A cache of native code (PROM-43; spec/ir.md §9): the native engine keeps
  the machine code of each flow in `.prom-cache/native/` and loads it on
  the next run instead of compiling it. An entry is found by a
  fingerprint of the flow's IR and a key naming the prom version and
  build (sources, `Cargo.lock`, compiler, profile), the target, the code
  generator's settings and the layout of values; a corrupt entry is
  compiled and written again. `prom check --selfhost selfhost` on the
  native engine takes 148 ms with the cache instead of 264 ms (134 ms on
  the virtual machine). `--no-cache` neither reads nor writes it. Native
  code no longer holds addresses of the process that compiled it
  (constants and texts are found through the context), and the kernel
  functions are exported C symbols. Compiling a flow only once it is hot
  (tiering) was measured and left out: it never beat the virtual machine
  on the checker.
- `PROM_NATIVE_STATS=1` also says how many flows were found in the cache.
- The command line is in the library (`prom::cli`), which the `prom`
  binary and executables made by `prom build` share.

### Changed

- The front end written in prom starts faster (PROM-49). `build.rs` now
  reads the selfhost programs (`selfhost/*.prom`) with the Rust lexer and
  parser of `src/` when prom is built, and the binary keeps their trees in
  the parse cache's format (`ParseCache::prebuilt`): `--selfhost` decodes
  them instead of lexing and parsing 7,000 lines, and no longer reads or
  writes them in the project's `.prom-cache/ast/`. A tree is used only for
  the exact text it was read from, so a changed source is read again as
  before; cargo builds again whenever a selfhost file changes. Lowering to
  IR is also cheaper, with the same IR: the liveness pass allocates nothing
  as it goes round, the lowering's name tables use FNV, and record types
  and choices are found by name in an index kept with the project instead
  of a scan of every declaration. In cycles (release build, median of 9):
  `prom check --selfhost --no-cache` on a one-line project 37.9 M to
  23.1 M; `prom test --selfhost --offline` on the 9 examples 409 M to
  303 M in all; `prom check --selfhost --no-cache` on them 532 M to 354 M.
  The default front end is unchanged.
- The front end written in prom is faster (PROM-45): `prom check
  --selfhost --no-cache selfhost/` takes about 0.26 s of processor time
  instead of 0.47 s (1.5 billion cycles down to 0.85 billion), with the
  same output, byte for byte. Per step on `selfhost/` (release build, best
  of 7, processor time): lexer 81 → 62 ms, parser 288 → 112 ms, checker
  74 → 71 ms; on the nine examples together, 4.1 + 9.4 + 4.0 ms → 3.4 +
  3.7 + 4.3 ms. `prom test --selfhost --offline selfhost/` takes 0.93
  instead of 1.76 billion cycles without the cache, and 0.39 instead of
  0.58 with it. What changed:
  - `selfhost/parser.prom`: the cursor keeps the tokens and their codes
    as lists, not as texts of fixed-width digits read back with `part`
    and `integer_of` (written when a list given to a flow was checked item
    by item, spec/core.md §5.6); where a token ends is worked out when it
    is asked for, at once for keywords, symbols, layout and names written
    as their text; a value of one part (most of them) is read without
    going through every level of operators; empty results are made in
    place; `chunks_of` passes the tokens inside a line or a block straight
    to their chunk.
  - `selfhost/lexer.prom`: a run of spaces is passed over at once, names
    are tried before numbers, and a line indented as the innermost block
    does not work the blocks out again. `selfhost/places.prom` reads the
    characters of a line in place instead of making a list of them.
  - Runtime: `is_letter`, `is_numeric` and `is_mark` of one ASCII
    character are told at once; `normalize` and `decompose` keep a text
    already in that form, and so does the Rust lexer for an ASCII name;
    the virtual machine reads `list[i]`, runs these tests and checks the
    inputs of a flow run in place without leaving its loop when nothing
    can fail; a field name the program writes is made once and kept for
    the process, so copying one changes no count of references.
  - `--selfhost` on `prom run`, `test` and `serve` reads the prom
    parser's tree back from its values, without making JSON of them first.
  - `tests/selfhost_bench.rs` gains `phases`: the lexer, parser and
    checker timed apart on `selfhost/` and on `examples/`, and the whole
    command.
- The checker written in prom is about twice as fast (PROM-46), with the
  same output, byte for byte (`prom check --selfhost=compare` and
  `prom test --selfhost=compare --offline` on `selfhost/` and every
  example; `tests/selfhost_checker.rs`, also on 15,000 randomly broken
  files). The checker step of `tests/selfhost_bench.rs phases` on
  `selfhost/` takes 32 ms instead of 67 ms (release build, best of 9,
  processor time; 200 million cycles down to 96 million, 752 million
  instructions down to 368 million); on the nine examples together,
  2.9 ms instead of 3.5 ms. What changed, in `selfhost/`:
  - Where a problem is (a span, found among the tokens and measured in
    the source) is worked out only when the problem is reported, not for
    every `set`, input, field, option, `run`, record and `with` copy.
  - The end of an `if` or `when` group looks only at the names made
    inside it, and only when there are any: the walk keeps the order in
    which names were made and where each group started in it. A place is
    read with `starts_with` instead of being split, and whether two places
    are in different branches is told with `contains`.
  - Shorter common paths: the type of a name made in the flow, or of a
    field of one, is read at once; `check_expr`, `check_cond` and
    `check_block` send fields, comparisons, `run` and `set` lines straight
    to their check; `run` finds the inputs given in a table of their
    places; a walk shared with another name is no longer copied when
    nothing changes in it.
  - The types of a flow's inputs and result, resolved quietly when the
    names are collected, are not resolved again when they cannot hold a
    problem; the lines of each file are split once; `debug_text` no longer
    compares each character with 32 control characters.
  - Runtime: the list of the project's files given to the checker (for
    `knowledge` paths) takes the type of each entry from the listing of
    its folder instead of asking the file system again.

### Fixed

- Field names read from data are no longer all kept for the life of the
  process (PROM-47). Every key of a JSON object (an input sent to
  `prom serve`, an answer read as JSON, a provider's response) became a
  field name kept until the process ended, so a long-running
  `prom serve` sent JSON with ever new keys grew its memory without
  bound. Now the names a program writes are kept, as are names from data
  the program already knows; at most 1024 other names from data, each at
  most 64 bytes, are kept too, and past that a name from data is owned by
  the values that use it and freed with them. Copying a kept name is
  still copying an address, and names are equal by their text wherever
  they are kept.
- The front end written in prom no longer lists hidden folders
  (`.prom-cache`, `.git`) among a project's files, as the Rust front end
  never did; with a large cache this took most of the checker's time.

## [0.6.0] - 2026-12-02

### Release builds

- Release binaries and the installers leave out the experimental native engine (the `native` cargo feature, about 2.4 MB), because it does not yet speed up typical programs. `PROM_ENGINE=native` on such a build prints a note and runs on the virtual machine. Building from source with default features includes it.

### Added

- An experimental native engine (PROM-40, milestone M7 part 1; spec/ir.md
  §9, spec/core.md §10): `PROM_ENGINE=native`, or `--native` on `prom run`,
  `test`, `check --selfhost`, `replay` and `serve`, compiles each flow to
  machine code with Cranelift the first time it runs, inside the `prom`
  process. Control flow, and arithmetic, comparisons and loops on whole
  numbers, run as machine code; texts, lists, records, built-ins, `run`
  and `ask` call the runtime kernel through one entry point; a flow with
  `together` runs on the virtual machine, and flows of both kinds run each
  other. It gives byte-identical results to the virtual machine on every
  example, fixture and checker input (`tests/engines.rs`). A loop over
  whole numbers runs about 6 times faster; the prom checker runs about as
  fast as on the virtual machine, and compiling its flows adds about
  0.2 s to each run. `PROM_NATIVE_STATS=1` prints what was compiled. It is
  behind the `native` cargo feature (on by default; it adds about 2.4 MB
  to the binary) and is not built for WebAssembly. `PROM_ENGINE=vm|tree`
  picks the other engines.
- Reusing AI answers during development (PROM-37, spec/core.md §10):
  `prom run --reuse-answers` and `prom test --reuse-answers` keep each
  answer a provider gives in `.prom-cache/answers/` and answer a request
  that is exactly the same (provider, model, system parts, input, schema
  and retry, hashed and then compared in full) from there. Off by default;
  `--answers-older-than <age>` ignores old answers, and
  `prom cache clear-answers` deletes them. A reused answer is marked
  `"from": "cache"` in the trace (spec/trace.md) and costs no tokens. The
  folder holds answers and inputs, so it is owner-only where the system
  allows it. `prom serve` uses it only with `--unsafe-reuse-answers`, and
  the playground never does.
- `prom run --estimate` and `prom test --estimate` (PROM-37): without
  calling any AI, print each question the run could ask with its estimated
  input tokens (characters / 4) and output range, and a price range per
  model. Prices come from the provider: the protocol has a new optional
  command, `prom-provider-<name> prices` (spec/providers.md), and the
  `anthropic` provider keeps its table in `providers/anthropic/prices.json`.
- A parse cache, keyed by file content (spec/core.md §10). `prom check`,
  `prom run` and `prom test` keep the parse tree of each file in
  `.prom-cache/ast/` in the project root and do not lex and parse an
  unchanged file again. `prom check --selfhost` also keeps what the parser
  written in prom gives for each file (`.prom-cache/selfhost/`) and the
  trees of the selfhost programs themselves: on `selfhost/` a second
  `prom check --selfhost` takes about 0.2 s instead of 0.85 s, and on
  `examples/support` about 14 ms instead of 27 ms (release build). An entry
  holds its key (the prom version, a fingerprint of the sources prom was
  built from and, for `--selfhost`, a hash of the selfhost programs) and
  the source text, and is used only when both match and its checksum is
  right; a corrupt entry is ignored and written again. Entries are written
  to a file of their own and then renamed, so several `prom` processes can
  share the cache. `--no-cache` turns it off; the folder is always safe to
  delete. It is not used in the browser playground.
- `prom lsp` keeps the parse tree of every file in memory and, after an
  edit, reads again only the edited file; the checker still runs on the
  whole project.
- The library has `prom::cache` (`ParseCache`, `SelfhostCache`),
  `project::load_cached`, `check_json::run_cached`,
  `selfhost::check_cached` and `lsp::analyze_cached`. A module's tree
  (`Module::ast`) is now an `Arc<File>`, shared with the cache.

### Changed

- Performance (PROM-42, milestone M7 part 2; spec/ir.md §1, §4, §5, §9):
  values are cheaper to make, copy and change, on every engine. The prom
  checker on `selfhost/` takes 0.077 s instead of 0.107 s on the virtual
  machine (1.4 times as fast) and 0.077 s instead of 0.108 s on the native
  engine; the prom lexer and parser on its 8 modules 0.38 s instead of
  0.41 s; `prom check --selfhost selfhost` 0.48 s instead of 0.54 s, and
  0.12 s instead of 0.15 s with the parse cache (processor time, release
  build, `tests/selfhost_bench.rs`). Less than the 2 times aimed at: most of what is left is spread over running flows (calls, about
  a fifth) and over many instructions that each cost little. Programs do
  exactly what they did.
  - A text of at most 14 bytes (a name, a keyword, a character, a number
    written out) is kept in the value itself: making, copying and dropping
    it allocates nothing and touches no shared count. `characters`,
    `part(t, i, i)` and `text_of` of a whole number allocate nothing per
    character, and a part of a long text that is all ASCII is found
    without counting its characters.
  - A variable read for the last time is moved, not copied (a liveness
    analysis of the IR), so a record or list held by one name is changed
    in place by `with`, `add`, `+` and `set t[k] to`, even across `run`
    (`set w to run step with w: w`).
  - Lowering follows the declared types of records and lists: a record of
    a known type changed with `with` keeps the shape it was checked
    against when the new value fits the field, so it is not checked again
    when given to a flow; fields read from it are typed (`t.line < line`
    compares whole numbers directly). Checking a record against its type
    looks for each field where it was found last time.
  - A `run` on the virtual machine does not call the machine again: the
    flow's frame is made above, its values worked out straight into it,
    and the loop goes on in the flow.
  - The keys of tables are texts, so copying a table copies short keys in
    place and shares long ones.
  - Native code reads fields of records (paths), compares texts (`is
    "text"`, `when` on written texts) and works out `count` and `length`
    itself, with small helpers of the kernel, instead of a step of the
    virtual machine (a loop over the fields of records runs about twice as
    fast); compiling takes about a fifth longer.
- Flows run on a virtual machine. The first time a run needs a flow, it is
  lowered to an intermediate representation (IR): instructions over
  numbered registers, with explicit jumps between blocks, operations typed
  where the flow says the types, and every service of the runtime (running
  a flow, asking, `together`, the built-ins) behind a few entry points. The
  IR is kept in the project and shared by every run. Small flows that run
  no other flow are run in place, and `when` on written texts is one
  lookup. Programs do exactly what they did, errors and their messages
  included. The IR is internal and documented in
  [spec/ir.md](spec/ir.md); it is also meant to be the input of a future
  native compiler. `prom check --selfhost selfhost` takes about 22% fewer
  processor cycles than on the tree interpreter (the prom lexer is about
  1.5 times as fast, the parser 1.3 times, the checker 1.2 times), and a
  loop that runs a small flow 1.8 times.
- The tree interpreter stays available with `PROM_INTERP=tree`;
  `tests/engines.rs` runs the tests of every example and the checker
  written in prom on both engines and compares the results.
- In the browser playground the virtual machine keeps the limit of 250
  levels of flows running flows: in Chrome it reaches about 1300 levels
  before the browser's stack runs out (the tree interpreter about 770).
  `playground/test-depth.sh` checks Check, Test and Run at the limit in
  headless Chrome and measures that margin.

## [0.5.0] - 2026-12-02

### Added

- `prom check --selfhost [file-or-folder]` (milestone M6): checks a project
  with the lexer, parser and checker written in prom (`selfhost/`), which
  are now built into `prom`, instead of the Rust ones. The output and the
  exit code are the same as `prom check`, with `--json` too; only loading
  the project (finding its files, reading `prom.toml`: E0200, E0205,
  E0209) stays in Rust. The Rust checker stays the default: on
  `examples/support` the whole command takes about 20 ms instead of 3 ms,
  and on `selfhost/` (6,700 lines) about 0.75 s instead of 15 ms (release
  build).
- `prom check --selfhost=compare`: runs both checkers and prints any
  difference between their documents, and how long each took; it exits
  with 1 when they differ. CI runs it on every example and on `selfhost/`.
- The lexer and the parser written in prom report their own syntax errors,
  E0001 to E0007 and E0100 to E0118, with the code, message, label, notes
  and range of the Rust ones (`lexer.lexed_of`, `parser.read_of`). The
  tests compare them on every file, on inline cases for every code, and on
  randomly broken files (12,000 for the parser, 6,000 files and projects
  for the checker), all matching.
- The library has `prom::selfhost`: the selfhost project, loaded once per
  process from the sources built in, and a `Session` that reads files with
  the prom parser and checks a project with the prom checker.

### Changed

- `prom check` orders problems found at the same place by code, then by
  where they end and by message, so the same problem found twice is always
  listed once (before, only when the two were next to each other).

- The interpreter is about 7 times faster on the prom checker
  (`selfhost/`): checking the selfhost project with the prom checker takes
  0.13 s instead of 0.94 s, and the prom lexer and parser read its 8 files
  in 0.67 s instead of 1.6 s (processor time, release build; run
  `cargo test --release --test selfhost_bench -- --ignored --nocapture
  --test-threads=1`). A flow is made ready to run the first time it runs:
  names are looked up once, and each variable has a slot. Records keep
  their fields in a list in the order of their names, and lists, records
  and tables remember the type they were checked against, so a value given
  to flows again and again, or a new record around it, is checked once.
  Nothing a program does changes.

- Fewer W0280 warnings ("this value may be missing"): when one branch of
  an `if` always ends the flow (`finish`, `stop`, `hand over to`), what the
  other branch knows holds for the rest of the block (spec §5.3). After
  `if x is missing: finish`, `x.name` needs no nested
  `if x is not missing:`. This covers an `else:` that ends, conditions
  joined with `or` (`if a is missing or b is missing: finish`), the rest of
  an `or` (`x is missing or x.name is ""`), and `is not <option>` on a
  choice with fields. It only removes warnings, so it is not a breaking
  change.

### Fixed

- `set x to ...` now cancels a check of `x is not missing` made before it,
  and a value set inside a branch or a loop is no longer taken to hold the
  option it was known to hold before (E0259). Before, `if x is not
  missing:`, then `set x to <optional value>`, then `x.name` gave no
  warning.

- `prom check` looks into the values given to a flow when the flow cannot
  be told (`run billing.g`, with two modules called `billing`) and when it
  has no input of that name (E0253), and into the fields of a choice
  written as a record (`mood { ... }`, E0250) and of `{ kind: x, ... }`
  when `x` is not an option (E0261). Problems inside them were not
  reported. Found by writing the checker in prom.
- A bare name in a `when` line that is also a name made in the flow
  (`when m is sad:` after `set sad to "x"`) was checked as the answer, while
  the flow compares with the value when it runs, so the group looked
  complete and the run stopped with "no `when` matched". It is E0261 now,
  with a note to write the answer in quotes. Found by writing the checker
  in prom.

### Self-hosting

- The checker written in prom, part 3 (new `selfhost/offline.prom`): the
  prom checker now gives the whole document of `prom check --json`. It
  reports the last 8 codes of the Rust checker (`when` coverage E0260,
  W0262 and E0263, `together` E0300 to E0302, paths that do not end E0270,
  and E0297), and makes the summary: the modules reported on, and for each
  flow its questions, whether it uses the AI (through `run`, across
  modules), its tests, and its offline tests (the questions a test may
  reach under its pretended answers). `tests/selfhost_checker.rs` compares
  whole documents, with no list of codes: all 210 inputs match (905
  diagnostics, 4,858 flows, 135 tests), and so do 42,000 randomly broken
  ones. Values of the tree are
  read through a choice with fields (`values.expr`) instead of untyped
  records, and `places.prom` reads where nodes end from the tree.

- The checker written in prom, part 2 (new `selfhost/values.prom` and
  `calls.prom`): it types values the way `prom check` does, so it reports
  17 more codes exactly, messages, notes and ranges included: unknown
  names, values of the wrong type, fields, records, copies, options of
  choices, conditions, lists and tables, calls of flows and built-ins,
  `about` and `using` on questions, answers that hold themselves, names
  made in two branches with different types, and values that may be
  missing (E0224, E0240, E0244, E0246, E0247, E0250 to E0256, E0258,
  E0259, E0261, E0264, W0280). The two guesses of part 1 (the type of a
  value made by `set`, the item of a `for each` loop) are gone.
  `tests/selfhost_checker.rs` compares 43 codes on 204 inputs (704
  diagnostics, all matching), and its randomly broken inputs now also put
  values of every type in place of words.

## [0.4.0] - 2026-12-02

### Added

- `prom check --json [file-or-folder]` prints what `prom check` finds as one
  JSON document: every diagnostic with its severity, code, message, file
  (relative to the project), start and end line and column (columns in
  characters, as in `prom tokens`), label and notes; and the project
  summary (modules, flows, their questions, `uses_ai`, test counts). Sorted
  by file, position and code; same exit codes as `prom check`. It is the
  reference format for the checker written in prom
  ([spec/diagnostics.md](spec/diagnostics.md)).
- `decompose(t)` gives `t` in Unicode NFD: each letter with accents as the
  letter followed by its accents, which `is_mark` finds
  ([core.md §5.10](spec/core.md)).
- Tests can check the result of a flow: `expect result: <value>`, with a
  value written out, a list, a record (inline or as a block of fields), or
  `missing`. It may go with `expect steps`, or alone; with `expect stop` it
  is an error (new code E0297). The result is compared as prom compares
  values: an answer equals text of the same spelling, numbers compare by
  value, records field by field. A failure shows the expected and the
  actual result. `prom replay --to-test` now prints `expect result:` too
  ([core.md §8](spec/core.md)).
- A flow can end normally without a result: `gives text, optional` (any
  type), then a plain `finish` gives `missing`. `prom run` prints nothing
  and exits 0, `prom serve` answers `{"result": null}` and lists the result
  schema as `anyOf` the type and `null`, and a test says
  `expect result: missing` ([core.md §4.4, §5.7](spec/core.md)).
- Answers with spaces: `answer is one of "needs reply", spam, "follow up"`,
  in named choices too. A quoted answer is used as written in `when`,
  `pretend`, `expect result` and the JSON Schema sent to the AI; quoted text
  spelled like an answer is that answer, and other quoted text in a test is
  still an answer outside the list. Messages show quoted answers in quotes
  ([core.md §5.1](spec/core.md)).
- Two `ask` (or `set`) lines may make the same name when they sit in
  branches that never both run: different branches of one `when` group, or
  `if` and `else`. They must have the same type (new code E0246, naming
  both). After the branches, a name asked in them can be used only if every
  branch that goes on makes it; otherwise it is unknown there (E0240). Tests
  name the question once ([core.md §5.2](spec/core.md)).
- Choices with fields, or variant records (advanced): an option of
  `node is one of:` can carry fields, written `ask has:` with its fields
  below. A value is made with `node.ask { name: "x" }`, as a block
  (`set n to node.ask:` + fields), or `node.done` for an option without
  fields. Its fields are read where the option is known, inside
  `when n is ask:` or after `if n is ask` (new code E0259 elsewhere); a
  field that every option has with the same type can be read anywhere.
  `n is done` and `when` compare the option. In JSON a value is
  `{"kind": "ask", ...fields}`, so no option may have a field called `kind`
  (new code E0214). A choice with fields can be the answer of an `ask`: its
  JSON Schema is an `anyOf` of closed objects, each with the `const` of its
  `kind` ([core.md §5.13](spec/core.md)).
- Copies of records (advanced): `w with ends: yes, depth: d + 1` is a copy
  of `w` with those fields replaced. Only fields of `w`'s type can be given
  (new code E0247). The values after `with` run to the end of the line, so
  inside a larger value the copy goes in parentheses (new code E0118)
  ([core.md §5.14](spec/core.md)).
- A record of a type can be written on one line: `reply { message: "Hi" }`.
- Built-ins (advanced): `value_or(x, default)`, the value or a default
  when it is `missing`, not optional; `sort(list)` and
  `sort(list, field)`, ascending and stable, text by Unicode code point and
  numbers by value; `div(a, b)` and `rem(a, b)` for integers, rounding
  down. Dividing by zero stops the run ([core.md §5.15](spec/core.md)).

### Changed

- `prom ast` writes the kind of a node under `kind` instead of `node`, the
  key a value of a choice with fields uses, so a prom program can read the
  tree as variant records. An `option` has `fields` (a list of
  `field_decl`, or `null`), and there is a new node, `update`
  ([spec/ast.md](spec/ast.md)). A change to a reference format, allowed by
  [spec/stability.md §2.4](spec/stability.md): a program that reads
  `prom ast` needs to read `kind`.
- A wrong number of values given to `sum` or `sort` no longer reports the
  field name after the list as an unknown name.

- The examples `reply`, `email-triage` and `moderation` (and its Vietnamese
  twin) end with a plain `finish` and no result where nothing needs to be
  sent (spam, mail with no reply needed, a message left for a person),
  instead of `stop with`, which now only means an error. Their tests check
  the result with `expect result`. `email-triage` asks for its draft in two
  branches with prompts of their own, and its answers include
  `"needs reply"`; `moderation` has `"needs a person"`.
- E0271 (`finish` without a value in a flow with `gives`) now notes that
  `gives text, optional` allows it.
- `prom ast`: a `flow` has `gives_optional`; a `test` has `result`, an
  `expect_result` node or `null`; an `option` and the options of a
  `one_of_type` may come from quoted answers ([spec/ast.md](spec/ast.md)).
  A change to a reference format, allowed by
  [spec/stability.md §2.4](spec/stability.md).
- `prom ast` gives every node two more fields after `line` and `col`:
  `end_line` and `end_col`, the line and column just after the node,
  half-open like the ranges of `prom check --json`. A value or a line ends
  where its last part ends (parentheses around a value are not part of
  it); a node that owns an indented block (a flow, `if`, a `when` arm, a
  loop, `together`, the prompt of an `ask`, a record written as a block)
  ends at the last token of that block; the `file` node ends at the end of
  the file ([spec/ast.md §2.2](spec/ast.md)). This is a change to a
  reference format, which [spec/stability.md §2.4](spec/stability.md)
  allows in any minor release: a program that reads `prom ast` and expects
  exactly the old keys needs updating.

### Fixed

- Record types that hold themselves, directly or through each other
  (`stmt has:` with `body: list of stmt`), passed `prom check` but running a
  flow that used one overflowed the stack while building its shape. They
  now work everywhere: as inputs and results of flows, in `run ... with`,
  in tests, in `prom serve` and in the playground. In JSON Schema such a
  record is written once under `$defs` and referred to with `$ref`.
  Structured outputs do not take recursive schemas, so an `ask` whose answer
  holds one is a new error, E0258.
- `prom check`, bugs found by writing the checker in prom:
  - A type, flow or `knowledge` line declared twice in one file is still
    reported (E0210), and now the first declaration is the one used, in
    that file as in the others and at runtime. The file used the second
    one before.
  - `billing.ticket`, where two modules are called `billing`, is now
    "more than one module is called `billing`" at the module's name,
    suggesting `use /a/billing as <name>`; it was "`billing.ticket` is
    declared in more than one file", suggesting `billing.billing.ticket`.
    A type declared in two modules with the same short name now suggests
    `use ... as` too, instead of a `billing.ticket` that is just as
    ambiguous.
  - A record written as a block of a type declared in more than one file
    is E0206, as everywhere else, not "unknown type" (E0211).
  - Two questions whose names become the same without accents (E0207) are
    reported at the second question, with a note naming the first and its
    line, not at the flow's name.
  - The value of `add x to list` is checked when `list` cannot be changed
    or is not a list, and so is a value that E0264 rejects in `when`; only
    the value's own problems are reported.

### Self-hosting

- The parser written in prom (`selfhost/parser.prom`) gives the same end
  positions as `prom ast`, so the checker written in prom can take the
  range of a problem from the tree. `tests/selfhost_parser.rs` has new
  inline cases for where nodes end, and an ignored test that compares both
  parsers on randomly broken copies of the repository's files.

- The checker written in prom, part 1 (`selfhost/checker.prom`,
  `statements.prom`, `places.prom`): given the files of a project, read by
  the prom lexer and parser, it reports exactly what `prom check --json`
  reports for 25 codes (names declared twice, modules and documents,
  statements, tests, written types), messages, notes and ranges included.
  `tests/selfhost_checker.rs` compares both checkers on every file and
  project in the repository (177 inputs, 352 diagnostics, all matching),
  and, when asked, on randomly broken copies of them.
- New error fixtures for codes no file showed: `duplicate_names`,
  `empty_choice`, `use_twice`, `ambiguous_names`, `tests_flow`,
  `test_without_flow`, `unreached_lines`.
- The prom parser reads options with fields, records of a type written on
  one line and copies with `with`, with E0118 as `prom ast` reports it. The
  prom checker reports E0214, and the problems of the fields of options
  (E0211, E0212, E0207, E0257).
- The checker written in prom uses the new features: the declarations,
  statements and types of the tree are choices with fields, read in `when`
  branches and checked (17 of its 20 untyped reads of nodes are gone); its
  walk is changed with `with`; tables are read with `value_or`.

## [0.3.0] - 2026-12-01

### Added

- Lookup tables, `table of T` (advanced, [core.md §5.12](spec/core.md)):
  text keys, each with a value of type `T`. `table of number` written as a
  value makes an empty table; `set t["k"] to v` adds or replaces a key,
  `remove "k" from t` takes one out (nothing happens when it is not there),
  `t has "k"` asks whether it is there, and `t["k"]` reads it as an optional
  value (`missing` when there is no such key). `keys(t)` gives the keys
  sorted by Unicode code point, so going through a table is deterministic;
  `count(t)` is the number of keys. Tables are values like lists: changing
  one never changes it through another name. A table is a JSON object, and
  a JSON object given with `--input` (or a record written in a test or after
  `run ... with`) becomes a table where the input's type is one.
- New error codes: E0256 (`has`, `set t[k] to` or `remove ... from` on
  something that is not a table) and E0257 (an `ask` whose answer is or
  holds a table: the AI's answers use structured outputs, which cannot
  describe an object with keys not known in advance).
- `table` and `remove` are new contextual words (spec/stability.md §4.2):
  special only before `of` and at the start of a line, names everywhere
  else. No token changed.
- `prom ast` has five new kinds of node: `table_type`, `new_table`, `has`,
  `set_entry` and `remove` ([spec/ast.md](spec/ast.md)).
- `prom lsp` knows tables in hovers and completion, and offers `keys` and
  `integer_of` among the built-ins.

- `prom serve <file-or-folder>` serves a project's flows over HTTP, so a
  prom program can be the backend of an app ([spec/serve.md](spec/serve.md)).
  `GET /` lists the flows with their inputs and result as JSON Schemas;
  `POST /flows/<flow>` (or `/flows/<module>/<flow>` for a folder) runs one
  with a JSON object of inputs and answers `200` with the result, `422` for
  `stop with`, `400` for bad inputs (the messages of `prom run`), `500` for
  errors and `504` past `--timeout`; `GET /traces/<id>` returns the run's
  trace. Every run is traced as with `prom run` unless `--no-trace` is
  given. Requests run on a fixed pool of threads (`--workers`, default one
  per CPU, at most 32) sharing the project, loaded once: restart the server
  after editing files. It listens on `127.0.0.1` unless `--host` is given,
  requires `Authorization: Bearer` when `PROM_SERVE_TOKEN` is set, refuses
  bodies over `--max-body` (default 1 MB) before reading them, takes only
  JSON bodies, and checks the `Host` header on loopback without a token.
  It is a small HTTP/1.1 server on the standard library, with no new
  dependency.

- Traces record every attempt of a question that was asked again because
  its answer had the wrong shape: the new `retries` field of a step holds
  the `retry` field each later request carried
  ([spec/trace.md](spec/trace.md)).
- A question that got no answer (three answers of the wrong shape, a
  provider error) is now in the trace, with `error` saying why, its
  attempts and their `retries`. `prom replay` fails it again with the same
  message, so a failed run replays the same way.
- When one branch of `together` fails, the questions the other branches
  asked are now in the trace, in written order, marked `failed_block`.
  They used to be missing. Replay answers them from the trace, so it stays
  deterministic.

These are new fields within trace format 1, which stays at 1. Steps with
`error` or `failed_block` are not on the run's path. prom 0.2.0 replaying
the trace of a run that failed this way reports those questions as not
asked.

### Self-hosting

- `selfhost/parser.prom` reads tables, and still gives exactly the tree of
  the Rust parser.

## [0.2.0] - 2026-12-01

### Added

- `prom lsp`: a language server for editors, over stdin and stdout. It shows
  the problems `prom check` finds while you type (unsaved text included, with
  the lone-file rule when there is no `prom.toml`), and offers go to
  definition, hover, document symbols and basic completion. Setup for
  VS Code, Neovim and Helix is in [editors/README.md](editors/README.md).
- Trace and replay ([spec/trace.md](spec/trace.md)). `prom run` saves a
  trace of each run in `.prom-traces/` in the project root: the inputs, the
  outcome, a hash of each module's source, and for every question the
  request the AI saw (prompt, values, documents, schema), its answer, tokens,
  attempts and time. API keys and environment variables are never recorded.
  `--no-trace` skips the file.
- `prom trace <trace.json>` shows a trace for people, with totals.
- `prom replay <trace.json>` runs the same flow again, answering every
  question from the trace instead of the AI, and compares the path and the
  outcome. It names the first question where a changed program diverges,
  and notes a changed source when the path is the same. Exit code 0 when the
  run is reproduced, 1 when it diverges or ends differently.
- `prom replay <trace.json> --to-test` prints a `test` block with the run's
  inputs, a `pretend` for every answered question, and `expect steps` or
  `expect stop`: a real AI run becomes a free offline test.
- A variable can start as `missing` and get a value later:
  `set found to missing`, then `set found to word`. It takes the type of the
  first value set after it, in the order the flow is written, and is
  optional, so it is checked with `is not missing` before it is used
  ([core.md §5.2](spec/core.md)). This used to be an error (E0250).
- `integer_of(t)`: the whole number written in `t` (`42`, `-7`, `1_000`),
  or `missing` for anything else, including fractions and numbers too large
  for an integer ([core.md §5.10](spec/core.md)).

### Changed

- Records are open when they are given to a flow: a record keeps the fields
  its input's type does not declare, also inside lists and other records,
  instead of losing them ([core.md §4.4, §5.6](spec/core.md)). The input's
  type still guarantees every field it declares, and a record without one
  still stops the run. Answers of the AI are unchanged: they keep exactly the
  fields of their type (structured outputs). This is visible only where a
  record made without a type (`{ ... }`) and holding more fields than the
  input's type is given to a flow that passes it on; the spec never said
  those fields were removed, and no example or test relied on it.
- A list or record given to flows again and again is checked against the
  input's type once, not at every `run`. Giving the 3,200 tokens of
  `lexer.prom` to a flow 1,000 times takes 0.013 s instead of 0.19 s in a
  release build.

### Self-hosting

- `selfhost/parser.prom` uses the three changes above: results are made by
  helper flows (`read_node`, `read_nodes`) instead of being written out
  where they are made, variables start as `missing` instead of as fields of
  a `maybe` record, and integers are read with `integer_of`. 1,636 lines
  before, 1,625 after; same trees as the Rust parser on all 81 inputs.

## [0.1.0] - 2026-12-01

The first public release. It implements spec version 0.1
([spec/core.md](spec/core.md)). From this release on, the syntax is frozen
for 0.x: breaking changes follow [spec/stability.md](spec/stability.md).

### Language: basic

- `flow` declares a process with its inputs (`and`, `as <type>`) and its
  result (`gives <type>`). A single `.prom` file runs on its own, without
  `prom.toml` or imports.
- `ask <name>, answer is <type>:` with a free-text prompt block in any human
  language. Answer types: `text`, `number`, `integer`, `yes/no`,
  `one of a, b, c`, `list of X`, and record types.
- `ask ..., with <document>` gives a question a document found by name
  (`prices` finds `prices.md` or `prices.txt`); `about` limits what the AI
  sees; `using` picks a model.
- `when <answer> is a:` with `or` for several answers and `otherwise` for the
  rest, including an answer outside the list. `prom check` requires every
  answer to be handled (E0260).
- `if` / `else if` / `else`, with `is`, `is not`, `is missing`,
  `is one of ...`, comparisons, `and`, `or`, `not`.
- `set ... to`, `add ... to`, `for each ... in`, `for each n from 1 to 10`.
- `finish with`, `stop with`, `run` another flow (inputs passed by name, or
  `with name: value`), and `hand over to`.
- Tests in the same file: `test "name":`, input values, `pretend` to fix an
  AI answer (`then` for one answer per loop round), `expect steps:` and
  `expect stop:`.
- Names may use any script and are compared in Unicode NFC; prompts and
  description strings may be written in any language.

### Language: advanced

- Record types (`<name> has:`), named choices (`<name> is one of:`),
  `use /path as name`, and `knowledge` declarations for documents whose file
  name differs.
- Models configured in `prom.toml` (`[models.<name>]`, keys read from
  environment variables).
- `together:` runs several `ask` and `set` lines at the same time; results,
  path and trace keep the written order (E0300 to E0302).
- `repeat while`, limited to 1,000,000 rounds by default
  (`[run] max_repeat`).
- `when` on text and numbers, with values written out and a required
  `otherwise:`.
- `add to list:` with a record written as a block.
- Built-ins that never call the AI: text (`length`, `part`, `split`, `join`,
  `trim`, `lower`, `upper`, `text_of`, `number_of`, ...), characters
  (`is_letter`, `is_numeric`, `is_mark`, `normalize`, `character_of`), lists
  (`count`, `sum`, `item`, `first`, `last`, `part`) and `read_file`.
- Flows may run themselves or each other, up to 1000 levels deep.
- `break`, `ensure` and `wait` are reserved for future use and rejected as
  names (E0102).

### Tools

- `prom check [file-or-folder]` checks syntax, names, types, `when`
  coverage, that every path ends, unchecked optional values (W0280), and
  tests. It never calls the AI, labels each flow as AI or deterministic, and
  counts offline tests. Error codes are listed in
  [spec/errors.md](spec/errors.md).
- `prom run <file.prom> [text]` runs a flow; `--input <json>` gives several
  inputs, `--flow <name>` picks a flow.
- `prom test [file-or-folder] [--offline]` runs tests; `--offline` runs only
  tests whose questions are all pretended, with no AI call.
- `prom tokens <file.prom>` prints the lexer's tokens as JSON Lines
  ([spec/tokens.md](spec/tokens.md)).
- `prom ast <file.prom>` prints the parse tree as JSON
  ([spec/ast.md](spec/ast.md)).
- `selfhost/lexer.prom`, the prom lexer written in prom, produces the same
  tokens as the Rust lexer on every `.prom` file in the repository.

### Providers

- The core has no AI client. Questions go to a provider, a separate
  executable (`prom-provider-<name>`) speaking protocol 1
  ([spec/providers.md](spec/providers.md)).
- `anthropic`: the Anthropic Messages API, with `ANTHROPIC_API_KEY`.
- `claude-code`: Claude Code on the local machine, no API key.
- Without a `provider` setting, prom uses the first ready provider, in the
  order `anthropic`, `claude-code`.

### Playground

- `prom check`, `prom test` and a step-by-step run compiled to WebAssembly
  for the browser, at [promlang.dev](https://promlang.dev). The person
  answers each question, or the answers come from a test's `pretend` lines;
  no AI is called.

### Installers

- Release builds for macOS (arm64, x86_64), Linux (x86_64, arm64, statically
  linked) and Windows (x86_64), published with SHA-256 checksums.
- `install.sh` (macOS, Linux) and `install.ps1` (Windows) download a
  release, verify its checksum and install `prom` and both providers into
  `~/.prom/bin`, without sudo. `PROM_HOME` and `PROM_VERSION` choose the
  location and the version.

[0.1.0]: https://github.com/promlang/prom/releases/tag/v0.1.0
