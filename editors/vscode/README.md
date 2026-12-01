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
code --install-extension prom-0.2.0.vsix
```

## Develop

The grammar is `syntaxes/prom.tmLanguage.json`. `npm test` checks that it is
valid and runs the annotated samples in `tests/` with
[vscode-tmgrammar-test](https://github.com/PanAeon/vscode-tmgrammar-test):
each `# ^^^ scope` line under a line of code says which scope those
characters must have (or, with `- scope`, must not have).

The playground at [promlang.dev/play](https://promlang.dev/play/) colors
code with prom's own lexer instead of this grammar; both follow the same
rules. To check that they still agree, build the playground
(`playground/build.sh`, which leaves the module in `target/playground`) and
run

```sh
npm run compare-lexer                      # examples/, tests/fixtures/, tests/
npm run compare-lexer -- path/to/file.prom
npm run compare-lexer -- --js path/to/prom_playground.js
```

It colors each file both ways and prints every line where the grammar and
the lexer disagree on a character.

## Known limits

A TextMate grammar reads one line at a time, so a few things are not shown
exactly as prom reads them. `tests/lexer.prom` records each of them.

- An `ask` header split over several lines inside brackets does start a
  prompt block, but only if the lines that continue the header are indented
  deeper than `ask` (a line that starts with the closing bracket may be at
  the level of `ask`). prom ignores indentation inside brackets; the grammar
  cannot, because it needs the indentation of the `ask` line to find where
  the prompt ends.
- A contextual word is recognized from the words right around it, so an
  unusual line can show one as a name, or the other way round. For
  example, in `finish with set as text` the grammar shows `as` and `text`
  as a contextual word and a type; prom's highlighter does not, since `set`
  is a keyword and not a name.
- `run` (and its `with`) counts as a word of the language at the start of a
  line or a value, after `(`, `[`, `,`, `:`, `and`, `or`, `not`, `is`, `if`,
  `to`, `with` or `in`, like in prom's highlighter. The grammar checks the
  word before `run` by its spelling only, so `to`, `with` and `in` count
  there even where they are plain names.
- A combining mark at the start of a name is marked as an error. prom
  accepts the few combining marks that Unicode counts as letters (some
  vowel signs of Indic scripts, for example) there.

## License

MIT or Apache-2.0, at your option, like the rest of prom.
