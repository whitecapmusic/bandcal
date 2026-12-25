#!/usr/bin/env python3
"""Prüft Metadaten und Icon eines Releases in den Quelldateien.

Aufruf:
    check_release.py source [--root <Ordner>] [--only metadata|icon]

    --root   Wurzel des Repos, sonst die, in der dieses Skript liegt
    --only   nur eine der beiden Gruppen prüfen

Je Prüfung eine Zeile "OK <name>" oder "FEHLT <name>: <Ist>".
Exit 0: in Ordnung, 1: etwas fehlt, 2: falscher Aufruf oder unlesbare Eingabe.
"""

import argparse
import json
import os
import re
import struct
import sys
import tomllib
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]

PUBLISHER = "WhiteCapMusic"
COPYRIGHT = "Copyright (c) 2026 WhiteCapMusic"
LICENSE_ID = "MIT"
NODE_ENGINE = "^20.19.0 || ^22.13.0 || >=24.0.0"
IDENTIFIER = "com.bandcal.app"
PRODUCT_NAME = "BandCal"
RESOURCES = {"../../THIRD-PARTY-NOTICES.txt": "THIRD-PARTY-NOTICES.txt"}
HOOKS = "windows/hooks.nsh"
ICON_PATH = "icons/icon.ico"
ICON_SIZES = (16, 24, 32, 48, 64, 256)
OBSOLETE = ("public/vite.svg", "public/tauri.svg", "src/assets/react.svg", "src/App.css")


class Report:
    """Gibt je Prüfung eine Zeile aus und zählt mit."""

    def __init__(self):
        self.total = 0
        self.missing = 0

    def check(self, name, ok, actual):
        self.total += 1
        if ok:
            print(f"OK {name}")
        else:
            self.missing += 1
            print(f"FEHLT {name}: {actual}")

    def equal(self, name, actual, expected):
        self.check(name, actual == expected, repr(actual))

    def finish(self):
        if self.missing:
            print(f"FEHLER: {self.missing} von {self.total} Prüfungen")
            return 1
        print(f"OK: {self.total} Prüfungen")
        return 0


def read_text(path):
    return Path(path).read_text(encoding="utf-8-sig")


def text_or_none(path):
    """Inhalt mit angeglichenen Zeilenenden, None für eine fehlende Datei."""
    return read_text(path) if Path(path).is_file() else None


def ico_images(data):
    """Kantenlänge und Bytes jedes Bildes einer ICO-Datei.

    Leere oder abgeschnittene Bilder sind ein Fehler: eine leere Bytefolge
    käme in jeder Datei "vor".
    """
    if len(data) < 6 or struct.unpack_from("<HH", data) != (0, 1):
        raise ValueError("keine ICO-Datei")
    count = struct.unpack_from("<H", data, 4)[0]
    if count == 0 or len(data) < 6 + 16 * count:
        raise ValueError(f"ICO-Verzeichnis unbrauchbar ({count} Bilder)")
    images = []
    for index in range(count):
        entry = 6 + 16 * index
        width = data[entry] or 256
        length, offset = struct.unpack_from("<II", data, entry + 8)
        frame = data[offset : offset + length]
        if length == 0 or len(frame) != length:
            raise ValueError(f"ICO-Bild {index} ist leer oder abgeschnitten")
        images.append((width, frame))
    return images


def check_metadata(report, root):
    app = root / "bandcal"
    tauri = app / "src-tauri"
    package = tomllib.loads(read_text(tauri / "Cargo.toml"))["package"]
    manifest = json.loads(read_text(app / "package.json"))
    lock = json.loads(read_text(app / "package-lock.json"))["packages"][""]
    conf = json.loads(read_text(tauri / "tauri.conf.json"))
    license_text = (root / "LICENSE").read_bytes()
    bundle = conf.get("bundle", {})
    windows = bundle.get("windows", {})

    report.equal("authors", package.get("authors"), [PUBLISHER])
    report.equal("Cargo.toml license", package.get("license"), LICENSE_ID)
    for name, data in (("package.json", manifest), ("package-lock.json", lock)):
        report.equal(f"{name} license", data.get("license"), LICENSE_ID)
        engine = data.get("engines", {}).get("node")
        report.equal(f"{name} engines.node", engine, NODE_ENGINE)

    report.equal("publisher", bundle.get("publisher"), PUBLISHER)
    report.equal("copyright", bundle.get("copyright"), COPYRIGHT)
    license_file = bundle.get("licenseFile")
    report.check(
        "licenseFile",
        isinstance(license_file, str)
        and os.path.normpath(tauri / license_file) == os.path.normpath(root / "LICENSE"),
        repr(license_file),
    )
    report.equal("resources", bundle.get("resources"), RESOURCES)
    notices = root / "THIRD-PARTY-NOTICES.txt"
    report.check("THIRD-PARTY-NOTICES.txt", notices.is_file(), "Datei fehlt")

    hooks = windows.get("nsis", {}).get("installerHooks")
    report.equal("installerHooks", hooks, HOOKS)
    hook_file = tauri / HOOKS
    report.check(
        "hooks.nsh",
        hook_file.is_file() and hook_file.read_bytes().isascii(),
        "nicht reines ASCII" if hook_file.is_file() else "Datei fehlt",
    )

    forbidden = sorted(
        {chr(byte) for byte in license_text if byte > 127 or chr(byte) in "\\{}"}
    )
    report.check("LICENSE ASCII", not forbidden, f"unzulässige Zeichen {forbidden!a}")
    report.check(
        "LICENSE Copyright",
        COPYRIGHT.encode() in license_text.splitlines(),
        f"Zeile {COPYRIGHT!r} fehlt",
    )

    report.equal("identifier", conf.get("identifier"), IDENTIFIER)
    report.equal("productName", conf.get("productName"), PRODUCT_NAME)
    upgrade_code = windows.get("wix", {}).get("upgradeCode")
    report.check("upgradeCode", upgrade_code is None, f"gesetzt: {upgrade_code!r}")

    versions = {
        "Cargo.toml": package.get("version"),
        "package.json": manifest.get("version"),
        "tauri.conf.json": conf.get("version"),
    }
    first = versions["tauri.conf.json"]
    report.check(
        "Version",
        bool(first) and all(value == first for value in versions.values()),
        repr(versions),
    )


