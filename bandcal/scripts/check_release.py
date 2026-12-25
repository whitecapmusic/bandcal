#!/usr/bin/env python3
"""Prüft Metadaten und Icon eines Releases, in den Quellen und in den Installern.

Aufruf:
    check_release.py source [--root <Ordner>] [--only metadata|icon]
    check_release.py bundle --msi <Datei> --setup <Datei> --version X.Y.Z
                     [--nsi <installer.nsi>] [--expect-hook yes|no]
                     [--ico <Datei>] [--exe <Datei>]
    check_release.py bundle --only-setup --setup <Datei> --version X.Y.Z
                     --nsi <installer.nsi> [--expect-hook yes|no] [--ico <Datei>]

    --root         Wurzel des Repos, sonst die, in der dieses Skript liegt
    --only         nur eine der beiden Gruppen prüfen
    --nsi          auch das erzeugte NSIS-Skript prüfen
    --expect-hook  ob das NSIS-Skript hooks.nsh einbindet, Vorgabe yes
    --ico          Sollbild, sonst bandcal/src-tauri/icons/icon.ico
    --exe          zu prüfende exe, sonst die aus der MSI
    --only-setup   nur setup.exe und NSIS-Skript, für einen Bau ohne MSI

bundle liest nur: Es zerlegt die MSI mit dark.exe und fragt über powershell.exe
ihre Dialogtabellen und die Versionsangaben ab. Nichts wird installiert oder
gestartet.

Je Prüfung eine Zeile "OK <name>" oder "FEHLT <name>: <Ist>".
Exit 0: in Ordnung, 1: etwas fehlt, 2: falscher Aufruf oder unlesbare Eingabe.
"""

import argparse
import json
import os
import re
import struct
import subprocess
import sys
import tempfile
import tomllib
import xml.etree.ElementTree as ET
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
UPGRADE_CODE = "c8efb107-0390-5fcd-9b53-b9a2c9846f45"
MAIN_BINARY = "bandcal.exe"
NOTICES = "THIRD-PARTY-NOTICES.txt"
WIX = "{http://schemas.microsoft.com/wix/2006/wi}"

# Die PowerShell-Skripte kommen ohne doppelte Anführungszeichen aus, damit sie
# unverändert als ein Argument ankommen. Der Dateipfad kommt als
# Umgebungsvariable, sonst verfälscht ihn der Gedankenstrich im Ordnernamen.
POWERSHELL_HEAD = """
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = New-Object Text.UTF8Encoding $false
"""

VERSION_INFO = """
$info = (Get-Item -LiteralPath $env:BANDCAL_CHECK_FILE).VersionInfo
ConvertTo-Json -Compress @{
  company = $info.CompanyName
  copyright = $info.LegalCopyright
  version = $info.ProductVersion
}
"""

