#!/usr/bin/env python3
"""Tests für check_release.py.

Aufruf: python bandcal/scripts/test_check_release.py
"""

import sys

sys.dont_write_bytecode = True

import json
import shutil
import struct
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().with_name("check_release.py")

ENGINE = "^20.19.0 || ^22.13.0 || >=24.0.0"
COPYRIGHT = "Copyright (c) 2026 WhiteCapMusic"
ICO_SIZES = (16, 24, 32, 48, 64, 256)

METADATA_NAMES = {
    "authors",
    "Cargo.toml license",
    "package.json license",
    "package.json engines.node",
    "package-lock.json license",
    "package-lock.json engines.node",
    "publisher",
    "copyright",
    "licenseFile",
    "resources",
    "THIRD-PARTY-NOTICES.txt",
    "installerHooks",
    "hooks.nsh",
    "LICENSE ASCII",
    "LICENSE Copyright",
    "identifier",
    "productName",
    "upgradeCode",
    "Version",
}
ICON_NAMES = {
    "installerIcon",
    "ICO-Größen",
    "icon.svg",
    "favicon.svg",
    "index.html favicon",
    "public/vite.svg",
    "public/tauri.svg",
    "src/assets/react.svg",
    "src/App.css",
    "Mobil-Ordner",
    "build.rs",
}


def run(*args):
    result = subprocess.run(
        [sys.executable, str(SCRIPT), *args], capture_output=True, check=False
    )
    return (
        result.returncode,
        result.stdout.decode("utf-8", "replace"),
        result.stderr.decode("utf-8", "replace"),
    )


def failed(output):
    return {
        line.removeprefix("FEHLT ").split(":", 1)[0]
        for line in output.splitlines()
        if line.startswith("FEHLT ")
    }


def passed(output):
    return {
        line.removeprefix("OK ")
        for line in output.splitlines()
        if line.startswith("OK ") and not line.startswith("OK: ")
    }


def make_ico(sizes, marker=b"frame"):
    """ICO-Datei mit je einem unverwechselbaren Bild pro Größe."""
    frames = [marker + f"-{size}-".encode() * 8 for size in sizes]
    offset = 6 + 16 * len(sizes)
    header = struct.pack("<HHH", 0, 1, len(sizes))
    for size, frame in zip(sizes, frames):
        side = size % 256
        header += struct.pack("<BBBBHHII", side, side, 0, 0, 1, 32, len(frame), offset)
        offset += len(frame)
    return header + b"".join(frames)


def write(root, relative, content):
    path = root / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    if isinstance(content, str):
        content = content.encode("utf-8")
    path.write_bytes(content)


def edit_json(root, relative, change):
    path = root / relative
    data = json.loads(path.read_text(encoding="utf-8"))
    change(data)
    path.write_text(json.dumps(data), encoding="utf-8")


def replace(root, relative, old, new):
    path = root / relative
    text = path.read_bytes().decode("utf-8")
    if old not in text:
        raise AssertionError(f"{old!r} fehlt in {relative}")
    path.write_bytes(text.replace(old, new).encode("utf-8"))


def write_project(root):
    """Vollständiger Satz richtiger Dateien."""
    write(
        root,
        "LICENSE",
        f"MIT License\r\n\r\n{COPYRIGHT}\r\n\r\nPermission is hereby granted.\r\n",
    )
    write(root, "THIRD-PARTY-NOTICES.txt", "Notices\n")
    write(
        root,
        "bandcal/src-tauri/Cargo.toml",
        '[package]\nname = "bandcal"\nversion = "0.4.0"\n'
        'authors = ["WhiteCapMusic"]\nlicense = "MIT"\n',
    )
    package = {"name": "bandcal", "version": "0.4.0", "license": "MIT"}
    package["engines"] = {"node": ENGINE}
    write(root, "bandcal/package.json", json.dumps(package))
    write(
        root,
        "bandcal/package-lock.json",
        json.dumps({"name": "bandcal", "version": "0.4.0", "packages": {"": package}}),
    )
    write(
        root,
        "bandcal/src-tauri/tauri.conf.json",
        json.dumps(
            {
                "productName": "BandCal",
                "version": "0.4.0",
                "identifier": "com.bandcal.app",
                "bundle": {
                    "publisher": "WhiteCapMusic",
                    "copyright": COPYRIGHT,
                    "licenseFile": "../../LICENSE",
                    "resources": {
                        "../../THIRD-PARTY-NOTICES.txt": "THIRD-PARTY-NOTICES.txt"
                    },
                    "windows": {
                        "nsis": {
                            "installerIcon": "icons/icon.ico",
                            "installerHooks": "windows/hooks.nsh",
                        }
                    },
                },
            }
        ),
    )
    write(root, "bandcal/src-tauri/windows/hooks.nsh", "; Hook\r\n")
    write(root, "bandcal/src-tauri/icons/icon.ico", make_ico(ICO_SIZES))
    write(root, "bandcal/src-tauri/icons/icon.svg", "<svg>\n  <path/>\n</svg>\n")
    write(root, "bandcal/public/favicon.svg", "<svg>\r\n  <path/>\r\n</svg>\r\n")
    write(
        root,
        "bandcal/index.html",
        '<head>\n<link rel="icon" type="image/svg+xml" href="/favicon.svg" />\n</head>\n',
    )
    write(
        root,
        "bandcal/src-tauri/build.rs",
        'fn main() {\n    println!("cargo:rerun-if-changed=icons");\n'
        "    tauri_build::build()\n}\n",
    )