def check_icon(report, root):
    app = root / "bandcal"
    tauri = app / "src-tauri"
    conf = json.loads(read_text(tauri / "tauri.conf.json"))
    html = read_text(app / "index.html")
    build_script = read_text(tauri / "build.rs")

    nsis = conf.get("bundle", {}).get("windows", {}).get("nsis", {})
    report.equal("installerIcon", nsis.get("installerIcon"), ICON_PATH)

    ico = tauri / ICON_PATH
    try:
        sizes = sorted({width for width, _ in ico_images(ico.read_bytes())})
        actual = f"vorhanden {sizes}"
    except (OSError, ValueError) as error:
        sizes, actual = [], str(error)
    report.check("ICO-Größen", set(ICON_SIZES) <= set(sizes), actual)

    source = text_or_none(tauri / "icons/icon.svg")
    report.check("icon.svg", source is not None, "Datei fehlt")
    favicon = text_or_none(app / "public/favicon.svg")
    report.check(
        "favicon.svg",
        source is not None and favicon == source,
        "Datei fehlt" if favicon is None else "weicht von icons/icon.svg ab",
    )
    links = [
        tag for tag in re.findall(r"<link\b[^>]*>", html) if 'rel="icon"' in tag
    ]
    report.check(
        "index.html favicon",
        bool(links) and all('href="/favicon.svg"' in tag for tag in links),
        repr(links),
    )
    for relative in OBSOLETE:
        report.check(relative, not (app / relative).exists(), "noch vorhanden")
    mobile = [name for name in ("android", "ios") if (tauri / "icons" / name).exists()]
    report.check("Mobil-Ordner", not mobile, f"unter icons: {mobile}")
    report.check(
        "build.rs",
        re.search(
            r'^\s*println!\s*\(\s*"cargo::?rerun-if-changed=icons/?"',
            build_script,
            re.MULTILINE,
        )
        is not None,
        "kein rerun-if-changed=icons",
    )


def evaluate_bundle(report, facts, *, version, ico, repo, expect_hook):
    """Noch ohne Prüfungen."""


def run_source(args):
    root = Path(args.root).resolve() if args.root else REPO
    report = Report()
    if args.only != "icon":
        check_metadata(report, root)
    if args.only != "metadata":
        check_icon(report, root)
    return report.finish()


def main():
    parser = argparse.ArgumentParser(
        description="Release-Prüfung für BandCal", allow_abbrev=False
    )
    commands = parser.add_subparsers(dest="command", required=True)
    source = commands.add_parser("source", allow_abbrev=False)
    source.add_argument("--root")
    source.add_argument("--only", choices=("metadata", "icon"))
    source.set_defaults(run=run_source)
    bundle = commands.add_parser("bundle", allow_abbrev=False)
    for option in ("--msi", "--setup", "--version", "--nsi", "--ico", "--exe"):
        bundle.add_argument(option)
    bundle.add_argument("--expect-hook", choices=("yes", "no"))
    bundle.add_argument("--only-setup", action="store_true")
    bundle.set_defaults(run=lambda _: 0)
    args = parser.parse_args()
    return args.run(args)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    sys.stderr.reconfigure(encoding="utf-8")
    try:
        sys.exit(main())
    except Exception as error:  # sonst Exit 1, nicht von einem Verstoß zu trennen
        print(f"Abbruch: {type(error).__name__}: {error}", file=sys.stderr)
        sys.exit(2)
