#!/usr/bin/env python3
"""Testet den Shell-Block aus .github/workflows/release-checksums.yml lokal.

Aufruf:
    python bandcal/scripts/test_release_checksums.py

Der Test liest den run-Block aus der YAML-Datei und führt genau diesen Text mit
Bash in einem Temp-Ordner aus. Statt des echten gh liegt eine Nachbildung im
PATH. Das echte gh wird nie aufgerufen.
"""

import hashlib
import os
import re
import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

sys.dont_write_bytecode = True

WORKFLOW = Path(__file__).resolve().parents[2] / ".github" / "workflows" / "release-checksums.yml"

MSI = "BandCal_0.0.0_x64_en-US.msi"
SETUP = "BandCal_0.0.0_x64-setup.exe"
TAG = "v0.0.0-checksums"

FAKE_GH = r"""#!/usr/bin/env bash
# Nachbildung von gh für test_release_checksums.py
{ printf 'gh'; printf ' %q' "$@"; printf '\n'; } >> "$FAKE_GH_LOG"
[ "${1:-}" = release ] || { echo "fake gh: unknown command" >&2; exit 2; }
command=${2:-}
shift 3
case "$command" in
  download)
    dir=.
    patterns=()
    while [ $# -gt 0 ]; do
      case "$1" in
        --dir) dir=$2; shift 2 ;;
        --pattern) patterns+=("$2"); shift 2 ;;
        *) echo "fake gh: unknown argument $1" >&2; exit 2 ;;
      esac
    done
    # Wie das echte gh: Fehler nur, wenn gar kein Asset zu einem Muster passt.
    found=0
    shopt -s nullglob
    for file in "$FAKE_GH_ASSETS"/*; do
      name=${file##*/}
      for pattern in "${patterns[@]}"; do
        if [[ $name == $pattern ]]; then
          cp -- "$file" "$dir/"
          found=1
          break
        fi
      done
    done
    [ "$found" -eq 1 ] || { echo "no assets match the file pattern" >&2; exit 1; }
    ;;
  upload)
    while [ $# -gt 0 ]; do
      case "$1" in
        --clobber) shift ;;
        -*) echo "fake gh: unknown argument $1" >&2; exit 2 ;;
        *) cp -- "$1" "$FAKE_GH_UPLOADS/"; shift ;;
      esac
    done
    ;;
  *) echo "fake gh: unknown release command" >&2; exit 2 ;;
esac
"""


def find_bash():
    """Unter Windows die Bash der Git-Installation, nicht die WSL-Bash."""
    if os.name != "nt":
        return Path(shutil.which("bash"))
    exec_path = subprocess.run(
        ["git", "--exec-path"], check=True, capture_output=True, text=True
    ).stdout.strip()
    for folder in Path(exec_path).parents:
        bash = folder / "usr" / "bin" / "bash.exe"
        if bash.is_file():
            return bash
    raise RuntimeError(f"keine Bash neben {exec_path} gefunden")


def run_block(text):
    """Schneidet den einzigen run-Block anhand der Einrückung aus der YAML."""
    lines = text.split("\n")
    starts = [i for i, line in enumerate(lines) if re.match(r"\s*(-\s+)?run:", line)]
    if len(starts) != 1:
        raise AssertionError(f"genau ein run-Schritt erwartet, gefunden: {len(starts)}")
    head = lines[starts[0]]
    if not head.rstrip().endswith("run: |"):
        raise AssertionError(f"run-Block in Blockschreibweise erwartet: {head!r}")
    column = head.index("run:")
    block = []
    for line in lines[starts[0] + 1 :]:
        if line.strip() and len(line) - len(line.lstrip(" ")) <= column:
            break
        block.append(line)
    return textwrap.dedent("\n".join(block)).strip("\n") + "\n"


class Release:
    """Ergebnis eines Laufs gegen ein nachgestelltes Release."""

    def __init__(self, result, calls, uploads):
        self.code = result.returncode
        self.output = result.stdout + result.stderr
        self.calls = calls
        self.uploads = uploads


