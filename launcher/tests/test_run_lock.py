"""Exercise the actual launch gate without starting Wine or the game."""

import contextlib
import os
import select
import subprocess
import tempfile
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
RUN = (ROOT / "run.sh").read_text(encoding="utf-8")
GATE = RUN[RUN.index("# One run at a time:"):RUN.index('if [ -z "${EXE:-}" ]')]
SCRIPT = """
root=$1
state=$2
systemctl() { return 0; }
stop() { echo "$*"; exit 1; }
""" + GATE
ENTER = "printf 'entered\\n'\n"
HOLD = ENTER + "IFS= read -r release\n"


@unittest.skipUnless(os.name == "posix", "Linux launch gate")
class RunLockTests(unittest.TestCase):
    @contextlib.contextmanager
    def held(self, state, restart=False):
        script = SCRIPT + HOLD
        args = ["bash", "-c", script, "_", str(ROOT), str(state)]
        if restart:
            script = SCRIPT + '''
exec env -i PATH="$PATH" VICTORY_INTERNAL_RUN_LOCK_FD="${run_lock_fd:-}" bash -c "$3" _ "$root" "$state"
'''
            args = ["bash", "-c", script, "_", str(ROOT), str(state), SCRIPT + HOLD]
        process = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                   stderr=subprocess.PIPE, text=True)
        try:
            readable, _, _ = select.select([process.stdout], [], [], 5)
            self.assertTrue(readable, "launch gate did not respond")
            self.assertEqual(process.stdout.readline().strip(), "entered")
            yield
        finally:
            try:
                process.communicate("release\n", timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.communicate()

    def attempt(self, state):
        return subprocess.run(["bash", "-c", SCRIPT + ENTER, "_", str(ROOT), str(state)],
                              capture_output=True, text=True, timeout=5)

    def test_simultaneous_start_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp)
            with self.held(state):
                second = self.attempt(state)
                self.assertNotEqual(second.returncode, 0)
                self.assertIn("already running or starting", second.stdout)
                self.assertNotIn("entered", second.stdout)
                other = self.attempt(state / "other")
                self.assertEqual(other.returncode, 0)
                self.assertIn("entered", other.stdout)
            self.assertEqual(self.attempt(state).returncode, 0)

    def test_restart_retains_the_same_lock(self):
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp)
            with self.held(state, restart=True):
                second = self.attempt(state)
                self.assertNotEqual(second.returncode, 0)
                self.assertNotIn("entered", second.stdout)
            self.assertEqual(self.attempt(state).returncode, 0)
