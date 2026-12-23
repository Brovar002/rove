"""Select only the executable reported by this invocation of Cargo."""

import json
import subprocess
import sys
from pathlib import Path


def executable(output, project):
    binaries = []
    for line in output.splitlines():
        item = json.loads(line)
        if item.get("reason") != "compiler-artifact" or not item.get("executable"):
            continue
        target = item["target"]
        if (target["name"] == "rove" and target["kind"] == ["bin"]
                and not item["profile"]["test"]
                and Path(item["manifest_path"]).resolve() == project / "Cargo.toml"):
            binaries.append(Path(item["executable"]))
    if len(binaries) != 1 or not binaries[0].is_file():
        raise ValueError("Cargo must report exactly one Rove executable")
    return binaries[0]


if __name__ == "__main__":
    command = [sys.argv[1], "build", "--release", "--locked", "--bin", "rove",
               "--target-dir", sys.argv[2], "--message-format=json-render-diagnostics"]
    result = subprocess.run(command, stdout=subprocess.PIPE)
    if result.returncode:
        sys.exit(result.returncode)
    print(executable(result.stdout, Path.cwd().resolve()))
