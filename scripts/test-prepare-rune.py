#!/usr/bin/env python3
"""Regression tests for the offline, pinned Rune checkout verifier."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
PIN = "cca5df6fafb4721d96fe105f126ebfd2ec351bb6"


class PrepareRuneTests(unittest.TestCase):
    def test_check_and_reopen_prepare_before_cargo(self):
        check = (ROOT / "scripts/check-rune.sh").read_text()
        reopen = (ROOT / "scripts/run-rune.sh").read_text().split("    reopen)", 1)[1]
        for script in [check, reopen]:
            self.assertLess(script.index('sh "$project_root/scripts/prepare-rune.sh"'),
                            script.index("cargo +stable"))

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name) / "project"
        (self.root / "scripts").mkdir(parents=True)
        shutil.copy(ROOT / "scripts/prepare-rune.sh", self.root / "scripts/prepare-rune.sh")
        self.rune = self.root / "rune"

    def tearDown(self):
        self.temp.cleanup()

    def git(self, *args, cwd=None):
        return subprocess.run(["git", *args], cwd=cwd, check=True,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)

    def init_rune(self):
        self.rune.mkdir()
        self.git("init", "-q", cwd=self.rune)
        self.git("config", "user.email", "tests@example.invalid", cwd=self.rune)
        self.git("config", "user.name", "Fixture", cwd=self.rune)
        (self.rune / "file.txt").write_text("base\n")
        self.git("add", ".", cwd=self.rune)
        self.git("commit", "-qm", "fixture", cwd=self.rune)

    def make_wrapper(self):
        bindir = Path(self.temp.name) / "bin"
        bindir.mkdir(exist_ok=True)
        real_git = shutil.which("git")
        wrapper = bindir / "git"
        wrapper.write_text("#!/bin/sh\n" +
            f"if [ \"$1\" = -C ] && [ \"$3\" = rev-parse ] && [ \"$4\" = HEAD ]; then echo {PIN}; exit 0; fi\n" +
            f"exec {real_git} \"$@\"\n")
        wrapper.chmod(0o755)
        self.env = dict(os.environ, PATH=f"{bindir}:{os.environ['PATH']}")

    def run_prepare(self):
        return subprocess.run(["sh", str(self.root / "scripts/prepare-rune.sh")],
                              env=getattr(self, "env", os.environ.copy()),
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                              check=False)

    def test_missing_checkout_fails(self):
        result = self.run_prepare()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("missing Rune checkout", result.stderr)

    def test_wrong_pin_fails(self):
        self.init_rune()
        result = self.run_prepare()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Rune must be at", result.stderr)

    def test_pinned_checkout_passes_without_modifying_it(self):
        self.init_rune()
        self.make_wrapper()
        result = self.run_prepare()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.git("status", "--porcelain", cwd=self.rune).stdout, "")


if __name__ == "__main__":
    unittest.main()
