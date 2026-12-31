"""Tries the settings that docs/07-tools.md gives for other editors, in those editors.

usage: python3 editors/try.py neovim NVIM
       python3 editors/try.py helix HX

NVIM and HX are the executables of the editors, and `biggo` has to be on the PATH. What whoever runs
this has set up for them is neither read nor changed: the settings go into a folder of their own."""

import fcntl
import os
import pathlib
import pty
import re
import select
import shutil
import struct
import subprocess
import sys
import tempfile
import termios
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent
SECONDS = 60

# The same requests as those of editors/vscode/test/suite.js, made the way that Neovim makes them.
NEOVIM = r"""
local function expect(what, test)
  if not vim.wait(20000, test, 50) then
    io.stderr:write("there is no " .. what .. "\n")
    vim.cmd("cquit")
  end
end
local function text()
  return table.concat(vim.api.nvim_buf_get_lines(0, 0, -1, true), "\n")
end
local function edit(name)
  vim.cmd.edit(name)
  expect("server for " .. name, function() return #vim.lsp.get_clients({ bufnr = 0 }) == 1 end)
end

edit("broken.bgo")
expect("error", function() return #vim.diagnostic.get(0) == 1 end)
local message = vim.diagnostic.get(0)[1].message
expect("message as expected: " .. message, function()
  return message == "undefined name `cuont_of`; did you mean `count_of`?"
end)
vim.api.nvim_buf_set_lines(0, 0, 1, true, { "let   count_of=1" })
vim.lsp.buf.format()
expect("formatted text", function() return vim.startswith(text(), "let count_of = 1\n") end)
vim.cmd.write()

edit("main.bgo")
expect("hints", function() return #vim.lsp.inlay_hint.get({ bufnr = 0 }) == 2 end)
vim.fn.search("with_tax(")
vim.lsp.buf.definition()
expect("way to the declaration", function()
  return vim.endswith(vim.api.nvim_buf_get_name(0), "lib/tax.bgo")
end)
vim.cmd.buffer("main.bgo")
vim.fn.search("with_tax(")
vim.lsp.buf.rename("taxed")
expect("new name", function() return text():find("amount = taxed(qty * price)", 1, true) end)
vim.cmd("qall!")
"""


def settings(language: str) -> list:
    """The blocks of `language` in the section about other editors."""
    page = (ROOT / "docs/07-tools.md").read_text(encoding="utf-8")
    section = page[page.index("### Other editors") :]
    return re.findall(rf"^```{language}\n(.*?)^```", section, re.M | re.S)


def neovim(editor: str, work: pathlib.Path, env: dict) -> None:
    folder = work / "config/nvim"
    folder.mkdir(parents=True)
    [init] = settings("lua")
    (folder / "init.lua").write_text(init, encoding="utf-8")
    (work / "requests.lua").write_text(NEOVIM, encoding="utf-8")
    command = [editor, "--headless", "-c", f"luafile {work}/requests.lua"]
    done = subprocess.run(command, cwd=work / "shop", env=env, timeout=SECONDS, stdin=subprocess.DEVNULL)
    if done.returncode != 0:
        sys.exit("Neovim did not do what it should")


class Screen:
    """A program that is run in a terminal, and what stands on its screen."""

    ROWS, COLUMNS = 40, 160
    # An order to the terminal, such as a move of the cursor, or a character.
    PARTS = re.compile(
        r"\x1b\[([0-?]*)[ -/]*([@-~])"
        r"|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)"
        r"|\x1b[()].|\x1b[^\[\]()]"
        r"|([^\x1b])"
    )

    def __init__(self, command: list, folder: pathlib.Path, env: dict):
        self.terminal, program = pty.openpty()
        size = struct.pack("HHHH", self.ROWS, self.COLUMNS, 0, 0)
        fcntl.ioctl(program, termios.TIOCSWINSZ, size)
        self.process = subprocess.Popen(
            command, cwd=folder, env=env, stdin=program, stdout=program, start_new_session=True
        )
        os.close(program)
        self.cells = {}
        self.at = (1, 1)
        self.left = b""

    def draw(self) -> None:
        """Takes what the program has written, as far as it is whole."""
        written = self.left + os.read(self.terminal, 65536)
        whole = written.decode("utf-8", "ignore")
        end = 0
        for part in self.PARTS.finditer(whole):
            if part.start() != end:
                break
            end = part.end()
            order, kind, letter = part.groups()
            row, column = self.at
            if kind == "H":
                row, column = (int(place or 1) for place in (order or "1;1").split(";"))
            elif kind == "J":
                self.cells = {}
            elif letter and letter.isprintable():
                self.cells[row, column] = letter
                column += 1
            self.at = (row, column)
        self.left = written[len(whole[:end].encode()) :]

    def text(self) -> str:
        rows = range(1, self.ROWS + 1)
        columns = range(1, self.COLUMNS + 1)
        lines = ("".join(self.cells.get((row, at), " ") for at in columns) for row in rows)
        return "\n".join(line.rstrip() for line in lines)

    def expect(self, wanted: str) -> None:
        """Waits until `wanted` stands on the screen."""
        end = time.time() + SECONDS
        while wanted not in self.text():
            if time.time() > end:
                self.process.kill()
                sys.exit(f"`{wanted}` is not on the screen:\n{self.text()}")
            if select.select([self.terminal], [], [], 0.2)[0]:
                self.draw()

    def write(self, keys: str) -> None:
        os.write(self.terminal, keys.encode())


def helix(editor: str, work: pathlib.Path, env: dict) -> None:
    folder = work / "config/helix"
    folder.mkdir(parents=True)
    [languages, config] = settings("toml")
    (folder / "languages.toml").write_text(languages, encoding="utf-8")
    (folder / "config.toml").write_text(config, encoding="utf-8")
    screen = Screen([editor, "broken.bgo:2"], work / "shop", env)
    screen.expect("undefined name `cuont_of`; did you mean `count_of`?")
    screen.write(":open main.bgo\r")
    screen.expect("{region: string, total: float}")
    screen.write("/with_tax\\(\r")
    screen.expect("1 sel  8:30")
    screen.write("gd")
    screen.expect("// With the tax of today.")
    # The name stands in the line that asks for the new one: Ctrl-U clears it.
    screen.write(" r")
    screen.expect("rename-to:")
    screen.write("\x15taxed\r")
    screen.expect("fn taxed(amount: float")
    screen.process.kill()
    screen.process.wait()


def main() -> None:
    editor, executable = sys.argv[1:]
    work = pathlib.Path(tempfile.mkdtemp(prefix="biggo-editor-")).resolve()
    shutil.copytree(ROOT / "editors/vscode/test/shop", work / "shop")
    env = {**os.environ, "HOME": str(work), "TERM": "xterm-256color"}
    for kind in ["config", "data", "state", "cache"]:
        env[f"XDG_{kind.upper()}_HOME"] = str(work / kind)
    {"neovim": neovim, "helix": helix}[editor](os.path.abspath(executable), work, env)
    shutil.rmtree(work)
    print(f"{editor}: the settings work")


main()
