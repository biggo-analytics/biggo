// Packs this extension, installs it in VS Code, opens a copy of the programs in `test/shop`, and runs
// `test/suite.js` there. `biggo` has to be on the PATH.
//
//   npm ci
//   npm test                # on a computer without a screen: xvfb-run -a npm test
//
// VSCODE_VERSION names another version of VS Code than the newest, such as 1.82.0.
const { execFileSync } = require("child_process");
const fs = require("fs");
const os = require("os");
const path = require("path");
const { runTests, runVSCodeCommand } = require("@vscode/test-electron");

async function main() {
  const version = process.env.VSCODE_VERSION || "stable";
  const work = fs.mkdtempSync(path.join(os.tmpdir(), "biggo-vscode-"));
  // The settings and extensions of whoever runs this stay out of it.
  const own = ["user-data-dir", "extensions-dir"].map((name) => `--${name}=${path.join(work, name)}`);

  const packed = path.join(work, "biggo-vscode.vsix");
  const pack = [require.resolve("@vscode/vsce/vsce"), "package", "--skip-license", "--out", packed];
  execFileSync(process.execPath, pack, { cwd: path.join(__dirname, ".."), stdio: "inherit" });
  await runVSCodeCommand(["--install-extension", packed, ...own], { version });

  const shop = path.join(work, "shop");
  fs.cpSync(path.join(__dirname, "shop"), shop, { recursive: true });
  await runTests({
    version,
    // VS Code runs tests only for an extension in a folder: this one is empty.
    extensionDevelopmentPath: path.join(__dirname, "host"),
    extensionTestsPath: path.join(__dirname, "suite.js"),
    launchArgs: [shop, ...own],
  });
  fs.rmSync(work, { recursive: true, force: true });
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