CONF = "bandcal/src-tauri/tauri.conf.json"
CARGO = "bandcal/src-tauri/Cargo.toml"
PACKAGE = "bandcal/package.json"
LOCK = "bandcal/package-lock.json"
ICONS = "bandcal/src-tauri/icons"


def conf(change):
    return lambda root: edit_json(root, CONF, change)


def bundle(change):
    return conf(lambda data: change(data["bundle"]))


def lock_root(change):
    return lambda root: edit_json(root, LOCK, lambda data: change(data["packages"][""]))


def remove(relative):
    return lambda root: (root / relative).unlink()


def add(relative, content="x"):
    return lambda root: write(root, relative, content)


# (Bezeichnung, Änderung, erwartete Menge der FEHLT-Namen)
DEVIATIONS = [
    (
        "authors",
        lambda r: replace(r, CARGO, '["WhiteCapMusic"]', '["you"]'),
        {"authors"},
    ),
    (
        "Cargo ohne license",
        lambda r: replace(r, CARGO, 'license = "MIT"\n', ""),
        {"Cargo.toml license"},
    ),
    (
        "package.json ohne license",
        lambda r: edit_json(r, PACKAGE, lambda d: d.pop("license")),
        {"package.json license"},
    ),
    (
        "engines anders",
        lambda r: edit_json(r, PACKAGE, lambda d: d["engines"].update(node=">=18")),
        {"package.json engines.node"},
    ),
    (
        "Lockfile-Wurzel ohne license",
        lock_root(lambda d: d.pop("license")),
        {"package-lock.json license"},
    ),
    (
        "Lockfile-Wurzel ohne engines",
        lock_root(lambda d: d.pop("engines")),
        {"package-lock.json engines.node"},
    ),
    ("Herausgeber fehlt", bundle(lambda b: b.pop("publisher")), {"publisher"}),
    (
        "Copyright falsch",
        bundle(lambda b: b.update(copyright="(c) jemand")),
        {"copyright"},
    ),
    ("licenseFile fehlt", bundle(lambda b: b.pop("licenseFile")), {"licenseFile"}),
    (
        "licenseFile zeigt woandershin",
        bundle(lambda b: b.update(licenseFile="../LICENSE")),
        {"licenseFile"},
    ),
    (
        "resources als Liste",
        bundle(lambda b: b.update(resources=["../../THIRD-PARTY-NOTICES.txt"])),
        {"resources"},
    ),
    (
        "Notices fehlen",
        remove("THIRD-PARTY-NOTICES.txt"),
        {"THIRD-PARTY-NOTICES.txt"},
    ),
    (
        "installerHooks fehlt",
        bundle(lambda b: b["windows"]["nsis"].pop("installerHooks")),
        {"installerHooks"},
    ),
    (
        "Hook-Datei fehlt",
        remove("bandcal/src-tauri/windows/hooks.nsh"),
        {"hooks.nsh"},
    ),
    (
        "Hook-Datei mit Umlaut",
        add("bandcal/src-tauri/windows/hooks.nsh", "; Schlüssel\n"),
        {"hooks.nsh"},
    ),
    (
        "LICENSE mit Nicht-ASCII-Zeichen",
        lambda r: replace(r, "LICENSE", "granted.", "granted \N{COPYRIGHT SIGN}."),
        {"LICENSE ASCII"},
    ),
    (
        "LICENSE mit Backslash",
        lambda r: replace(r, "LICENSE", "granted.", "granted \\."),
        {"LICENSE ASCII"},
    ),
    (
        "LICENSE mit Klammer",
        lambda r: replace(r, "LICENSE", "granted.", "granted {."),
        {"LICENSE ASCII"},
    ),
    (
        "LICENSE ohne Copyright-Zeile",
        lambda r: replace(r, "LICENSE", "2026 WhiteCapMusic", "2025 jemand"),
        {"LICENSE Copyright"},
    ),
    (
        "identifier geändert",
        conf(lambda d: d.update(identifier="com.whitecapmusic.bandcal")),
        {"identifier"},
    ),
    (
        "productName geändert",
        conf(lambda d: d.update(productName="Bandcal")),
        {"productName"},
    ),
    (
        "upgradeCode gesetzt",
        bundle(lambda b: b["windows"].update(wix={"upgradeCode": "x"})),
        {"upgradeCode"},
    ),
    (
        "Version ungleich",
        lambda r: replace(r, CARGO, 'version = "0.4.0"', 'version = "0.4.1"'),
        {"Version"},
    ),
    (
        "installerIcon fehlt",
        bundle(lambda b: b["windows"]["nsis"].pop("installerIcon")),
        {"installerIcon"},
    ),
    (
        "ICO ohne 24 px",
        add(f"{ICONS}/icon.ico", make_ico((16, 32, 48, 64, 256))),
        {"ICO-Größen"},
    ),
    ("ICO ohne Bilder", add(f"{ICONS}/icon.ico", make_ico(())), {"ICO-Größen"}),
    ("ICO fehlt", remove(f"{ICONS}/icon.ico"), {"ICO-Größen"}),
    ("icon.svg fehlt", remove(f"{ICONS}/icon.svg"), {"icon.svg", "favicon.svg"}),
    (
        "favicon ungleich icon.svg",
        add("bandcal/public/favicon.svg", "<svg/>"),
        {"favicon.svg"},
    ),
    ("favicon fehlt", remove("bandcal/public/favicon.svg"), {"favicon.svg"}),
    (
        "index.html zeigt auf vite.svg",
        lambda r: replace(r, "bandcal/index.html", "/favicon.svg", "/vite.svg"),
        {"index.html favicon"},
    ),
    ("vite.svg noch da", add("bandcal/public/vite.svg"), {"public/vite.svg"}),
    ("tauri.svg noch da", add("bandcal/public/tauri.svg"), {"public/tauri.svg"}),
    (
        "react.svg noch da",
        add("bandcal/src/assets/react.svg"),
        {"src/assets/react.svg"},
    ),
    ("App.css noch da", add("bandcal/src/App.css"), {"src/App.css"}),
    ("Ordner android", add(f"{ICONS}/android/x"), {"Mobil-Ordner"}),
    ("Ordner ios", add(f"{ICONS}/ios/x"), {"Mobil-Ordner"}),
    (
        "build.rs nur mit Kommentar",
        lambda r: replace(
            r, "bandcal/src-tauri/build.rs", "    println!", "    // println!"
        ),
        {"build.rs"},
    ),
]


class SourceTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.base = Path(temp.name)
        self.good = self.base / "gut"
        write_project(self.good)

    def source(self, root, *args):
        return run("source", "--root", str(root), *args)

    def test_complete_project_passes(self):
        code, out, err = self.source(self.good)
        self.assertEqual(failed(out), set(), out + err)
        self.assertEqual(passed(out), METADATA_NAMES | ICON_NAMES)
        self.assertEqual(code, 0, out + err)
        self.assertIn(f"OK: {len(METADATA_NAMES | ICON_NAMES)} Prüfungen", out)

    def test_each_deviation_names_its_check(self):
        for index, (label, change, expected) in enumerate(DEVIATIONS):
            with self.subTest(label):
                root = self.base / str(index)
                shutil.copytree(self.good, root)
                change(root)
                code, out, err = self.source(root)
                self.assertEqual(failed(out), expected, out + err)
                self.assertEqual(code, 1, out + err)

    def test_every_check_has_a_deviation(self):
        covered = set().union(*(expected for _, _, expected in DEVIATIONS))
        self.assertEqual(covered, METADATA_NAMES | ICON_NAMES)

    def test_only_selects_one_group(self):
        for group, names in (("metadata", METADATA_NAMES), ("icon", ICON_NAMES)):
            with self.subTest(group):
                code, out, err = self.source(self.good, "--only", group)
                self.assertEqual(passed(out), names, out + err)
                self.assertEqual(code, 0, out + err)

    def test_unreadable_input_is_exit_2(self):
        for relative in (CONF, CARGO, PACKAGE, LOCK, "LICENSE"):
            with self.subTest(relative):
                root = self.base / Path(relative).name
                shutil.copytree(self.good, root)
                (root / relative).unlink()
                code, out, err = self.source(root)
                self.assertEqual(code, 2, out + err)
                self.assertIn("Abbruch", err)


if __name__ == "__main__":
    sys.stderr.reconfigure(encoding="utf-8")
    unittest.main()
