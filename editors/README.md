# Editor support

## Language server

`prom lsp` runs a language server (the Language Server Protocol, over stdin
and stdout). It comes with the `prom` binary; there is nothing else to
install. Any editor with an LSP client can use it.

What it does:

- **Problems as you type.** The same errors and warnings as `prom check`,
  with their codes (`E0260`, `W0280`, ...), labels and notes. Unsaved text in
  the editor is checked, not the file on disk. The whole project is loaded,
  so names from other files resolve. Without `prom.toml`, a file is reported
  on together with the modules it uses, like `prom check <file>`.
- **Go to definition** of flows (`run x`, `hand over to billing.handle`),
  questions (a name set by `ask`, and the names in `pretend` and
  `expect steps`), record and choice types, inputs, fields, the answers of a
  choice (`when topic is billing`), and documents (`with faq` opens
  `faq.md`).
- **Hover**: the type of a name, the answer shape of a question (with the
  fields of a record answer), and the signature of a flow.
- **Document symbols**: flows with their questions, types, documents and
  tests, for an outline view.
- **Completion**: keywords, names in scope, fields after `x.`, flows after
  `run` and `hand over to`, types after `answer is`, documents after `with`,
  and the answers of a choice after `when x is `.

The server needs `prom` on your `PATH`, or the full path to it in the
settings below.

`prom lsp` reads and checks with the front end written in prom
(`selfhost/`, compiled into `prom`), as `prom check` does, and publishes
and answers exactly what the Rust front end does. `prom lsp
--rust-frontend`, `PROM_FRONTEND=rust` or `{"selfhost": false}` as the
client's `initializationOptions` use the Rust lexer, parser and checker
instead: they are kept for one release, as a fallback
([spec/typed.md](../spec/typed.md) §6.55).

### VS Code

The prom extension in [`vscode/`](vscode/) starts the server for you. To
start it from another extension, run the command `prom` with the argument
`lsp` for `.prom` files, for example with `vscode-languageclient`:

```ts
import { LanguageClient } from "vscode-languageclient/node";

const client = new LanguageClient(
  "prom",
  "prom",
  { command: "prom", args: ["lsp"] },
  { documentSelector: [{ scheme: "file", language: "prom" }] },
);
client.start();
```

### Neovim (0.11 or later)

In `init.lua`:

```lua
vim.filetype.add({ extension = { prom = "prom" } })

vim.lsp.config("prom", {
  cmd = { "prom", "lsp" },
  filetypes = { "prom" },
  root_markers = { "prom.toml", ".git" },
})
vim.lsp.enable("prom")
```

### Helix

In `~/.config/helix/languages.toml` (or `.helix/languages.toml` in a
project):

```toml
[language-server.prom]
command = "prom"
args = ["lsp"]

[[language]]
name = "prom"
scope = "source.prom"
file-types = ["prom"]
roots = ["prom.toml"]
comment-token = "#"
indent = { tab-width = 4, unit = "    " }
language-servers = ["prom"]
```

### Notes

- Positions are sent in UTF-16 code units, the LSP default, so columns are
  right in lines with Vietnamese text or emoji.
- The server checks again about 80 ms after you stop typing. Checking a
  lone file of 2,000 lines again takes about 6 ms (2 ms with the Rust front
  end); the largest file in this repository (`selfhost/parser.prom`, about
  3,000 lines) with its project of 8 files, about 36 ms (10 ms).
- Files that are not saved anywhere yet (an "untitled" buffer) are not
  checked: save the file once first.
