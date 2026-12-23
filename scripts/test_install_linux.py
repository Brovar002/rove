"""Exercise local installation and rollback on temporary files."""
import io
import os
from contextlib import redirect_stderr
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from install_linux import install


class InstallerTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve() / "prefix"
        self.binary = self.root / "bin/rove"
        self.binary.parent.mkdir(parents=True)

    def stage(self, version="new"):
        stage = self.root.parent / version
        for name in ["bin/rove", "share/rove/file"]:
            (stage / name).parent.mkdir(parents=True)
            (stage / name).write_text(version)
        return stage

    def test_foreign_file_requires_explicit_opt_in(self):
        self.binary.write_text("foreign")
        new = self.stage()
        with self.assertRaises(ValueError):
            install(new, self.root)
        self.assertEqual(self.binary.read_text(), "foreign")
        self.assertFalse((self.root / "share").exists())
        install(new, self.root, replace=True)
        install(self.stage("upgrade"), self.root)
        self.assertEqual(self.binary.read_text(), "upgrade")
        self.binary.write_text("local edits")
        with self.assertRaises(ValueError):
            install(self.stage("later"), self.root)

    def test_directory_and_symlink_are_never_replaced(self):
        new = self.stage()
        self.binary.mkdir()
        with self.assertRaises(ValueError):
            install(new, self.root, replace=True)
        self.binary.rmdir()
        self.binary.symlink_to("missing")
        with self.assertRaises(ValueError):
            install(new, self.root, replace=True)
        self.assertFalse((self.root / "share").exists())

    def test_late_publish_error_restores_existing_files(self):
        install(self.stage("old"), self.root)
        link = os.link

        def fail(src, dest, **kw):
            if dest.name == "file" and src.name == "new":
                raise OSError("test interruption")
            return link(src, dest, **kw)

        with patch("install_linux.os.link", side_effect=fail), self.assertRaises(OSError):
            install(self.stage(), self.root)
        self.assertEqual(self.binary.read_text(), "old")
        self.assertEqual((self.root / "share/rove/file").read_text(), "old")
        self.assertFalse(list(self.root.rglob(".rove-install-*")))


    def test_interruption_after_backup_is_rolled_back_and_install_can_retry(self):
        install(self.stage("old"), self.root)
        staged = self.stage()
        rename = os.rename

        def interrupted(src, dest):
            rename(src, dest)
            raise KeyboardInterrupt

        with patch("install_linux.os.rename", side_effect=interrupted), self.assertRaises(KeyboardInterrupt):
            install(staged, self.root)
        self.assertEqual(self.binary.read_text(), "old")
        self.assertFalse(list(self.root.rglob(".rove-install-*")))
        install(staged, self.root)
        install(staged, self.root)
        self.assertEqual(self.binary.read_text(), "new")

    def test_termination_checkpoint_after_first_publish_restores_prior_tree(self):
        install(self.stage("old"), self.root)

        def stop():
            if self.binary.read_text() == "new":
                raise InterruptedError

        with self.assertRaises(InterruptedError):
            install(self.stage(), self.root, checkpoint=stop)
        self.assertEqual(self.binary.read_text(), "old")
        self.assertFalse(list(self.root.rglob(".rove-install-*")))

    def test_rollback_retains_both_a_concurrent_edit_and_the_original(self):
        install(self.stage("old"), self.root)
        link = os.link

        def change(src, dest, **kw):
            if src.name == "new" and dest.name == "file":
                self.binary.write_text("changed after publication")
                raise OSError("second publish failed")
            return link(src, dest, **kw)

        diagnostic = io.StringIO()
        with redirect_stderr(diagnostic), patch("install_linux.os.link", side_effect=change), self.assertRaises(OSError):
            install(self.stage(), self.root)
        self.assertEqual(self.binary.read_text(), "changed after publication")
        backups = list(self.root.glob("bin/.rove-install-*/old"))
        self.assertEqual(len(backups), 1)
        self.assertEqual(backups[0].read_text(), "old")
        self.assertIn(str(backups[0]), diagnostic.getvalue())
        self.assertEqual((self.root / "share/rove/file").read_text(), "old")


    def test_replacement_during_installation_is_not_overwritten_on_rollback(self):
        install(self.stage("old"), self.root)
        diagnostic = io.StringIO()

        def swap():
            if self.binary.read_text() == "new":
                self.binary.unlink()
                self.binary.write_text("someone else")

        with redirect_stderr(diagnostic), self.assertRaises(ValueError):
            install(self.stage(), self.root, checkpoint=swap)
        self.assertEqual(self.binary.read_text(), "someone else")
        backups = list(self.root.glob("bin/.rove-install-*/old"))
        self.assertEqual(len(backups), 1)
        self.assertIn(str(backups[0]), diagnostic.getvalue())
        self.assertEqual(backups[0].read_text(), "old")
        self.assertEqual((self.root / "share/rove/file").read_text(), "old")
