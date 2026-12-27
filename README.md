# Prom

**Structure is code. Content is intent.**

Prom is a language for working with AI, made for anyone who wants to learn it, not only programmers. A handful of plain English keywords give a program its shape: inputs, questions to the AI, branches, results. What you ask the AI, you write in your own words, in any language.

```prom
flow reply message as text, gives text, optional:

    ask kind, answer is one of question, complaint, spam:
        Is this customer message a question, a complaint, or spam?

    when kind is question:
        ask response, answer is text:
            Answer the customer's question briefly and warmly.
        finish with response

    when kind is complaint:
        ask apology, answer is text:
            Write a short, sincere apology. Promise to look into it today.
        finish with apology

    # Spam gets no reply.
    when kind is spam:
        finish

    # Not sorted: no reply; a person will read it.
    otherwise:
        finish
```

Every listed answer has its branch; leave one out and `prom check` reports it. `otherwise` handles the case where the AI replies with something outside the list. `gives text, optional` says the flow may end without a reply: a plain `finish` gives none. This file runs on its own: no project setup, no imports, no configuration.

## Core ideas

- **The path is fixed; the wording is not.** The AI picks one of the answers you list. `when` decides what runs next and must handle every answer. The same input with the same answers always takes the same path.
- **Context on demand.** Each `ask` sees its own prompt, the values you name with `about`, and the documents you add `with`. Nothing else. A project with a hundred questions still sends the AI one question at a time.
- **English keywords, any human language for prompts.** Write prompts in Vietnamese, English, Japanese, or mix them in one project.
- **Test paths, not words.** A `test` says which questions an input goes through. `pretend` fixes the AI's answer, so tests run offline, free, and always the same.
- **Trace and replay.** Every question is recorded with what the AI saw, what it answered, and what it cost. Replaying those answers reproduces a run exactly, without calling the AI, and `prom replay --to-test` turns a real run into an offline test ([spec/trace.md](spec/trace.md)).

## Basic and advanced

Like PHP on cheap hosting, the basics are enough to build real things:

| Keyword | Use |
|---|---|
| `flow` | a process: its inputs and its result |
| `ask ..., answer is ...` | ask the AI; the answer is `text`, `number`, `yes/no`, or `one of a, b, c` |
| `ask ..., with prices` | let the AI read your own document, `prices.md` next to the file |
| `when ... is ...` / `otherwise` | branch on an answer |
| `if` / `else` | branch on a condition |
| `set ... to ...` | keep a value |
| `total of order`, `item 1 of lines`, `"a", "b" and "c"` | read a field, an item of a list; make a list |
| `is more than`, `is at most`, ... | compare numbers |
| `for each ... in ...`, `for each n from 1 to 10` | repeat for each item, or count |
| `finish with` / `finish` / `stop with` | end with a result, end without one, or stop with an error |
| `hand over to` | pass the work to a flow in another file |
| `test` / `pretend` / `expect` | testing |

Advanced features (record types, named choices, `use ... as`, `knowledge` declarations, models in `prom.toml`, `together` for asking several questions at once, `repeat while`, lookup tables with `table of`) are there when a project grows, and never required to start.

## Status

Phase 1. The first compiler and runtime are written in Rust, until prom can compile itself.

| Milestone | Scope |
|---|---|
| M0 | Core spec ✓ (plain-English syntax for everyone; frozen for 0.x as spec 0.1) |
| M1 | Parser and `prom check` ✓ |
| M2 | Runtime: `prom run`, `prom test` ✓; AI providers as separate packages (`claude-code` verified live; `anthropic` written, not yet run with a key) |
| M3 | Advanced deterministic features a compiler needs: text functions, maps, recursion, reading files |
| M4 | Lexer and parser written in prom, checked against the Rust version on every fixture |
| M5 | Checker written in prom; Rust stays as the runtime kernel ✓ (`selfhost/`: gives the same `prom check --json` document as the Rust checker on every fixture; `prom check` still runs the Rust one) |
| M6 | `prom check --selfhost` ✓: the lexer, parser and checker written in prom are built into `prom` and check any project, syntax errors included, with the same output and exit code as `prom check`; `--selfhost=compare` runs both and prints any difference (CI runs it on every example and on `selfhost/`). Since M9 T55 the front end written in prom is the default for every command that reads a program, and since M9 T62 the only one: the Rust lexer, parser and checker are gone |
| M9 | Typed compilation ([spec/typed.md](spec/typed.md)): flows lowered to a typed IR with fixed layouts and moves, run as machine code (Cranelift) or on a typed virtual machine; the typed engines are the default ✓ (`prom check --selfhost --no-cache selfhost`: 0.21 s on the old virtual machine, now 0.09 s on native code, which the release binaries use on every platform, and 0.16 s on the typed virtual machine); reuse and inlining next |

Trace and replay ([spec/trace.md](spec/trace.md)) are in place: `prom run` saves a trace of each run, `prom replay` reproduces it without the AI.

## Try it

Install with one command, no Rust needed (macOS and Linux):

```sh
curl -fsSL https://promlang.dev/install.sh | sh
```

On Windows, in PowerShell:

```powershell
irm https://promlang.dev/install.ps1 | iex
```

