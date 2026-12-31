// Starts `biggo lsp` for biggo files, and adds commands that run the file being edited.

const vscode = require("vscode");
const { LanguageClient } = require("vscode-languageclient/node");

let client;
let terminal;

function executable() {
  return vscode.workspace.getConfiguration("biggo").get("path") || "biggo";
}

function startClient() {
  // The client speaks over standard input and output unless it is told otherwise.
  const serverOptions = { command: executable(), args: ["lsp"] };
  const clientOptions = {
    documentSelector: [{ scheme: "file", language: "biggo" }],
  };
  client = new LanguageClient("biggo", "biggo", serverOptions, clientOptions);
  return client.start().catch((error) => {
    vscode.window.showErrorMessage(
      `Cannot start the biggo language server with \`${executable()} lsp\`: ${error.message}. ` +
        "Install biggo, or set `biggo.path` to the executable."
    );
  });
}

async function stopClient() {
  const running = client;
  client = undefined;
  if (running) {
    await running.stop().catch(() => {});
  }
}

// A path or program name as one word of a shell command.
function quoted(word) {
  return /^[\w@%+=:,./-]+$/.test(word) ? word : `"${word.replace(/(["\\$`])/g, "\\$1")}"`;
}

// Runs `biggo <args>` in a terminal that is kept for the next run.
function runInTerminal(args) {
  if (!terminal || terminal.exitStatus !== undefined) {
    terminal = vscode.window.createTerminal("biggo");
  }
  terminal.show(true);
  terminal.sendText([executable(), ...args].map(quoted).join(" "));
}

// Saves the biggo files that have changed: a program reads the ones that it imports from the disk.
async function saveFiles() {
  const changed = vscode.workspace.textDocuments.filter(
    (document) => document.languageId === "biggo" && document.isDirty && !document.isUntitled
  );
  const saved = await Promise.all(changed.map((document) => document.save()));
  return saved.every(Boolean);
}

// Runs `biggo <command>` on the file being edited.
async function runOnFile(command) {
  const editor = vscode.window.activeTextEditor;
  if (!editor || editor.document.languageId !== "biggo") {
    vscode.window.showInformationMessage("Open a biggo file first.");
    return;
  }
  if (editor.document.isUntitled || !(await saveFiles())) {
    vscode.window.showInformationMessage("Save the file to run it.");
    return;
  }
  runInTerminal([command, editor.document.uri.fsPath]);
}

function activate(context) {
  context.subscriptions.push(
    vscode.commands.registerCommand("biggo.runFile", () => runOnFile("run")),
    vscode.commands.registerCommand("biggo.explainFile", () => runOnFile("explain")),
    vscode.commands.registerCommand("biggo.runTests", async () => {
      await saveFiles();
      const folder = vscode.workspace.workspaceFolders?.[0];
      runInTerminal(folder ? ["test", folder.uri.fsPath] : ["test"]);
    }),
    vscode.commands.registerCommand("biggo.restartServer", async () => {
      await stopClient();
      await startClient();
    }),
    // A new `biggo.path` takes effect at once.
    vscode.workspace.onDidChangeConfiguration(async (event) => {
      if (event.affectsConfiguration("biggo.path")) {
        await stopClient();
        await startClient();
      }
    })
  );
  return startClient();
}

function deactivate() {
  return stopClient();
}

module.exports = { activate, deactivate };
