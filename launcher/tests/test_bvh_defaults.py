"""Exercise the actual launch configuration without starting a game."""

from __future__ import annotations

import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]


class BvhDefaultsTests(unittest.TestCase):
    def config(self, mode="play", conf="", args=()):
        source = (REPO / "run.sh").read_text(encoding="utf-8")
        start = source.index("export VICTORY_BVH_BUILDER=1")
        end = source.index('source "$root/tools/ui-plane-default.sh"', start)
        block = source[start:end]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            shutil.copytree(REPO / "presets", root / "presets")
            (root / "run.conf").write_text(conf, encoding="utf-8")
            env = {"PATH": os.environ["PATH"], "root": tmp, "state": str(root / "local"),
                   "GAME": str(root / "game"), "mode": mode}
            command = (
                'win() { printf "%s" "$1"; }\n'
                + block
                + '\nprintf "BVH_RESULT=%s,%s\\n" "$VICTORY_BVH_BUILDER" "$VICTORY_BVH_IN_PLACE"\n'
            )
            p = subprocess.run(["bash", "-e", "-c", command, "--", *args],
                               env=env, text=True, capture_output=True, check=True)
            result = [line for line in p.stdout.splitlines() if line.startswith("BVH_RESULT=")]
            self.assertEqual(len(result), 1, p.stdout)
            return result[0].removeprefix("BVH_RESULT=")

    def test_rt_off_defaults_across_modes(self):
        for mode in ("shaders", "warm", "play"):
            with self.subTest(mode=mode):
                self.assertEqual(self.config(mode=mode), "1,1")
                self.assertEqual(self.config(mode=mode, conf="VICTORY_BVH_BUILDER=0\n"), "0,0")

    def test_preset_and_overrides(self):
        for preset in ("potato", "low", "medium", "high"):
            with self.subTest(preset=preset):
                self.assertEqual(self.config(conf=f"VICTORY_PRESET={preset}\n"), "0,0")
        self.assertEqual(self.config(conf="VICTORY_PRESET=ultra\n"), "1,1")
        self.assertEqual(self.config(conf="VICTORY_PRESET=low\nVICTORY_BVH_BUILDER=1\n"), "1,1")
        self.assertEqual(self.config(conf="VICTORY_PRESET=ultra\n", args=("VICTORY_BVH_BUILDER=0",)), "0,0")
        self.assertEqual(self.config(conf="VICTORY_BVH_BUILDER=0\nVICTORY_BVH_IN_PLACE=1\n"), "0,1")
        self.assertEqual(self.config(args=("VICTORY_BVH_IN_PLACE=0",)), "1,0")
        self.assertEqual(self.config(conf="VICTORY_BVH_BUILDER=0\nVICTORY_BVH_IN_PLACE=\n"), "0,0")

    def test_fixed_bench_uses_final_rt_setting(self):
        self.assertEqual(self.config(conf="VICTORY_BVH_BUILDER=0\n", args=("VICTORY_BENCH=rt",)), "1,1")
        self.assertEqual(self.config(args=("VICTORY_BENCH=nort",)), "0,0")
        self.assertEqual(self.config(args=("VICTORY_BENCH=nort", "VICTORY_BVH_IN_PLACE=1")), "0,1")
