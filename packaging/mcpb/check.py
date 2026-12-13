"""Checks an MCP bundle (.mcpb) of scantailor-mcp the way Claude Desktop uses it: the files in
it, its manifest, and the server started with the command and arguments of the manifest, with
two folders picked by the user.

    python3 packaging/mcpb/check.py <bundle.mcpb>
"""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

FOLDERS = "${user_config.allowed_directories}"


def fail(message):
    sys.exit(f"{sys.argv[1]}: {message}")


def unpack(bundle, dest):
    """Extracts the bundle and restores the Unix permissions stored in it."""
    with zipfile.ZipFile(bundle) as z:
        names = z.namelist()
        for name in names:
            if "\\" in name:
                fail(f"{name!r}: a path with backslashes")
        z.extractall(dest)
        for info in z.infolist():
            mode = (info.external_attr >> 16) & 0o777
            if mode and os.name != "nt":
                os.chmod(dest / info.filename, mode)
        modes = {i.filename: (i.external_attr >> 16) & 0o777 for i in z.infolist()}
    return names, modes


class Server:
    def __init__(self, command):
        self.proc = subprocess.Popen(
            command,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            encoding="utf-8",
        )
        self.next_id = 0

    def request(self, method, params=None):
        self.next_id += 1
        msg = {"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params or {}}
        self.proc.stdin.write(json.dumps(msg) + "\n")
        self.proc.stdin.flush()
        while True:
            line = self.proc.stdout.readline()
            if not line:
                fail(f"the server ended before answering {method}")
            reply = json.loads(line)
            if reply.get("id") == self.next_id:
                if "error" in reply:
                    fail(f"{method}: {reply['error']}")
                return reply["result"]

    def call(self, tool, arguments):
        """The text of a tool's result, and whether it is an error."""
        result = self.request("tools/call", {"name": tool, "arguments": arguments})
        return result["content"][0]["text"], result.get("isError", False)

    def close(self):
        self.proc.stdin.close()
        if self.proc.wait(timeout=30) != 0:
            fail(f"the server ended with code {self.proc.returncode}")


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    tmp = Path(tempfile.mkdtemp(prefix="mcpb-check-"))
    try:
        check(tmp)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def check(tmp):
    names, modes = unpack(sys.argv[1], tmp / "bundle")
    root = tmp / "bundle"
    manifest = json.loads((root / "manifest.json").read_text(encoding="utf-8"))
    left = re.findall(r"@[A-Z]+@", json.dumps(manifest))
    if left:
        fail(f"placeholders left in the manifest: {left}")

    server = manifest["server"]
    entry = server["entry_point"]
    for name in (entry, manifest["icon"], "LICENSE.txt"):
        if name not in names:
            fail(f"{name} is not in the bundle: {names}")
    platforms = manifest["compatibility"]["platforms"]
    if platforms == ["darwin"] and not modes.get(entry, 0) & 0o111:
        fail(f"{entry} is not executable (mode {modes.get(entry, 0):o})")
    if manifest["user_config"].keys() != {"allowed_directories"}:
        fail(f"unexpected user_config: {list(manifest['user_config'])}")

    # Claude Desktop puts the bundle's folder for ${__dirname} and expands a list of folders
    # into one argument each.
    config = server["mcp_config"]
    folders = [tmp / "scans", tmp / "pages and PDFs"]
    for f in folders:
        f.mkdir()
    command = [config["command"].replace("${__dirname}", str(root))]
    for arg in config["args"]:
        command += [str(f) for f in folders] if arg == FOLDERS else [arg.replace("${__dirname}", str(root))]
    if Path(command[0]).resolve() != (root / entry).resolve():
        fail(f"the command {config['command']} is not the entry point {entry}")

    s = Server(command)
    init = s.request(
        "initialize",
        {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "check", "version": "1"}},
    )
    if init["serverInfo"]["version"] != manifest["version"]:
        fail(f"the server is version {init['serverInfo']['version']}, the manifest {manifest['version']}")
    tools = [t["name"] for t in s.request("tools/list")["tools"]]
    listed = [t["name"] for t in manifest["tools"]]
    if tools != listed:
        fail(f"the manifest lists the tools {listed}, the server has {tools}")
    if manifest.get("prompts_generated") and not s.request("prompts/list")["prompts"]:
        fail("prompts_generated, but the server has no prompts")
    # Both folders may be used, and nothing else.
    for f in folders:
        text, is_error = s.call("open_project", {"path": str(f / "book.json")})
        if not is_error or "outside" in text:
            fail(f"{f} was not allowed: {text}")
    text, is_error = s.call("open_project", {"path": str(tmp / "book.json")})
    if not is_error or "outside" not in text:
        fail(f"a file outside the folders was not refused: {text}")
    s.close()
    print(f"{sys.argv[1]}: {len(names)} files, {len(tools)} tools, server {init['serverInfo']['version']}: ok")


if __name__ == "__main__":
    main()
