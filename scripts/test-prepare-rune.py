#!/usr/bin/env python3
"""Regression tests for the offline, pinned Rune patch preparer."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
PIN = "f73f72cdc563534e4f7de9f5a79bed007ac42384"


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
        (self.root / "apps/rune-dbms/patches").mkdir(parents=True)
        shutil.copy(ROOT / "scripts/prepare-rune.sh", self.root / "scripts/prepare-rune.sh")
        shutil.copy(ROOT / "apps/rune-dbms/patches/flat-buttons.patch",
                    self.root / "apps/rune-dbms/patches/flat-buttons.patch")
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
        paths = {
            "crates/rune/src/platform/reopen.rs": "base reopen\n",
            "crates/rune/src/runtime.rs": "base runtime\n",
            "crates/rune/src/runtime/input/pointer.rs": "base pointer\n",
            "crates/rune/src/window.rs": "base window\n",
            "crates/rune/src/window/events.rs": "base events\n",
            "crates/rune/src/text.rs": "base text\n",
            "crates/rune/src/text/visible_fragments.rs": "base fragments\n",
            "crates/rune-kit/src/actions.rs": (
                "        ButtonVariant::Outline => Skin { border: Some((1.0, c.border_muted)), ..ghost(c.text_base, c.text_base) },\n"
                "        ButtonVariant::Contrast => Skin {\n"
                "            fill: c.bg_contrast,\n"
                "            sheen: Some([k.light_on(0.2, c.bg_contrast), k.light(0.0)]),\n"
                "            shadows: e.button_contrast.clone(),\n"
                "            border: None,\n"
                "            hover: k.on(c.contrast_hover, c.bg_contrast),\n"
                "            pressed: k.on(c.contrast_pressed, c.bg_contrast),\n"
                "            ink: c.text_contrast,\n"
                "            icon: c.text_contrast,\n"
                "            disabled_opacity: 0.4,\n"
                "        },\n"
                "        ButtonVariant::Submit => Skin {\n"
                "            fill: c.bg_icon_button_contrast,\n"
                "            sheen: Some([k.on(c.submit_highlight, c.bg_icon_button_contrast), k.light(0.0)]),\n"
                "            shadows: e.button_contrast.clone(),\n"
                "            border: None,\n"
                "            hover: k.on(c.submit_hover, c.bg_icon_button_contrast),\n"
                "            pressed: k.on(c.contrast_pressed, c.bg_icon_button_contrast),\n"
                "            ink: c.submit_fg,\n"
                "            icon: c.submit_fg,\n"
                "            disabled_opacity: 0.4,\n"
                "        },\n"
            ),
            "crates/rune-kit/src/select.rs": "base select\n",
            "crates/rune-kit/src/kit.rs": "base kit\n",
            "crates/rune/src/el.rs": "base el\n",
            "unrelated.txt": "keep me\n",
        }
        for name, content in paths.items():
            path = self.rune / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content)
        self.write_patch("native-quit-loop.patch", "crates/rune/src/platform/reopen.rs",
                         "base reopen\n", "patched reopen\n")
        self.write_patch("sql-gutter-fragments.patch", "crates/rune/src/text.rs",
                         "base text\n", "patched text\n")
        self.write_patch("header-selection.patch", "crates/rune/src/window.rs",
                         "base window\n", "patched window\n")
        self.write_patch("filter-select-width.patch", "crates/rune-kit/src/select.rs",
                         "base select\n", "patched select\n")
        self.write_patch("double-press-modal.patch", "crates/rune/src/runtime.rs",
                         "base runtime\n", "patched runtime\n")
        self.write_patch("wheel-chain.patch", "crates/rune/src/runtime/input/pointer.rs",
                         "base pointer\n", "patched pointer\n")
        self.write_two_file_patch(
            "visual-tweaks.patch",
            ("crates/rune-kit/src/kit.rs", "base kit\n", "patched kit\n"),
            ("crates/rune/src/el.rs", "base el\n", "patched el\n"),
        )
        self.git("add", ".", cwd=self.rune)
        self.git("commit", "-qm", "fixture", cwd=self.rune)
        self.make_wrapper()

    def write_patch(self, filename, relative, before, after):
        patch = (f"diff --git a/{relative} b/{relative}\n"
                 f"--- a/{relative}\n+++ b/{relative}\n"
                 "@@ -1 +1 @@\n"
                 f"-{before}+{after}")
        (self.root / "apps/rune-dbms/patches" / filename).write_text(patch)

    def write_two_file_patch(self, filename, first, second):
        parts = []
        for relative, before, after in [first, second]:
            parts.append(f"diff --git a/{relative} b/{relative}\n"
                         f"--- a/{relative}\n+++ b/{relative}\n"
                         "@@ -1 +1 @@\n"
                         f"-{before}+{after}\n")
        (self.root / "apps/rune-dbms/patches" / filename).write_text("".join(parts))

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

    def run_prepare(self, success):
        return subprocess.run(["sh", str(self.root / "scripts/prepare-rune.sh")],
                              env=getattr(self, "env", os.environ.copy()),
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                              check=False)

    def test_missing_checkout_fails(self):
        result = self.run_prepare(False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("missing Rune checkout", result.stderr)

    def test_wrong_pin_fails(self):
        self.init_rune()
        self.env = os.environ.copy()  # use actual fixture revision, not synthetic pinned output
        result = self.run_prepare(False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Rune must be at", result.stderr)

    def test_applies_patches_and_second_run_is_idempotent(self):
        self.init_rune()
        first = self.run_prepare(True)
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual((self.rune / "crates/rune/src/platform/reopen.rs").read_text(), "patched reopen\n")
        self.assertEqual((self.rune / "crates/rune/src/text.rs").read_text(), "patched text\n")
        self.assertEqual((self.rune / "crates/rune-kit/src/kit.rs").read_text(), "patched kit\n")
        self.assertEqual((self.rune / "crates/rune/src/el.rs").read_text(), "patched el\n")
        actions = (self.rune / "crates/rune-kit/src/actions.rs").read_text()
        self.assertEqual(actions.count("sheen: None,"), 2)
        self.assertNotIn("sheen: Some(", actions)
        second = self.run_prepare(True)
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertEqual(self.git("status", "--porcelain", cwd=self.rune).stdout.count(" M "), 9)

    def test_conflict_fails_without_reset_or_unrelated_damage(self):
        self.init_rune()
        conflicted = self.rune / "crates/rune/src/platform/reopen.rs"
        conflicted.write_text("local conflicting edit\n")
        unrelated = self.rune / "unrelated.txt"
        unrelated.write_text("unrelated local edit\n")
        result = self.run_prepare(False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("conflicts with local edits", result.stderr)
        self.assertEqual(conflicted.read_text(), "local conflicting edit\n")
        self.assertEqual(unrelated.read_text(), "unrelated local edit\n")

    def test_upgrades_an_already_patched_table(self):
        self.init_rune()
        table = "crates/rune-kit/src/table.rs"
        path = self.rune / table
        path.write_text("base table\n")
        self.git("add", table, cwd=self.rune)
        self.git("commit", "-qm", "base table", cwd=self.rune)
        self.assertEqual(self.run_prepare(True).returncode, 0)
        path.write_text("previous patched table\n")

        self.write_patch("row-highlight-upgrade.patch", table,
                         "previous patched table\n", "highlighted table\n")
        self.write_patch("combined-table.patch", table,
                         "base table\n", "highlighted table\n")
        patches = self.root / "apps/rune-dbms/patches"
        header = patches / "header-selection.patch"
        header.write_text(header.read_text() + (patches / "combined-table.patch").read_text())

        upgraded = self.run_prepare(True)
        self.assertEqual(upgraded.returncode, 0, upgraded.stderr)
        self.assertEqual(path.read_text(), "highlighted table\n")
        self.assertEqual(self.run_prepare(True).returncode, 0)


if __name__ == "__main__":
    unittest.main()