The installer downloads the latest [release](https://github.com/promlang/prom/releases), checks its SHA-256 checksum, and puts `prom` and both providers in `~/.prom/bin` (set `PROM_HOME` to choose another place, `PROM_VERSION` to pick a version). It never uses sudo. To uninstall, delete `~/.prom`.

Then, in a copy of this repository:

```sh
prom check examples/reply/reply.prom
```

Or build from source with Rust:

```sh
cargo build --release
./target/release/prom check examples/reply/reply.prom          # one file, no setup
./target/release/prom test examples/support --offline          # tests, no AI calls
./target/release/prom run examples/reply/reply.prom "Is size M still in stock?"
./target/release/prom trace examples/reply/.prom-traces/<file>.json   # what the AI saw and cost
./target/release/prom replay examples/reply/.prom-traces/<file>.json  # the same run, no AI calls
```

To use a flow as the backend of an app, serve it over HTTP ([spec/serve.md](spec/serve.md)):

```sh
prom serve examples/reply/reply.prom        # listening on http://127.0.0.1:8080
curl -s localhost:8080/                     # the flows, with their inputs and result as JSON Schema
curl -s --json '{"message": "Is size M in stock?"}' localhost:8080/flows/reply
```

The core has no AI client in it. Asking the AI is the job of a provider, a separate package you install only if you need it ([spec/providers.md](spec/providers.md)). Two are maintained here: `providers/anthropic` (the Claude API, needs `ANTHROPIC_API_KEY`) and `providers/claude-code` (Claude Code on your computer, no key). `cargo build` builds both, and `prom` finds them next to itself; `prom run` uses the first one that is ready.

```
project examples/support (prom.toml)
/billing
  flow handle       ai     asks: assess, response
/bugs
  flow handle       ai     asks: summary
/support
  flow handle       ai     asks: topic, faq_reply  tests: 3 (2 offline)
ok: 0 errors, 0 warnings
```

Every command that reads a program (`prom check`, `run`, `test`, `serve`, `replay`, `build`, `fmt`, `tokens`, `ast` and the editor server) reads and checks it with the lexer, parser and checker written in prom ([`selfhost/`](selfhost/), compiled into `prom` when it is built). The Rust lexer, parser and checker they replaced, with exactly the same output, were removed after prom 0.16, with `--rust-frontend` and `PROM_FRONTEND` ([spec/typed.md](spec/typed.md) §6.62).

`prom check` never calls the AI and never reads prompt text. It checks the structure: names and types, whether modules and documents can be found, whether `when` handles every answer, whether every path through a flow ends, whether optional values are checked before use, and whether tests refer to real questions. Error codes are listed in [`spec/errors.md`](spec/errors.md). `prom check --json` prints the same problems and summary as one JSON document for tools ([`spec/diagnostics.md`](spec/diagnostics.md)).

## Repository layout

- [`spec/core.md`](spec/core.md): core specification (spec version 0.1)
- [`spec/stability.md`](spec/stability.md): what stays compatible during 0.x, how breaking changes are made, and reserved words
- [`spec/cheatsheet.md`](spec/cheatsheet.md): quick reference
- [`spec/errors.md`](spec/errors.md): `prom check` error codes, and what a run says when it stops
- [`spec/providers.md`](spec/providers.md): how prom talks to AI providers
- [`spec/trace.md`](spec/trace.md): trace files, `prom trace` and `prom replay`
- [`spec/serve.md`](spec/serve.md): `prom serve`, the flows of a project over HTTP
- [`spec/tokens.md`](spec/tokens.md): the `prom tokens` JSON format, and the lexing rules
- [`spec/ast.md`](spec/ast.md): the `prom ast` JSON parse tree, and the parsing rules
- [`spec/system.md`](spec/system.md): design of the system layer (bytes, files, processes, tasks and channels, sockets, `unsafe`, permissions, the build cache); not built yet
- [`spec/diagnostics.md`](spec/diagnostics.md): the `prom check --json` diagnostics and project summary, the reference for checking another checker against this one
- [`CHANGELOG.md`](CHANGELOG.md): what each release contains
- [`src/`](src/): the compiler and runtime, in Rust
- [`editors/`](editors/): editor support; `prom lsp` is the language server ([setup](editors/README.md))
- [`providers/`](providers/): AI providers, each a separate package
- [`playground/`](playground/): the browser playground at [promlang.dev/play](https://promlang.dev/play/), compiled to WebAssembly; its `tokens()` colors code with the real lexer
- [`editors/vscode/`](editors/vscode/): VS Code extension with a TextMate grammar (prompt blocks, keywords, contextual words, strings)
- [`tests/fixtures/errors/`](tests/fixtures/errors/): files that are wrong on purpose; each declares the error codes it must produce
- [`examples/`](examples/): every example in one line each ([list](examples/README.md)); with their code at [promlang.dev/examples](https://promlang.dev/examples/)
- [`examples/reply/`](examples/reply/): reply to a customer message; one file, basic keywords only
- [`examples/shop/`](examples/shop/): answer customers from your own price list (`with prices` reads `prices.md`)
- [`examples/support/`](examples/support/): route support tickets across several files, prompts in more than one language
- [`examples/invoice/`](examples/invoice/): read an invoice; AI extraction mixed with fixed checks
- [`examples/review/`](examples/review/): ask three questions at the same time with `together`

Website: [promlang.dev](https://promlang.dev)

## License

prom is licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.
