"""Publish a staged Rove tree without silently replacing unrelated files."""
import hashlib
import json
import os
import shutil
import signal
import stat
import sys
import tempfile
from pathlib import Path

RECEIPT = "share/rove/install.json"


def digest(path):
    with path.open("rb") as file:
        sha = hashlib.sha256()
        for block in iter(lambda: file.read(1024 * 1024), b""):
            sha.update(block)
    return sha.hexdigest()


def inspect(path):
    for directory in reversed(path.parents):
        if os.path.lexists(directory) and (directory.is_symlink() or not directory.is_dir()):
            raise ValueError(f"Not a regular directory: {directory}")
    if not os.path.lexists(path):
        return None
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode):
        raise ValueError(f"Not a regular file: {path}")
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns


def same_backup(path, before, expected):
    # Moving an existing entry can change its ctime. Its identity, size,
    # modification time and contents must still match the old file.
    current = inspect(path)
    return (current is not None and current[:4] == before[:4]
            and digest(path) == expected and inspect(path) == current)


def rollback(path, folder, expected):
    old = folder / "old"
    try:
        # A writer may have edited our published inode before a later step
        # failed. Never delete those edits to make space for the backup.
        current = inspect(path)
        staged = inspect(folder / "new")
        if (current and staged and current[:2] == staged[:2]
                and digest(path) == expected and inspect(path) == current):
            path.unlink()
        if os.path.lexists(old):
            os.link(old, path, follow_symlinks=False)
            old.unlink()
    except (OSError, ValueError) as error:
        print(f"Could not roll back {path}: {error}", file=sys.stderr)
        if os.path.lexists(old):
            print(f"Restore the original manually from {old}", file=sys.stderr)


def install(stage, root, replace=False, checkpoint=lambda: None):
    new = {str(f.relative_to(stage)): digest(f) for f in sorted(stage.rglob("*")) if f.is_file()}
    if not new or RECEIPT in new or not root.is_absolute() or ".." in root.parts:
        raise ValueError("Invalid installation tree")
    receipt = root / RECEIPT
    before = {name: inspect(root / name) for name in [*new, RECEIPT]}
    if before[RECEIPT] and not replace:
        prior = json.loads(receipt.read_text())
        if (not isinstance(prior, dict) or prior.get("package") != "dev.rove.desktop"
                or not isinstance(prior.get("files"), dict)):
            raise ValueError(f"Unexpected installation receipt: {receipt}")
        owned = prior["files"]
    else:
        owned = {}
    original = {name: digest(root / name) for name, info in before.items() if info}
    for name in new:
        if before[name] and not replace and owned.get(name) != original[name]:
            raise ValueError(f"{root / name} is unmanaged or modified. Review it before using --replace.")
    record = (json.dumps({"package": "dev.rove.desktop", "files": new}, sort_keys=True) + "\n").encode()
    new[RECEIPT] = hashlib.sha256(record).hexdigest()

    # Each new file and its backup live on the destination filesystem.
    # Publish the receipt last so a failed update can restore the old one.
    staged, published, made = {}, [], []
    try:
        for name in before:
            checkpoint()
            path = root / name
            for directory in reversed(path.parents):
                if not os.path.lexists(directory):
                    directory.mkdir()
                    made.append(directory)
                elif directory.is_symlink() or not directory.is_dir():
                    raise ValueError(f"Destination changed: {directory}")
            if inspect(path) != before[name]:
                raise ValueError(f"Destination changed: {path}")
            folder = Path(tempfile.mkdtemp(prefix=".rove-install-", dir=path.parent))
            staged[name] = folder
            copy = folder / "new"
            if name == RECEIPT:
                copy.write_bytes(record)
            else:
                shutil.copyfile(stage / name, copy)
            copy.chmod(0o755 if name == "bin/rove" else 0o644)
            if digest(copy) != new[name]:
                raise ValueError(f"Staged file changed: {path}")
        for name, folder in staged.items():
            checkpoint()
            path = root / name
            if inspect(path) != before[name]:
                raise ValueError(f"Destination changed: {path}")
            # Record the undo step before the first destructive syscall.
            published.append(name)
            if before[name]:
                old = folder / "old"
                os.rename(path, old)
                if not same_backup(old, before[name], original[name]):
                    raise ValueError(f"Destination changed: {path}")
            os.link(folder / "new", path)
            checkpoint()
        # A concurrent edit can also occur after an earlier publication.
        # Check the whole tree once more before retiring the first backup.
        for name, folder in staged.items():
            current = inspect(root / name)
            copy = inspect(folder / "new")
            if (not current or not copy or current[:2] != copy[:2]
                    or digest(root / name) != new[name] or inspect(root / name) != current):
                raise ValueError(f"Destination changed: {root / name}")
            checkpoint()
    except BaseException:
        for name in reversed(published):
            rollback(root / name, staged[name], new[name])
        raise
    else:
        for name, expected in original.items():
            old = staged[name] / "old"
            try:
                if not same_backup(old, before[name], expected):
                    raise ValueError("Previous file changed during installation")
                old.unlink()
            except (OSError, ValueError) as error:
                print(f"Check the previous file at {old}: {error}", file=sys.stderr)
    finally:
        for folder in staged.values():
            try:
                (folder / "new").unlink(missing_ok=True)
                if not os.path.lexists(folder / "old"):
                    folder.rmdir()
            except OSError as error:
                print(f"Check the installation folder at {folder}: {error}", file=sys.stderr)
        for directory in reversed(made):
            try:
                directory.rmdir()
            except OSError:
                pass


if __name__ == "__main__":
    # Check termination at transaction boundaries. A second signal must
    # not interrupt rollback or discard the last copy of an existing file.
    stopped = False

    def stop(signum, frame):
        global stopped
        stopped = True

    def check():
        if stopped:
            raise InterruptedError("Installation interrupted")

    for sig in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, stop)
    try:
        install(Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3] == "yes", check)
    except (OSError, ValueError, TypeError, KeyError) as error:
        sys.exit(str(error))