# OpenDatabase mit 0 öffnet nur lesend.
MSI_DIALOGS = """
$installer = New-Object -ComObject WindowsInstaller.Installer
$database = $installer.GetType().InvokeMember(
  'OpenDatabase', 'InvokeMethod', $null, $installer, @($env:BANDCAL_CHECK_FILE, 0))
function Rows($sql, $names) {
  $view = $database.GetType().InvokeMember(
    'OpenView', 'InvokeMethod', $null, $database, @($sql))
  $null = $view.GetType().InvokeMember('Execute', 'InvokeMethod', $null, $view, $null)
  while ($true) {
    $record = $view.GetType().InvokeMember('Fetch', 'InvokeMethod', $null, $view, $null)
    if ($null -eq $record) { break }
    $row = @{}
    for ($i = 0; $i -lt $names.Count; $i++) {
      $row[$names[$i]] = $record.GetType().InvokeMember(
        'StringData', 'GetProperty', $null, $record, [object[]]@([int]($i + 1)))
    }
    $row
  }
  $null = $view.GetType().InvokeMember('Close', 'InvokeMethod', $null, $view, $null)
}
$next = @(Rows ('SELECT `Argument`, `Condition`, `Ordering` FROM `ControlEvent` ' +
  'WHERE `Dialog_` = ''WelcomeDlg'' AND `Control_` = ''Next'' ' +
  'AND `Event` = ''NewDialog''') @('argument', 'condition', 'ordering'))
$text = @(Rows ('SELECT `Text` FROM `Control` WHERE ' +
  '`Dialog_` = ''LicenseAgreementDlg'' AND `Control` = ''LicenseText''') @('text'))
ConvertTo-Json -Compress -Depth 4 @{ next = $next; text = $text }
"""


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
    report.check(NOTICES, (root / NOTICES).is_file(), "Datei fehlt")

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
    # Ein auskommentierter Link lädt kein Favicon.
    html = re.sub(r"<!--.*?-->", "", read_text(app / "index.html"), flags=re.DOTALL)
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

    large = text_or_none(tauri / "icons/icon.svg")
    report.check("icon.svg", large is not None, "Datei fehlt")
    # Der Browser-Tab ist klein, dafür gibt es eine eigene Zeichnung.
    small = text_or_none(tauri / "icons/icon-klein.svg")
    report.check("icon-klein.svg", small is not None, "Datei fehlt")
    favicon = text_or_none(app / "public/favicon.svg")
    report.check(
        "favicon.svg",
        small is not None and favicon == small,
        "Datei fehlt" if favicon is None else "weicht von icons/icon-klein.svg ab",
    )
    links = [tag for tag in re.findall(r"<link\b[^>]*>", html) if 'rel="icon"' in tag]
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


def run_tool(command, env=None):
    result = subprocess.run(command, capture_output=True, check=False, env=env)
    if result.returncode != 0:
        output = (result.stderr or result.stdout).decode("utf-8", "replace").strip()
        name = Path(command[0]).name
        raise OSError(f"{name} endet mit {result.returncode}: {output}")
    return result.stdout.decode("utf-8-sig", "replace")


def powershell(script, path):
    """Führt eines der Leseskripte für eine Datei aus und liefert dessen JSON."""
    env = {**os.environ, "BANDCAL_CHECK_FILE": str(Path(path).resolve())}
    command = ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command"]
    return json.loads(run_tool([*command, POWERSHELL_HEAD + script], env))


def unpack_msi(msi, temp):
    """Zerlegt die MSI mit dark.exe.

    Liefert die Angaben aus dem WiX-Quelltext und die Dateien, die direkt im
    Installationsordner landen, als Name und Pfad.
    """
    dark = Path(os.environ.get("LOCALAPPDATA", "")) / "tauri/WixTools314/dark.exe"
    if not dark.is_file():
        raise FileNotFoundError(f"dark.exe fehlt: {dark}")
    source = temp / "x.wxs"
    files = str(temp / "x")
    run_tool([str(dark), "-nologo", "-x", files, str(msi), "-o", str(source)])
    tree = ET.parse(source).getroot()
    product = tree.find(f"{WIX}Product")
    icon = product.find(f"{WIX}Icon[@Id='ProductIcon']")
    arp = product.find(f"{WIX}Property[@Id='ARPPRODUCTICON']")
    installed = {}
    for tag in ("Directory", "DirectoryRef"):
        for folder in tree.iter(WIX + tag):
            if folder.get("Id") != "INSTALLDIR":
                continue
            for file in folder.findall(f"{WIX}Component/{WIX}File"):
                installed[file.get("Name")] = Path(file.get("Source"))
    facts = {
        "manufacturer": product.get("Manufacturer"),
        "version": product.get("Version"),
        "upgrade_code": product.get("UpgradeCode"),
        "product_icon": None
        if icon is None
        else Path(icon.get("SourceFile")).read_bytes(),
        "arp_icon": None if arp is None else arp.get("Value"),
    }
    return facts, installed


