#!/usr/bin/env python3
"""Self-test for scripts/dev/tmp-in-ram: what it may remove, and what it must never touch."""
import contextlib
import importlib.machinery
import importlib.util
import io
import os
import pathlib
import subprocess
import tempfile
import time
import unittest

HERE = pathlib.Path(__file__).resolve().parent
loader = importlib.machinery.SourceFileLoader("tmp_in_ram", str(HERE / "tmp-in-ram"))
tool = importlib.util.module_from_spec(importlib.util.spec_from_loader("tmp_in_ram", loader))
loader.exec_module(tool)


class TmpInRam(unittest.TestCase):
    def setUp(self):
        box = tempfile.TemporaryDirectory()
        self.addCleanup(box.cleanup)
        self.root = pathlib.Path(os.path.realpath(box.name))

    def folder(self, name, files, hours_ago=48):
        at = self.root / name
        for file, text in files.items():
            (at / file).parent.mkdir(parents=True, exist_ok=True)
            (at / file).write_text(text)
        when = time.time() - hours_ago * 3600
        for p in [*at.rglob("*"), at]:
            os.utime(p, (when, when))
        return at

    def target(self, name="s/target", **how):
        tag = tool.CACHEDIR_SIGNATURE.decode() + "\n"
        return self.folder(name, {"CACHEDIR.TAG": tag, "debug/libx.rlib": "x" * 9000}, **how)

    def run_tool(self, *args):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = tool.main(["--root", str(self.root), "--even-on-disk", *args])
        return code, out.getvalue()

    def test_removes_only_with_apply(self):
        t = self.target()
        code, said = self.run_tool()
        self.assertEqual(code, 0)
        self.assertIn("would", said)
        self.assertTrue(t.exists())
        self.run_tool("--apply")
        self.assertFalse(t.exists())

    def test_every_kind_is_known_by_its_content(self):
        kinds = [
            self.target(),
            self.folder("s/venv", {"pyvenv.cfg": "home = /usr", "lib/a.py": ""}),
            self.folder("s/js/node_modules", {"a/index.js": ""}),
            self.folder("s/rustup/toolchains", {"1.100/lib/rustlib/x": ""}),
        ]
        self.run_tool("--apply")
        self.assertEqual([k for k in kinds if k.exists()], [])

    def test_leaves_everything_else(self):
        keep = [
            self.folder("s/notes", {"plan.md": "hours of work"}),
            self.folder("s/target", {"debug/x": "a folder that is only called target"}),
            self.folder("s/tagged", {"CACHEDIR.TAG": "not the signature"}),
            self.folder("s/toolchains", {"mine.txt": ""}),
        ]
        self.run_tool("--apply")
        self.assertEqual([k for k in keep if not k.exists()], [])

    def test_leaves_what_was_just_written(self):
        t = self.target(hours_ago=1)
        _, said = self.run_tool("--apply")
        self.assertTrue(t.exists())
        self.assertIn("written 1 h ago", said)

    def test_leaves_what_a_process_works_in(self):
        t = self.target()
        with subprocess.Popen(["sleep", "30"], cwd=t / "debug") as p:
            try:
                _, said = self.run_tool("--apply")
            finally:
                p.kill()
        self.assertTrue(t.exists())
        self.assertIn("in use", said)

    def test_never_follows_a_link_out(self):
        with tempfile.TemporaryDirectory() as outside:
            real = pathlib.Path(outside) / "target"
            real.mkdir()
            (real / "CACHEDIR.TAG").write_bytes(tool.CACHEDIR_SIGNATURE)
            (self.root / "s").mkdir()
            (self.root / "s" / "link").symlink_to(real)
            self.run_tool("--apply", "--idle-hours", "0")
            self.assertTrue(real.exists())

    def test_only_a_tmpfs_counts(self):
        mounts = self.root / "mounts"
        mounts.write_text("/dev/a / btrfs rw 0 0\ntmpfs /tmp tmpfs rw 0 0\n/dev/b /tmp/disk ext4 rw 0 0\n")
        self.assertTrue(tool.is_tmpfs("/tmp", mounts))
        self.assertTrue(tool.is_tmpfs("/tmp/a", mounts))
        self.assertFalse(tool.is_tmpfs("/tmp/disk/a", mounts))
        self.assertFalse(tool.is_tmpfs("/home", mounts))


if __name__ == "__main__":
    unittest.main()
