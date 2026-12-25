#!/usr/bin/env python3
"""Tests für check_release.py.

Aufruf: python bandcal/scripts/test_check_release.py
"""

import sys

sys.dont_write_bytecode = True

import contextlib
import copy
import hashlib
import io
import json
import os
import shutil
import struct
import subprocess
import tempfile
import unittest
from pathlib import Path

import check_release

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
    "icon-klein.svg",
    "favicon.svg",
    "index.html favicon",
    "public/vite.svg",
    "public/tauri.svg",
    "src/assets/react.svg",
    "src/App.css",
    "Mobil-Ordner",
    "build.rs",
}


def run(*args, env=None):
    result = subprocess.run(
        [sys.executable, str(SCRIPT), *args],
        capture_output=True,
        check=False,
        env={**os.environ, **(env or {})},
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


BIG_SVG = '<svg>\n  <path id="gross"/>\n</svg>\n'
FAVICON_LINK = '<link rel="icon" type="image/svg+xml" href="/favicon.svg" />'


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
    write(root, "bandcal/src-tauri/icons/icon.svg", BIG_SVG)
    write(root, "bandcal/src-tauri/icons/icon-klein.svg", "<svg>\n  <path/>\n</svg>\n")
    write(root, "bandcal/public/favicon.svg", "<svg>\r\n  <path/>\r\n</svg>\r\n")
    write(root, "bandcal/index.html", f"<head>\n{FAVICON_LINK}\n</head>\n")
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
    ("icon.svg fehlt", remove(f"{ICONS}/icon.svg"), {"icon.svg"}),
    (
        "icon-klein.svg fehlt",
        remove(f"{ICONS}/icon-klein.svg"),
        {"icon-klein.svg", "favicon.svg"},
    ),
    (
        "favicon ungleich icon-klein.svg",
        add("bandcal/public/favicon.svg", "<svg/>"),
        {"favicon.svg"},
    ),
    (
        "favicon aus der großen Zeichnung",
        add("bandcal/public/favicon.svg", BIG_SVG),
        {"favicon.svg"},
    ),
    ("favicon fehlt", remove("bandcal/public/favicon.svg"), {"favicon.svg"}),
    (
        "index.html zeigt auf vite.svg",
        lambda r: replace(r, "bandcal/index.html", "/favicon.svg", "/vite.svg"),
        {"index.html favicon"},
    ),
    (
        "zweiter icon-Link ist falsch",
        lambda r: replace(
            r,
            "bandcal/index.html",
            "</head>",
            '<link rel="icon" href="/vite.svg" />\n</head>',
        ),
        {"index.html favicon"},
    ),
    (
        "Favicon-Link auskommentiert",
        lambda r: replace(
            r, "bandcal/index.html", FAVICON_LINK, f"<!--\n{FAVICON_LINK}\n-->"
        ),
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


VERSION = "0.4.1"
MSI_NAMES = {
    "Herausgeber MSI",
    "Version MSI",
    "UpgradeCode",
    "ProductIcon",
    "ARPPRODUCTICON",
    "Lizenzseite erreichbar",
    "Lizenzseite Text",
    "Notices MSI",
}
EXE_NAMES = {"Herausgeber exe", "Copyright exe", "Version exe", "Icon exe"}
SETUP_NAMES = {"Copyright setup.exe", "Version setup.exe", "Icon setup.exe"}
NSI_NAMES = {
    "Herausgeber nsi",
    "Copyright nsi",
    "Version nsi",
    "Lizenzseite nsi",
    "Icon nsi",
    "Notices nsi",
    "Hook nsi",
}

NOTICES_LINE = '    File /a "/oname=THIRD-PARTY-NOTICES.txt" "D:\\x\\THIRD-PARTY-NOTICES.txt"\n'
HOOK_LINE = '!include "D:\\x\\windows\\hooks.nsh"\n'
NSI = (
    HOOK_LINE
    + '!define MANUFACTURER "WhiteCapMusic"\n'
    + f'!define COPYRIGHT "{COPYRIGHT}"\n'
    + f'!define VERSION "{VERSION}"\n'
    + '!define LICENSE "D:\\x\\LICENSE"\n'
    + '!define INSTALLERICON "D:\\x\\icon.ico"\n'
    + "Section Install\n"
    + "  ; Copy resources\n"
    + NOTICES_LINE
    + "SectionEnd\n"
    + "Section Uninstall\nSectionEnd\n"
)

# Die Zeilen, wie sie in der v0.4-MSI stehen: LicenseAgreementDlg ist da,
# wird aber von der späteren Zeile nach InstallDirDlg überschrieben.
SKIPPED_LICENSE = [
    {"argument": "InstallDirDlg", "condition": "1", "ordering": "2"},
    {"argument": "LicenseAgreementDlg", "condition": "NOT Installed", "ordering": "1"},
    {"argument": "VerifyReadyDlg", "condition": "Installed AND PATCH", "ordering": "1"},
]
SHOWN_LICENSE = SKIPPED_LICENSE[1:]


def good_facts():
    ico = make_ico(ICO_SIZES)
    binary = b"MZ" + b"".join(frame for _, frame in check_release.ico_images(ico))
    return {
        "msi": {
            "manufacturer": "WhiteCapMusic",
            "version": VERSION,
            "upgrade_code": "{C8EFB107-0390-5FCD-9B53-B9A2C9846F45}",
            "product_icon": ico,
            "arp_icon": "ProductIcon",
            "welcome_next": copy.deepcopy(SHOWN_LICENSE),
            "license_text": "{\\rtf1 MIT License\\par\n" + COPYRIGHT + "\\par}",
            "notices": b"Notices\r\n",
        },
        "exe": {
            "company": "WhiteCapMusic",
            "copyright": COPYRIGHT,
            "version": VERSION,
            "data": binary,
        },
        "setup": {"copyright": COPYRIGHT, "version": VERSION, "data": binary},
        "nsi": NSI,
    }


def setting(part, key, value):
    return lambda facts: facts[part].update({key: value})


# Alle Bilder der ICO-Datei außer dem letzten.
PARTIAL_BINARY = b"MZ" + b"".join(
    frame for _, frame in check_release.ico_images(make_ico(ICO_SIZES))[:-1]
)


def nsi_without(old, new=""):
    def change(facts):
        if old not in facts["nsi"]:
            raise AssertionError(f"{old!r} fehlt in der nsi")
        facts["nsi"] = facts["nsi"].replace(old, new)

    return change


BUNDLE_DEVIATIONS = [
    ("MSI-Herausgeber", setting("msi", "manufacturer", "bandcal"), "Herausgeber MSI"),
    ("MSI-Version", setting("msi", "version", "0.4.0"), "Version MSI"),
    ("anderer UpgradeCode", setting("msi", "upgrade_code", "{0}"), "UpgradeCode"),
    ("fremdes ProductIcon", setting("msi", "product_icon", b"x"), "ProductIcon"),
    ("kein ProductIcon", setting("msi", "product_icon", None), "ProductIcon"),
    ("ohne ARPPRODUCTICON", setting("msi", "arp_icon", None), "ARPPRODUCTICON"),
    (
        "Lizenzseite übersprungen",
        setting("msi", "welcome_next", SKIPPED_LICENSE),
        "Lizenzseite erreichbar",
    ),
    (
        "gleiche Reihenfolge",
        setting(
            "msi",
            "welcome_next",
            [{**row, "ordering": "1"} for row in SKIPPED_LICENSE],
        ),
        "Lizenzseite erreichbar",
    ),
    (
        "unbekannte Bedingung",
        setting(
            "msi",
            "welcome_next",
            SHOWN_LICENSE
            + [{"argument": "InstallDirDlg", "condition": "FOO", "ordering": "9"}],
        ),
        "Lizenzseite erreichbar",
    ),
    (
        "kein Weiter-Ziel",
        setting("msi", "welcome_next", []),
        "Lizenzseite erreichbar",
    ),
    (
        "Beispieltext",
        setting("msi", "license_text", "{\\rtf1 Lorem ipsum}"),
        "Lizenzseite Text",
    ),
    ("ohne Notices", setting("msi", "notices", None), "Notices MSI"),
    ("andere Notices", setting("msi", "notices", b"alt\n"), "Notices MSI"),
    ("exe-Herausgeber", setting("exe", "company", "bandcal"), "Herausgeber exe"),
    ("exe-Copyright", setting("exe", "copyright", ""), "Copyright exe"),
    ("exe-Version", setting("exe", "version", "0.4.0"), "Version exe"),
    ("exe ohne Icon", setting("exe", "data", b"MZ"), "Icon exe"),
    ("exe mit einem Teil der Bilder", setting("exe", "data", PARTIAL_BINARY), "Icon exe"),
    (
        "setup mit einem Teil der Bilder",
        setting("setup", "data", PARTIAL_BINARY),
        "Icon setup.exe",
    ),
    ("setup-Copyright", setting("setup", "copyright", None), "Copyright setup.exe"),
    ("setup-Version", setting("setup", "version", "0.4.0"), "Version setup.exe"),
    ("setup ohne Icon", setting("setup", "data", b"MZ"), "Icon setup.exe"),
    (
        "nsi-Herausgeber",
        nsi_without('"WhiteCapMusic"', '"bandcal"'),
        "Herausgeber nsi",
    ),
    ("nsi-Copyright", nsi_without(f'"{COPYRIGHT}"', '""'), "Copyright nsi"),
    ("nsi-Version", nsi_without(f'"{VERSION}"', '"0.4.0"'), "Version nsi"),
    ("nsi ohne Lizenz", nsi_without('"D:\\x\\LICENSE"', '""'), "Lizenzseite nsi"),
    ("nsi ohne Icon", nsi_without('"D:\\x\\icon.ico"', '""'), "Icon nsi"),
    ("nsi kopiert keine Notices", nsi_without(NOTICES_LINE), "Notices nsi"),
    (
        "Notices nur beim Deinstallieren",
        nsi_without(
            NOTICES_LINE + "SectionEnd\nSection Uninstall\n",
            "SectionEnd\nSection Uninstall\n" + NOTICES_LINE,
        ),
        "Notices nsi",
    ),
    ("nsi ohne Hook", nsi_without(HOOK_LINE), "Hook nsi"),
    ("Hook nur im Kommentar", nsi_without(HOOK_LINE, "; " + HOOK_LINE), "Hook nsi"),
]


class BundleEvaluationTest(unittest.TestCase):
    """Die Bewertung mit gestellten Werten: jede Prüfung einmal grün und rot."""

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.repo = Path(temp.name)
        write(self.repo, "THIRD-PARTY-NOTICES.txt", "Notices\n")

    def evaluate(self, facts, expect_hook=True, repo=None):
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            report = check_release.Report()
            check_release.evaluate_bundle(
                report,
                facts,
                version=VERSION,
                ico=make_ico(ICO_SIZES),
                repo=repo or self.repo,
                expect_hook=expect_hook,
            )
        return output.getvalue()

    def test_complete_package_passes(self):
        out = self.evaluate(good_facts())
        self.assertEqual(failed(out), set(), out)
        self.assertEqual(passed(out), MSI_NAMES | EXE_NAMES | SETUP_NAMES | NSI_NAMES)

    def test_each_deviation_names_its_check(self):
        for label, change, expected in BUNDLE_DEVIATIONS:
            with self.subTest(label):
                facts = good_facts()
                change(facts)
                out = self.evaluate(facts)
                self.assertEqual(failed(out), {expected}, out)

    def test_every_check_has_a_deviation(self):
        covered = {expected for _, _, expected in BUNDLE_DEVIATIONS}
        self.assertEqual(covered, MSI_NAMES | EXE_NAMES | SETUP_NAMES | NSI_NAMES)

    def test_hook_must_be_absent_when_not_expected(self):
        out = self.evaluate(good_facts(), expect_hook=False)
        self.assertEqual(failed(out), {"Hook nsi"}, out)
        facts = good_facts()
        nsi_without(HOOK_LINE)(facts)
        out = self.evaluate(facts, expect_hook=False)
        self.assertEqual(failed(out), set(), out)
        self.assertIn("Hook nsi", passed(out))

    def test_only_setup_facts_check_setup_and_nsi(self):
        facts = good_facts()
        del facts["msi"], facts["exe"]
        out = self.evaluate(facts)
        self.assertEqual(passed(out), SETUP_NAMES | NSI_NAMES, out)

    def test_without_nsi_no_nsi_lines(self):
        facts = good_facts()
        facts["nsi"] = None
        out = self.evaluate(facts)
        self.assertEqual(passed(out), MSI_NAMES | EXE_NAMES | SETUP_NAMES, out)

    def test_unusable_ico_is_rejected(self):
        good = make_ico((16, 32))
        empty = bytearray(good)
        struct.pack_into("<I", empty, 6 + 8, 0)  # Länge des ersten Bildes
        for label, data in (
            ("keine ICO", b"PNG-Datei"),
            ("ohne Bilder", make_ico(())),
            ("leeres Bild", bytes(empty)),
            ("abgeschnitten", good[:-1]),
        ):
            with self.subTest(label), self.assertRaises(ValueError):
                check_release.ico_images(data)

    def test_missing_notices_need_no_repo_file(self):
        facts = good_facts()
        facts["msi"]["notices"] = None
        out = self.evaluate(facts, repo=self.repo / "leer")
        self.assertEqual(failed(out), {"Notices MSI"}, out)

    def test_packaged_notices_without_repo_file_abort(self):
        with self.assertRaises(FileNotFoundError):
            self.evaluate(good_facts(), repo=self.repo / "leer")


def main_tree():
    result = subprocess.run(
        ["git", "rev-parse", "--path-format=absolute", "--git-common-dir"],
        cwd=SCRIPT.parent,
        capture_output=True,
        check=True,
    )
    return Path(result.stdout.decode("utf-8").strip()).parent


def sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


class BaselineV04Test(unittest.TestCase):
    """Gegenprobe an den veröffentlichten v0.4-Installern, nur lesend."""

    MSI_SHA = "24c19504c73424cc3b66a3f9e3d2efab0f17e66e8fb2d17b669818503f3e8627"
    SETUP_SHA = "29066e4d0cedd5e679e97f7442dc19669cf2635e83a870fa877e7d6a02a9fc4e"
    MISSING = {
        "Herausgeber MSI",
        "Herausgeber exe",
        "Copyright exe",
        "Copyright setup.exe",
        "Lizenzseite erreichbar",
        "Lizenzseite Text",
        "Notices MSI",
        "Icon setup.exe",
    }

    @classmethod
    def setUpClass(cls):
        bundle = main_tree() / "bandcal/src-tauri/target/release/bundle"
        cls.msi = bundle / "msi/BandCal_0.4.0_x64_en-US.msi"
        cls.setup_exe = bundle / "nsis/BandCal_0.4.0_x64-setup.exe"
        for path, digest in ((cls.msi, cls.MSI_SHA), (cls.setup_exe, cls.SETUP_SHA)):
            if not path.is_file():
                raise AssertionError(f"v0.4-Installer fehlt: {path}")
            if sha256(path) != digest:
                raise AssertionError(f"nicht der veröffentlichte v0.4-Stand: {path}")
        temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        cls.temp = Path(temp.name)
        # Das Icon von v0.4, denn die Datei im Arbeitsbaum wird ausgetauscht.
        cls.old_ico = cls.temp / "alt.ico"
        cls.old_ico.write_bytes(
            subprocess.run(
                ["git", "show", "b33233a:bandcal/src-tauri/icons/icon.ico"],
                cwd=SCRIPT.parent,
                capture_output=True,
                check=True,
            ).stdout
        )

    def tearDown(self):
        self.assertEqual(sha256(self.msi), self.MSI_SHA)
        self.assertEqual(sha256(self.setup_exe), self.SETUP_SHA)

    def bundle(self, *args, ico=None, version="0.4.0", env=None):
        return run(
            "bundle",
            "--msi",
            str(self.msi),
            "--setup",
            str(self.setup_exe),
            "--version",
            version,
            "--ico",
            str(ico or self.old_ico),
            *args,
            env=env,
        )

    def test_reports_exactly_the_known_gaps(self):
        scratch = self.temp / "scratch"
        scratch.mkdir()
        code, out, err = self.bundle(env={"TEMP": str(scratch), "TMP": str(scratch)})
        self.assertEqual(failed(out), self.MISSING, out + err)
        self.assertEqual(passed(out), (MSI_NAMES | EXE_NAMES | SETUP_NAMES) - self.MISSING)
        self.assertIn("UpgradeCode", passed(out))
        self.assertEqual(code, 1, out + err)
        self.assertEqual(list(scratch.glob("bandcal-check-*")), [])

    def test_foreign_icon_is_missing_everywhere(self):
        foreign = self.temp / "fremd.ico"
        foreign.write_bytes(make_ico(ICO_SIZES, b"fremd"))
        code, out, err = self.bundle(ico=foreign)
        expected = self.MISSING | {"Icon exe", "ProductIcon"}
        self.assertEqual(failed(out), expected, out + err)
        self.assertEqual(code, 1, out + err)

    def test_wrong_version(self):
        code, out, err = self.bundle(version="9.9.9")
        versions = {"Version MSI", "Version exe", "Version setup.exe"}
        self.assertEqual(failed(out), self.MISSING | versions, out + err)
        self.assertEqual(code, 1, out + err)

    def test_exe_option_replaces_the_exe_from_the_msi(self):
        code, out, err = self.bundle("--exe", str(self.setup_exe))
        # Die setup.exe hat weder das App-Icon noch einen CompanyName.
        self.assertEqual(failed(out), self.MISSING | {"Icon exe"}, out + err)
        self.assertEqual(code, 1, out + err)

    def test_only_setup_reads_setup_and_nsi(self):
        nsi = self.temp / "installer.nsi"
        nsi.write_text(NSI.replace(VERSION, "0.4.0"), encoding="utf-8-sig")
        code, out, err = run(
            "bundle",
            "--only-setup",
            "--setup",
            str(self.setup_exe),
            "--version",
            "0.4.0",
            "--ico",
            str(self.old_ico),
            "--nsi",
            str(nsi),
        )
        expected = {"Copyright setup.exe", "Icon setup.exe"}
        self.assertEqual(failed(out), expected, out + err)
        self.assertEqual(passed(out), (SETUP_NAMES | NSI_NAMES) - expected)
        self.assertEqual(code, 1, out + err)

    def test_missing_input_or_tool_is_exit_2(self):
        gone = str(self.temp / "gibt-es-nicht")
        cases = {
            "msi fehlt": ("--msi", gone),
            "setup fehlt": ("--setup", gone),
            "ico fehlt": ("--ico", gone),
            "nsi fehlt": ("--nsi", gone),
            "exe fehlt": ("--exe", gone),
            "expect-hook ohne nsi": ("--expect-hook", "no"),
        }
        for label, args in cases.items():
            with self.subTest(label):
                code, out, err = self.bundle(*args)
                self.assertEqual(code, 2, out + err)
                self.assertEqual(passed(out) | failed(out), set())
        with self.subTest("only-setup mit msi"):
            nsi = self.temp / "ganz.nsi"
            nsi.write_text(NSI, encoding="utf-8")
            code, out, err = self.bundle("--only-setup", "--nsi", str(nsi))
            self.assertEqual(code, 2, out + err)
            self.assertIn("--msi", err)
        with self.subTest("dark.exe fehlt"):
            code, out, err = self.bundle(env={"LOCALAPPDATA": str(self.temp)})
            self.assertEqual(code, 2, out + err)
            self.assertIn("dark.exe", err)
        with self.subTest("only-setup ohne nsi"):
            code, out, err = run(
                "bundle",
                "--only-setup",
                "--setup",
                str(self.setup_exe),
                "--version",
                "0.4.0",
            )
            self.assertEqual(code, 2, out + err)
            self.assertIn("--nsi", err)


if __name__ == "__main__":
    sys.stderr.reconfigure(encoding="utf-8")
    unittest.main()