def collect(args, temp):
    """Liest alles, was bewertet wird, aus den Installern."""
    facts = {"nsi": None if args.nsi is None else read_text(args.nsi)}
    facts["setup"] = powershell(VERSION_INFO, args.setup)
    facts["setup"]["data"] = Path(args.setup).read_bytes()
    if args.only_setup:
        return facts

    msi, installed = unpack_msi(Path(args.msi).resolve(), temp)
    dialogs = powershell(MSI_DIALOGS, args.msi)
    msi["welcome_next"] = dialogs["next"]
    msi["license_text"] = "".join(row["text"] for row in dialogs["text"])
    notices = installed.get(NOTICES)
    msi["notices"] = None if notices is None else notices.read_bytes()
    facts["msi"] = msi

    exe = args.exe or installed.get(MAIN_BINARY)
    if exe is None:
        raise ValueError(f"{MAIN_BINARY} liegt nicht in der MSI")
    facts["exe"] = powershell(VERSION_INFO, exe)
    facts["exe"]["data"] = Path(exe).read_bytes()
    return facts


def dialog_after_welcome(rows):
    """Wohin "Weiter" im Welcome-Dialog bei einer Neuinstallation führt.

    Von mehreren NewDialog-Zeilen mit wahrer Bedingung gilt die mit der
    höchsten Ordering. Genau so überspringt die Tauri-Vorlage die Lizenzseite.
    """
    matching = []
    for row in rows:
        condition = (row["condition"] or "").strip()
        if condition in ("", "1", "NOT Installed"):
            matching.append((int(row["ordering"] or 0), row["argument"]))
        elif condition != "Installed" and not condition.startswith("Installed AND "):
            return f"unbekannte Bedingung {condition!r}"
    if not matching:
        return "kein Ziel"
    last = max(order for order, _ in matching)
    targets = sorted({target for order, target in matching if order == last})
    return " oder ".join(targets)


def has_all_frames(data, ico):
    return all(frame in data for _, frame in ico_images(ico))


def check_msi(report, msi, *, version, ico, repo):
    report.equal("Herausgeber MSI", msi["manufacturer"], PUBLISHER)
    report.equal("Version MSI", msi["version"], version)
    upgrade_code = msi["upgrade_code"] or ""
    report.check(
        "UpgradeCode",
        upgrade_code.strip("{}").lower() == UPGRADE_CODE,
        repr(upgrade_code),
    )
    icon = msi["product_icon"]
    report.check(
        "ProductIcon",
        icon == ico,
        "fehlt" if icon is None else "weicht von der ICO-Datei ab",
    )
    report.equal("ARPPRODUCTICON", msi["arp_icon"], "ProductIcon")

    target = dialog_after_welcome(msi["welcome_next"])
    report.check(
        "Lizenzseite erreichbar",
        target == "LicenseAgreementDlg",
        f"vom Welcome-Dialog geht es zu: {target}",
    )
    report.check(
        "Lizenzseite Text",
        COPYRIGHT in msi["license_text"],
        f"{COPYRIGHT!r} steht nicht im Lizenztext",
    )

    packaged = msi["notices"]
    if packaged is None:
        report.check("Notices MSI", False, f"{NOTICES} nicht im Installationsordner")
    else:
        # Erst jetzt: Ohne Datei im Paket braucht es die im Repo nicht.
        expected = (repo / NOTICES).read_bytes()
        report.check(
            "Notices MSI",
            packaged.replace(b"\r\n", b"\n") == expected.replace(b"\r\n", b"\n"),
            "weicht von der Datei im Repo ab",
        )


def check_exe(report, exe, *, version, ico):
    report.equal("Herausgeber exe", exe["company"], PUBLISHER)
    report.equal("Copyright exe", exe["copyright"], COPYRIGHT)
    report.equal("Version exe", exe["version"], version)
    report.check(
        "Icon exe", has_all_frames(exe["data"], ico), "Bilder der ICO-Datei fehlen"
    )


def check_setup(report, setup, *, version, ico):
    report.equal("Copyright setup.exe", setup["copyright"], COPYRIGHT)
    report.equal("Version setup.exe", setup["version"], version)
    report.check(
        "Icon setup.exe",
        has_all_frames(setup["data"], ico),
        "Bilder der ICO-Datei fehlen",
    )


