# biggo for VS Code

Editor support for biggo programs (`.bgo` files):

- syntax highlighting, bracket matching, and `//` comment toggling
- errors as you type, from the same checker that `biggo check` runs
- on hover, in a file with errors too: how a name is declared, with its type — for a table, its
  columns — and the comment above it, what the reference says about a built-in function, and the
  type of any other expression
- beside a pipeline, the columns that come out of each step (inlay hints)
- **Go to Definition**, **Find All References** and **Rename Symbol** for variables, functions,
  parameters, types and named imports, across the files that import one another. A new name that
  would change what a program means is refused
- the arguments of a function while its call is being written, and the outline of the file
- completion as you type, also on a line that is not finished: the columns of the table at
  that point in a pipeline (those that `derive`, `agg` and `join` gave it among them), the
  fields of a record after `.`, the variables, functions and types in scope, the built-in
  functions, and the keywords — columns, fields, variables and functions with their types, and
  with what the comment above them or the reference says
- **Format Document**, with the formatter behind `biggo fmt`
- commands: **biggo: Run File**, **biggo: Explain Query Plans of File**, **biggo: Run Tests**,
  **biggo: Restart Language Server**

Highlighting comes from a grammar in this extension. Everything else comes from the language
server built into the `biggo` executable (`biggo lsp`), so the editor and the command line
always agree.

## Install

The extension needs `biggo` itself. [Install a release](../../README.md#getting-started), or build
it from the root of this repository and put it on your `PATH`:

```sh
cargo build --release
cp target/release/biggo ~/.local/bin/     # or anywhere on PATH
```

Then package and install the extension:

```sh
cd editors/vscode
npm install
npx vsce package --allow-missing-repository --skip-license
code --install-extension biggo-0.1.0.vsix
```

To try it without installing, open this folder in VS Code and press `F5`: a second window
opens with the extension loaded.

## Settings

| Setting      | Default | Meaning                                                        |
| ------------ | ------- | -------------------------------------------------------------- |
| `biggo.path` | `biggo` | The executable to run: a full path, or a name found on `PATH`. |

biggo files use two-space indentation, which the extension sets for the language.

## Other editors

Any editor that speaks the Language Server Protocol can use `biggo lsp`; it talks over
standard input and output. The server wants the whole text of a file on every change (full
document sync). It sends diagnostics and answers requests for hover, completion, signature help,
definition, references, highlights, rename, document symbols, inlay hints and formatting.

Neovim 0.11 or later:

```lua
vim.filetype.add({ extension = { bgo = "biggo" } })
vim.lsp.config("biggo", {
  cmd = { "biggo", "lsp" },
  filetypes = { "biggo" },
  root_markers = { ".git" },
})
vim.lsp.enable("biggo")
```

Helix, in `~/.config/helix/languages.toml`:

```toml
[language-server.biggo]
command = "biggo"
args = ["lsp"]

[[language]]
name = "biggo"
scope = "source.biggo"
file-types = ["bgo"]
comment-token = "//"
indent = { tab-width = 2, unit = "  " }
language-servers = ["biggo"]
```

## Working on the grammar

`syntaxes/biggo.tmLanguage.json` lists the built-in functions by name. A test in the
compiler (`cargo test -p biggo-types`) fails if a built-in is missing from it.

`test/tokens.js` runs the grammar through the engine VS Code uses and prints the scopes of
each token, so a change can be checked without opening an editor:

```sh
npm install --no-save vscode-textmate vscode-oniguruma
node test/tokens.js ../../testdata/sales.bgo         # every token and its scopes
node test/tokens.js ../../testdata/sales.bgo plain   # the words that got no scope
```
