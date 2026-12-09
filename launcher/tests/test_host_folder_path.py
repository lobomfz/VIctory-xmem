"""Regression coverage for folder selections returned by the document portal."""

import os
import unittest
from pathlib import Path
from unittest.mock import patch

from victory_launcher.core.launcher_config import host_folder_path


class HostFolderPathTests(unittest.TestCase):
    def test_native_paths_are_untouched(self):
        for path in (Path("/mnt/drive/My Games"), Path("/run/flatpak/documents"), Path("/run/user/1000/other")):
            with patch("os.getxattr") as get:
                self.assertEqual(host_folder_path(path), path)
                get.assert_not_called()

    def test_both_portal_mounts_resolve(self):
        original = Path("/mnt/drive/My Games #1")
        for root in (Path("/run/flatpak/doc"), Path(f"/run/user/{os.getuid()}/doc")):
            path = root / "abc123" / "Game"
            with patch("os.getxattr", return_value=os.fsencode(original)) as get:
                self.assertEqual(host_folder_path(path), original)
                get.assert_called_once_with(path, "user.document-portal.host-path")

    def test_nul_terminated_portal_attribute(self):
        with patch("os.getxattr", return_value=b"/mnt/Game\0"):
            self.assertEqual(host_folder_path(Path("/run/flatpak/doc/abc/Game")), Path("/mnt/Game"))

    def test_unavailable_mapping_fails_without_saving_alias(self):
        with patch("os.getxattr", side_effect=OSError("unavailable")):
            with self.assertRaises(ValueError):
                host_folder_path(Path("/run/flatpak/doc/abc/Game"))

    def test_invalid_mappings_are_rejected(self):
        for raw in (b"", b"relative", b"/mnt/a\0b", b"/run/flatpak/doc/other/Game"):
            with patch("os.getxattr", return_value=raw), self.assertRaises(ValueError):
                host_folder_path(Path("/run/flatpak/doc/abc/Game"))


if __name__ == "__main__":
    unittest.main()