def check_nsi(report, text, *, version, expect_hook):
    defines = dict(re.findall(r'^!define\s+(\w+)\s+"(.*)"\s*$', text, re.MULTILINE))
    report.equal("Herausgeber nsi", defines.get("MANUFACTURER"), PUBLISHER)
    report.equal("Copyright nsi", defines.get("COPYRIGHT"), COPYRIGHT)
    report.equal("Version nsi", defines.get("VERSION"), version)
    for name, key in (("Lizenzseite nsi", "LICENSE"), ("Icon nsi", "INSTALLERICON")):
        report.check(name, bool(defines.get(key)), f"{key} ist leer")
    install = re.search(
        r"^Section Install[ \t]*$(.*?)^SectionEnd", text, re.MULTILINE | re.DOTALL
    )
    copy_line = rf'^[ \t]*File\b.*"/oname={re.escape(NOTICES)}"'
    report.check(
        "Notices nsi",
        install is not None
        and re.search(copy_line, install.group(1), re.MULTILINE) is not None,
        f"Abschnitt Install kopiert {NOTICES} nicht",
    )
    hook = re.search(r'^[ \t]*!include\s+".*hooks\.nsh"', text, re.MULTILINE)
    report.check(
        "Hook nsi",
        (hook is not None) == expect_hook,
        "hooks.nsh nicht eingebunden" if expect_hook else "hooks.nsh eingebunden",
    )


def evaluate_bundle(report, facts, *, version, ico, repo, expect_hook):
    """Bewertet die eingesammelten Werte, ohne selbst Installer zu lesen."""
    if "msi" in facts:
        check_msi(report, facts["msi"], version=version, ico=ico, repo=repo)
    if "exe" in facts:
        check_exe(report, facts["exe"], version=version, ico=ico)
    check_setup(report, facts["setup"], version=version, ico=ico)
    if facts["nsi"] is not None:
        check_nsi(report, facts["nsi"], version=version, expect_hook=expect_hook)


def run_source(args):
    root = Path(args.root).resolve() if args.root else REPO
    report = Report()
    if args.only != "icon":
        check_metadata(report, root)
    if args.only != "metadata":
        check_icon(report, root)
    return report.finish()


def run_bundle(args):
    if args.only_setup:
        if args.msi is not None or args.exe is not None:
            raise ValueError("--only-setup verträgt weder --msi noch --exe")
        if args.nsi is None:
            raise ValueError("--only-setup braucht --nsi")
    elif args.msi is None:
        raise ValueError("--msi fehlt")
    if args.expect_hook is not None and args.nsi is None:
        raise ValueError("--expect-hook braucht --nsi")

    ico_path = REPO / "bandcal/src-tauri" / ICON_PATH
    if args.ico is not None:
        ico_path = Path(args.ico)
    for path in (args.msi, args.setup, args.nsi, args.exe, ico_path):
        if path is not None and not Path(path).is_file():
            raise FileNotFoundError(f"Datei fehlt: {path}")
    ico = ico_path.read_bytes()
    ico_images(ico)  # eine unbrauchbare ICO-Datei bricht ab, bevor etwas läuft

    report = Report()
    with tempfile.TemporaryDirectory(prefix="bandcal-check-") as temp:
        evaluate_bundle(
            report,
            collect(args, Path(temp)),
            version=args.version,
            ico=ico,
            repo=REPO,
            expect_hook=args.expect_hook != "no",
        )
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
    bundle.add_argument("--setup", required=True)
    bundle.add_argument("--version", required=True)
    for option in ("--msi", "--nsi", "--ico", "--exe"):
        bundle.add_argument(option)
    bundle.add_argument("--expect-hook", choices=("yes", "no"))
    bundle.add_argument("--only-setup", action="store_true")
    bundle.set_defaults(run=run_bundle)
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
