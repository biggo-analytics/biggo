// What the extension does in VS Code, asked for the way VS Code itself asks. `test/run.js` starts it.
const assert = require("assert");
const fs = require("fs");
const path = require("path");
const vscode = require("vscode");

const ask = (command, ...args) => vscode.commands.executeCommand(command, ...args);

// Asks until there is an answer: the server has to start, and to look at the files.
async function until(what, find) {
  const end = Date.now() + 60000;
  for (;;) {
    const found = await find();
    if (found) return found;
    if (Date.now() > end) throw new Error(`there is no ${what}`);
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
}

const folder = () => vscode.workspace.workspaceFolders[0].uri;

async function open(name) {
  const file = vscode.Uri.joinPath(folder(), name);
  const document = await vscode.workspace.openTextDocument(file);
  await vscode.window.showTextDocument(document);
  assert.strictEqual(document.languageId, "biggo");
  return document;
}

// The place of `word` in a file, `after` characters from where it begins.
function at(document, word, after = 1) {
  const offset = document.getText().indexOf(word);
  assert.notStrictEqual(offset, -1, `${word} is not in ${document.fileName}`);
  return document.positionAt(offset + after);
}

const tests = {
  async "errors are shown while the text is written"() {
    const document = await open("broken.bgo");
    const errors = () => vscode.languages.getDiagnostics(document.uri);
    await until("error", () => errors().length > 0);
    const [error] = errors();
    assert.strictEqual(error.message, "undefined name `cuont_of`; did you mean `count_of`?");
    assert.strictEqual(document.getText(error.range), "cuont_of");
    const mended = new vscode.WorkspaceEdit();
    mended.replace(document.uri, error.range, "count_of");
    await vscode.workspace.applyEdit(mended);
    await until("end of the error", () => errors().length === 0);
  },

  async "a name shows its declaration"() {
    const document = await open("main.bgo");
    const place = at(document, "with_tax(");
    const hovers = await until("hover", async () => {
      const found = await ask("vscode.executeHoverProvider", document.uri, place);
      return found.length > 0 && found;
    });
    const text = hovers[0].contents.map((content) => content.value).join("\n");
    assert.match(text, /fn with_tax\(amount: float, rate: float = 0\.07\) -> float/);
    assert.match(text, /With the tax of today\./);

    const [found] = await ask("vscode.executeDefinitionProvider", document.uri, place);
    const uri = found.targetUri || found.uri;
    assert.strictEqual(path.basename(uri.fsPath), "tax.bgo");
    assert.strictEqual((found.targetSelectionRange || found.range).start.line, 1);
  },

  async "the columns at the cursor are offered"() {
    const document = await open("main.bgo");
    const place = at(document, "sum(amount", "sum(".length);
    const list = await ask("vscode.executeCompletionItemProvider", document.uri, place);
    const labels = list.items.map((item) => item.label.label || item.label);
    for (const column of ["region", "qty", "price", "amount"]) {
      assert.ok(labels.includes(column), `${column} is not among ${labels.slice(0, 20)}`);
    }
  },

  async "the arguments of a call are shown"() {
    const document = await open("main.bgo");
    const place = at(document, "with_tax(", "with_tax(".length);
    const help = await ask("vscode.executeSignatureHelpProvider", document.uri, place, "(");
    const label = "with_tax(amount: float, rate: float = 0.07) -> float";
    assert.strictEqual(help.signatures[0].label, label);
    assert.strictEqual(help.activeParameter, 0);
  },

  async "a pipeline shows the columns of its steps"() {
    const document = await open("main.bgo");
    const whole = new vscode.Range(0, 0, document.lineCount, 0);
    const hints = await ask("vscode.executeInlayHintProvider", document.uri, whole);
    const text = (label) => (typeof label === "string" ? label : label.map((part) => part.value).join(""));
    const labels = hints.map((hint) => text(hint.label));
    assert.deepStrictEqual(labels, ["{..., amount: float}", "{region: string, total: float}"]);
    const settings = vscode.workspace.getConfiguration("editor", document);
    assert.strictEqual(settings.get("inlayHints.maximumLength"), 100);
    assert.strictEqual(settings.get("tabSize"), 2);
  },

  async "a file is listed by what it declares"() {
    const document = await open("main.bgo");
    const symbols = await ask("vscode.executeDocumentSymbolProvider", document.uri);
    assert.deepStrictEqual(symbols.map((symbol) => symbol.name), ["Sale", "sales", "best"]);
    const fields = symbols[0].children.map((field) => field.name);
    assert.deepStrictEqual(fields, ["region", "qty", "price"]);
  },

  async "a name changes in all files"() {
    const document = await open("main.bgo");
    const place = at(document, "with_tax(");
    const uses = await ask("vscode.executeReferenceProvider", document.uri, place);
    const files = uses.map((use) => path.basename(use.uri.fsPath)).sort();
    assert.deepStrictEqual(files, ["main.bgo", "tax.bgo", "tax_test.bgo"]);

    const rename = "vscode.executeDocumentRenameProvider";
    await assert.rejects(ask(rename, document.uri, place, "count"), /built-in function/);
    const edit = await ask(rename, document.uri, place, "taxed");
    assert.strictEqual(edit.size, 3);
    assert.ok(await vscode.workspace.applyEdit(edit));
    assert.ok(document.getText().includes("derive(amount = taxed(qty * price))"));
    const other = await open("tax_test.bgo");
    assert.ok(other.getText().includes("assert_eq(taxed(100.0"), other.getText());
    assert.deepStrictEqual(vscode.languages.getDiagnostics(document.uri), []);
  },

  async "a file is formatted"() {
    const document = await open("broken.bgo");
    const messy = new vscode.WorkspaceEdit();
    messy.insert(document.uri, new vscode.Position(0, 0), "let   x=1\n");
    await vscode.workspace.applyEdit(messy);
    await ask("editor.action.formatDocument");
    await until("formatted text", () => document.getText().startsWith("let x = 1\n"));
  },

  // The programs write files, which tell that they ran. The new name of the function is not on the
  // disk yet, so they can only run if the commands save all files first.
  async "the commands run biggo in a terminal"() {
    await open("main.bgo");
    const written = (name) => {
      const file = path.join(folder().fsPath, name);
      return fs.existsSync(file) && fs.readFileSync(file, "utf8");
    };
    await ask("biggo.runFile");
    assert.strictEqual(await until("ran.txt", () => written("ran.txt")), "north");
    await ask("biggo.runTests");
    assert.strictEqual(await until("tested.txt", () => written("tested.txt")), "tested");
  },

  async "the server starts again"() {
    await ask("biggo.restartServer");
    const document = await open("main.bgo");
    const symbols = () => ask("vscode.executeDocumentSymbolProvider", document.uri);
    await until("answer", async () => ((await symbols()) || []).length === 3);
  },
};

exports.run = async () => {
  console.log(`VS Code ${vscode.version}`);
  for (const [name, test] of Object.entries(tests)) {
    try {
      await test();
    } catch (error) {
      console.error(`FAILED ${name}`);
      throw error;
    }
    console.log(`ok ${name}`);
  }
};
