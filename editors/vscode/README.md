# prom for Visual Studio Code

Syntax highlighting for [prom](https://promlang.dev), the programming
language for the AI era. In prom, the structure is code and the prompts are
free text, and the editor shows the difference:

```prom
flow reply message as text, gives text:

    ask kind, answer is one of question, complaint, spam:
        Is this customer message a question, a complaint, or spam?
        When in doubt, say question.

    when kind is question:
        ask response, answer is text:
            Answer the customer's question briefly and warmly.
        finish with response

    otherwise:
        stop with "Not a question: pass it to a person"
```

## What it does

- **Prompt blocks.** The indented text under an `ask ...:` line is read by
  prom as one verbatim prompt, and it is highlighted as one: words like
  `when`, `finish` or `stop` inside it are plain text, and so are `#`, `"`
  and `\`. The block ends where the indentation returns to the level of the
  `ask` line, exactly as in [`spec/tokens.md`](https://github.com/promlang/prom/blob/main/spec/tokens.md) §5.
- **Keywords** (`flow`, `ask`, `when`, `finish`, ...), the words reserved for
  later (`break`, `ensure`, `wait`, shown as errors), and **contextual words**
  (`as`, `gives`, `answer is one of`, `with`, `to`, `for each ... in`,
  `hand over to`, ...) only in the positions where prom reads them as such:
  `set with to 3` keeps `with` a plain name.
- **Strings** with their escapes (`\"`, `\\`, `\n`, `\t`, `\r`, `\u{1F600}`);
  unknown escapes are marked. A `\` at the end of a line continues the
  string on the next line, as in prom.
- **Numbers** (`1_000`, `2.50`), **comments** (`#`), built-in types after
  `as`, `gives`, `answer is` and `list of`.
- Comment toggling with `#`, bracket matching, and one more level of
  indentation after a line that ends with `:`. Files use 4 spaces, the way
  prom expects.

## Install

The extension is not on the Marketplace yet. Build it from the repository:

```sh
cd editors/vscode
npm ci
npx @vscode/vsce package --no-dependencies
code --install-extension prom-0.1.0.vsix
```

## Develop

The grammar is `syntaxes/prom.tmLanguage.json`. `npm test` checks that it is
valid and runs the annotated samples in `tests/` with
[vscode-tmgrammar-test](https://github.com/PanAeon/vscode-tmgrammar-test):
each `# ^^^ scope` line under a line of code says which scope those
characters must have (or, with `- scope`, must not have).

The playground at [promlang.dev/play](https://promlang.dev/play/) colors
code with prom's own lexer instead of this grammar; both follow the same
rules.

## Known limits

A TextMate grammar reads one line at a time, so two things prom allows are
not shown exactly:

- an `ask` header split over several lines inside brackets does not start a
  prompt block;
- a contextual word is recognized from the words right around it, so an
  unusual line can show one as a name, or the other way round.

## License

MIT or Apache-2.0, at your option, like the rest of prom.