class ReleaseChecksumsTest(unittest.TestCase):
    def workflow_text(self):
        self.assertTrue(WORKFLOW.is_file(), f"Workflow fehlt: {WORKFLOW}")
        return WORKFLOW.read_text(encoding="utf-8")

    def run_workflow(self, assets, tag=TAG):
        """Führt den run-Block mit den gegebenen Assets (Name -> Inhalt) aus."""
        script = run_block(self.workflow_text())
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            folders = {name: root / name for name in ("bin", "assets", "uploads", "work", "config")}
            for folder in folders.values():
                folder.mkdir()
            for name, content in assets.items():
                (folders["assets"] / name).write_bytes(content)

            gh = folders["bin"] / "gh"
            gh.write_text(FAKE_GH, encoding="utf-8", newline="\n")
            gh.chmod(0o755)
            script_file = root / "run.sh"
            script_file.write_text(script, encoding="utf-8", newline="\n")
            log = root / "gh.log"
            log.touch()

            bash = find_bash()
            # Ohne den geerbten PATH ist das echte gh unter Windows unerreichbar.
            tools = str(bash.parent) if os.name == "nt" else "/usr/bin:/bin"
            env = os.environ.copy()
            env.pop("BASH_ENV", None)
            env.pop("GITHUB_TOKEN", None)
            env.update(
                PATH=str(folders["bin"]) + os.pathsep + tools,
                TAG=tag,
                GH_TOKEN="fake-token",
                GH_REPO="example/example",
                GH_CONFIG_DIR=folders["config"].as_posix(),
                FAKE_GH_LOG=log.as_posix(),
                FAKE_GH_ASSETS=folders["assets"].as_posix(),
                FAKE_GH_UPLOADS=folders["uploads"].as_posix(),
            )

            # Vor dem Lauf sicherstellen, dass "gh" die Nachbildung ist.
            found = subprocess.run(
                [str(bash), "-c", 'cat -- "$(command -v gh)"'],
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=60,
            )
            self.assertEqual(found.stdout, FAKE_GH, "gh ist nicht die Nachbildung")

            # "bash -e" entspricht dem Standard eines run-Schritts ohne "shell:".
            result = subprocess.run(
                [str(bash), "-e", script_file.as_posix()],
                cwd=folders["work"],
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=120,
            )
            uploads = {
                file.name: file.read_text(encoding="utf-8")
                for file in folders["uploads"].iterdir()
            }
            return Release(result, log.read_text(encoding="utf-8").splitlines(), uploads)

    def test_good_case_uploads_checksums_for_both_installers(self):
        assets = {MSI: b"msi-inhalt\x00\x01", SETUP: b"setup-inhalt\x00\x02"}

        release = self.run_workflow(assets)

        self.assertEqual(release.code, 0, release.output)
        self.assertEqual(list(release.uploads), ["SHA256SUMS.txt"])
        lines = release.uploads["SHA256SUMS.txt"].splitlines()
        self.assertEqual(len(lines), 2, lines)
        sums = {}
        for line in lines:
            # Git Bash schreibt "hash *datei", Linux "hash  datei".
            match = re.fullmatch(r"([0-9a-f]{64}) [ *](.+)", line)
            self.assertIsNotNone(match, line)
            sums[match.group(2)] = match.group(1)
        expected = {name: hashlib.sha256(content).hexdigest() for name, content in assets.items()}
        self.assertEqual(sums, expected)

        downloads = [c for c in release.calls if c.startswith("gh release download ")]
        uploads = [c for c in release.calls if c.startswith("gh release upload ")]
        self.assertEqual(len(release.calls), 2, release.calls)
        self.assertEqual(len(downloads), 1, release.calls)
        self.assertTrue(downloads[0].startswith(f"gh release download {TAG} "), downloads[0])
        self.assertEqual(uploads, [f"gh release upload {TAG} SHA256SUMS.txt --clobber"])

    def assert_aborts_without_upload(self, assets):
        release = self.run_workflow(assets)

        self.assertNotEqual(release.code, 0, release.output)
        # Die Meldung prüfen: ein leeres Array bräche unter "set -u" auch ohne Zählung ab.
        self.assertIn("expected one MSI and one setup.exe", release.output)
        self.assertEqual(release.uploads, {})
        self.assertFalse(
            [c for c in release.calls if c.startswith("gh release upload ")], release.calls
        )

    def test_missing_installer_aborts_without_upload(self):
        for label, assets in (
            ("setup.exe fehlt", {MSI: b"msi"}),
            ("MSI fehlt", {SETUP: b"setup"}),
        ):
            with self.subTest(label):
                self.assert_aborts_without_upload(assets)

    def test_duplicate_installer_aborts_without_upload(self):
        for label, extra in (
            ("zwei MSIs", "BandCal_0.0.1_x64_en-US.msi"),
            ("zwei setup.exe", "BandCal_0.0.1_x64-setup.exe"),
        ):
            with self.subTest(label):
                self.assert_aborts_without_upload({MSI: b"msi", SETUP: b"setup", extra: b"alt"})

    def test_invalid_tag_reaches_no_gh_call(self):
        # Die Werte mit gültigem Ende sichern das "^" im Muster ab.
        for tag in ("", "v1", "-R", "--repo=x", "--repo=v0.4", "-Rv0.4", "v0.4;id", "v0.4 x"):
            with self.subTest(tag=tag):
                release = self.run_workflow({MSI: b"msi", SETUP: b"setup"}, tag=tag)

                self.assertNotEqual(release.code, 0, release.output)
                self.assertIn("invalid tag", release.output)
                self.assertEqual(release.calls, [])
                self.assertEqual(release.uploads, {})

    def test_valid_tags_are_accepted(self):
        for tag in ("v0.4", "v0.5.0", "v0.0.0-checksums"):
            with self.subTest(tag=tag):
                release = self.run_workflow({MSI: b"msi", SETUP: b"setup"}, tag=tag)

                self.assertEqual(release.code, 0, release.output)
                self.assertIn(f"gh release upload {tag} SHA256SUMS.txt --clobber", release.calls)

    def test_run_block_has_no_expression(self):
        # Ein Ausdruck im Shell-Text würde die Eingabe als Code einsetzen.
        self.assertNotIn("{{", run_block(self.workflow_text()))

    def test_env_passes_input_token_and_repo(self):
        # Der Shell-Test setzt diese Werte selbst, die Zuordnung prüft nur dieser Test.
        lines = [line.split(" #")[0].strip() for line in self.workflow_text().split("\n")]
        for expected in (
            "TAG: ${{ inputs.tag }}",
            "GH_TOKEN: ${{ github.token }}",
            "GH_REPO: ${{ github.repository }}",
        ):
            with self.subTest(expected):
                self.assertIn(expected, lines)
        self.assertRegex(self.workflow_text(), r"\n    inputs:\n      tag:\n")

    def test_manual_trigger_only_and_no_action(self):
        lines = self.workflow_text().split("\n")
        self.assertIn("on:", lines)
        triggers = []
        for line in lines[lines.index("on:") + 1 :]:
            if line and not line.startswith((" ", "#")):
                break
            if re.match(r"  [^ #]", line):
                triggers.append(line.strip())
        self.assertEqual(triggers, ["workflow_dispatch:"])
        self.assertFalse([line for line in lines if re.match(r"\s*(-\s+)?uses:", line)])

    def test_write_permission_only_in_job(self):
        text = self.workflow_text()
        self.assertIn("\npermissions:\n  contents: read\n", text)
        writes = [line for line in text.split("\n") if re.search(r":\s*write\b|write-all", line)]
        # Sechs Leerzeichen: unter jobs.<job>.permissions.
        self.assertEqual(writes, ["      contents: write"])
        job = text[text.index("\njobs:\n") :]
        self.assertIn("\n    permissions:\n      contents: write\n", job)
        self.assertIn("\n    timeout-minutes: 15\n", job)


if __name__ == "__main__":
    unittest.main(verbosity=2)
