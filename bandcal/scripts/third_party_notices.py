#!/usr/bin/env python3
"""Erzeugt und prüft THIRD-PARTY-NOTICES.txt in der Repo-Wurzel.

Aufruf:
    third_party_notices.py [--check] [--output <Datei>] [--crate-list <Datei>]

    (ohne)       Datei schreiben
    --check      vorhandene Datei mit dem aktuellen Stand vergleichen
    --output     andere Zieldatei als THIRD-PARTY-NOTICES.txt
    --crate-list Ersatz für die Ausgabe von cargo tree (Zeilen "name vX.Y.Z|Lizenz")

Quellen: bandcal/package-lock.json samt node_modules und cargo tree für
x86_64-pc-windows-msvc samt cargo-Registry. Kein Netzzugriff.

Exit 0: in Ordnung, 1: Verstoß (unbekannte Lizenz, fehlender Urheber oder
Lizenztext, veraltete Datei), 2: falscher Aufruf oder unlesbare Eingabe.
"""

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path
from typing import NamedTuple

WURZEL = Path(__file__).resolve().parents[2]
ZIELDATEI = "THIRD-PARTY-NOTICES.txt"
ERZEUGEN = "python bandcal/scripts/third_party_notices.py"
ZIEL_TRIPLE = "x86_64-pc-windows-msvc"

ERLAUBT = frozenset(
    (
        "0BSD",
        "Apache-2.0",
        "Apache-2.0 / MIT",
        "Apache-2.0 AND ISC",
        "Apache-2.0 AND MIT",
        "Apache-2.0 OR BSL-1.0",
        "Apache-2.0 OR ISC OR MIT",
        "Apache-2.0 OR MIT",
        "Apache-2.0/MIT",
        "BSD-3-Clause",
        "BSD-3-Clause AND MIT",
        "BSD-3-Clause/MIT",
        "CC0-1.0 OR MIT-0 OR Apache-2.0",
        "CDLA-Permissive-2.0",
        "ISC",
        "MIT",
        "MIT OR Apache-2.0",
        "MIT OR Apache-2.0 OR Zlib",
        "MIT/Apache-2.0",
        "MPL-2.0",
        "Unicode-3.0",
        "Unlicense OR MIT",
        "Unlicense/MIT",
        "Zlib",
    )
)
ERLAUBT_NPM = ERLAUBT | {"OFL-1.1"}

# Wortlaut, an dem ein Lizenztext erkannt wird (klein, Leerraum zusammengezogen).
# Eine vorhandene Datei allein genügt nicht: manche Pakete legen nur SPDX-Angaben
# oder einen Verweis bei.
KENNZEICHEN = {
    "0BSD": ("permission to use, copy, modify",),
    "Apache-2.0": ("terms and conditions for use, reproduction",),
    "BSD-3-Clause": ("neither the name",),
    "BSL-1.0": ("boost software license - version 1.0",),
    "CC0-1.0": ("cc0 1.0 universal",),
    "CDLA-Permissive-2.0": ("community data license agreement",),
    "ISC": ("permission to use, copy, modify",),
    "MIT": (
        "permission is hereby granted, free of charge, to any person obtaining a "
        "copy of this software",
        "permission is hereby granted, free of charge, to any person obtaining a "
        "copy of the software",
    ),
    "MIT-0": ("mit no attribution",),
    "MPL-2.0": (
        "mozilla public license version 2.0",
        "mozilla public license, version 2.0",
    ),
    "OFL-1.1": ("sil open font license",),
    "Unicode-3.0": ("unicode license v3",),
    "Unlicense": ("free and unencumbered software",),
    "Zlib": (
        "provided 'as-is', without any express",
        "provided ‘as-is’, without any express",
    ),
}

LIZENZDATEI = re.compile(r"(licen[cs]e|copying|unlicense|notice|copyright)", re.I)

EINLEITUNG = (
    "BandCal includes third-party software; this file lists each component with "
    "its version, license and source, followed by the license texts.\n"
)
TRENNER = "-" * 78


class Verstoss(Exception):
    """Führt zu Exit 1; jede Zeile der Meldung ist ein Befund."""


class Komponente(NamedTuple):
    art: str  # "npm" oder "crate"
    name: str
    version: str
    lizenz: str
    texte: tuple


def normalisieren(text):
    """Einheitliche Zeilenenden, sonst hinge die Ausgabe vom Checkout ab."""
    text = text.removeprefix("\ufeff").replace("\r\n", "\n").replace("\r", "\n")
    return "\n".join(z.rstrip() for z in text.split("\n")).strip("\n") + "\n"


def lesen(pfad):
    daten = Path(pfad).read_bytes()
    try:
        text = daten.decode("utf-8")
    except UnicodeDecodeError:
        text = daten.decode("cp1252")
    return normalisieren(text)


def npm_pakete(lock):
    """Liefert die Produktivpakete als (name, version, lizenz, pfad)."""
    pakete = {}
    for pfad, daten in lock["packages"].items():
        if not pfad or daten.get("dev") or daten.get("devOptional"):
            continue
        name = daten.get("name") or pfad.rsplit("node_modules/", 1)[-1]
        eintrag = (name, daten["version"], str(daten.get("license") or ""), pfad)
        pakete.setdefault(eintrag[:2], eintrag)
    return sorted(pakete.values())


def crate_zeilen(text):
    """Liest "name vX.Y.Z|Lizenz" und lässt die eigene Crate weg."""
    crates = set()
    for zeile in text.splitlines():
        zeile = zeile.strip().removesuffix(" (*)")
        if not zeile:
            continue
        angabe, trenner, lizenz = zeile.rpartition("|")
        teile = angabe.split()
        if not trenner or len(teile) < 2 or not teile[1].startswith("v"):
            raise ValueError(f"Crate-Zeile nicht lesbar: {zeile!r}")
        if teile[0] != "bandcal":
            crates.add((teile[0], teile[1][1:], lizenz.strip()))
    return sorted(crates)


def lizenz_fehler(art, eintraege, erlaubt):
    return [
        f"{art} {name} {version}: unbekannte Lizenz {lizenz!r}"
        for name, version, lizenz, *_ in eintraege
        if lizenz not in erlaubt
    ]


def fehlende_lizenzen(ausdruck, texte):
    """Lizenzen aus dem Ausdruck, für die noch ein Text fehlt."""
    fliesstexte = [" ".join(t.lower().split()) for t in texte]

    def belegt(kennung):
        return any(k in t for t in fliesstexte for k in KENNZEICHEN[kennung])

    if " AND " in ausdruck:
        return [t for t in ausdruck.split(" AND ") if not belegt(t)]
    wahl = re.split(r" OR |\s*/\s*", ausdruck)
    return [] if any(map(belegt, wahl)) else wahl


def lizenzdateien(ordner):
    """Alle Lizenzdateien im Paketordner und im Unterordner LICENSES/."""
    treffer = []
    for pfad in Path(ordner).iterdir():
        if pfad.is_file() and LIZENZDATEI.match(pfad.name):
            treffer.append(pfad)
        elif pfad.is_dir() and pfad.name.upper() == "LICENSES":
            treffer.extend(p for p in pfad.rglob("*") if p.is_file())
    return sorted(treffer, key=lambda p: p.relative_to(ordner).as_posix())


def paket_texte(art, name, version, lizenz, ordner):
    """Liefert die Texte eines Pakets oder wirft Verstoss."""
    texte = tuple(lesen(p) for p in lizenzdateien(ordner))
    offen = fehlende_lizenzen(lizenz, texte)
    if offen:
        grund = (
            f"Dateien ohne Lizenztext zu {', '.join(offen)}"
            if texte
            else "keine Lizenzdatei"
        )
        raise Verstoss(f"{art} {name} {version}: {grund}")
    return texte


def npm_ordner(app, name, version, pfad):
    ordner = app / pfad
    installiert = json.loads(lesen(ordner / "package.json"))["version"]
    if installiert != version:
        raise ValueError(
            f"{pfad}: installiert ist {installiert}, im Lockfile {version} (npm ci)"
        )
    return ordner


def cargo(app, *argumente):
    ergebnis = subprocess.run(
        ["cargo", *argumente],
        cwd=app / "src-tauri",
        capture_output=True,
        check=False,
    )
    if ergebnis.returncode != 0:
        meldung = ergebnis.stderr.decode("utf-8", "replace").strip()
        raise OSError(f"cargo {argumente[0]}: {meldung}")
    return ergebnis.stdout.decode("utf-8")


def cargo_tree(app):
    return cargo(
        app,
        "tree",
        "--locked",
        "--target",
        ZIEL_TRIPLE,
        "-e",
        "normal,no-proc-macro",
        "--prefix",
        "none",
        "--format",
        "{p}|{l}",
    )


def crate_ordner(app):
    """{(name, version): Quellordner} aus cargo metadata."""
    daten = json.loads(
        cargo(
            app,
            "metadata",
            "--locked",
            "--format-version",
            "1",
            "--filter-platform",
            ZIEL_TRIPLE,
        )
    )
    return {
        (p["name"], p["version"]): Path(p["manifest_path"]).parent
        for p in daten["packages"]
    }


def sammeln(wurzel, crate_liste):
    app = wurzel / "bandcal"
    npm = npm_pakete(json.loads(lesen(app / "package-lock.json")))
    crates = crate_zeilen(lesen(crate_liste) if crate_liste else cargo_tree(app))

    # Zuerst die Lizenzen, erst danach Ordner und Dateien suchen
    fehler = lizenz_fehler("npm", npm, ERLAUBT_NPM)
    fehler += lizenz_fehler("crate", crates, ERLAUBT)
    if fehler:
        raise Verstoss("\n".join(fehler))

    ordner = crate_ordner(app) if crates else {}
    quellen = [
        ("npm", name, version, lizenz, npm_ordner(app, name, version, pfad))
        for name, version, lizenz, pfad in npm
    ]
    for name, version, lizenz in crates:
        if (name, version) not in ordner:
            raise Verstoss(f"crate {name} {version}: nicht in cargo metadata")
        quellen.append(("crate", name, version, lizenz, ordner[(name, version)]))

    komponenten = []
    for art, name, version, lizenz, pfad in quellen:
        try:
            texte = paket_texte(art, name, version, lizenz, pfad)
        except Verstoss as verstoss:
            fehler.append(str(verstoss))
        else:
            komponenten.append(Komponente(art, name, version, lizenz, texte))
    if fehler:
        raise Verstoss("\n".join(fehler))
    return komponenten


def quelle(komponente):
    if komponente.art == "npm":
        return (
            f"https://www.npmjs.com/package/{komponente.name}/v/{komponente.version}"
        )
    return f"https://crates.io/crates/{komponente.name}/{komponente.version}"


def render(komponenten):
    def schluessel(k):
        return (k.name.lower(), k.name, k.version, k.art)

    sortiert = sorted(komponenten, key=schluessel)
    teile = [EINLEITUNG, "\nCOMPONENTS\n\n"]
    for k in sortiert:
        teile.append(
            f"{k.name} {k.version} ({k.art}) - {k.lizenz} - {quelle(k)}\n"
        )
        if "MPL-2.0" in k.lizenz:
            teile.append(f"    Source code: {quelle(k)}\n")

    gruppen = {}
    for k in sortiert:
        for text in k.texte:
            pakete = gruppen.setdefault(text, [])
            if not pakete or pakete[-1] != k:
                pakete.append(k)

    teile.append("\nLICENSE TEXTS\n")
    for text, pakete in gruppen.items():
        kopf = "".join(f"{k.name} {k.version} ({k.art})\n" for k in pakete)
        teile.append(f"\n{TRENNER}\n{kopf}{TRENNER}\n\n{text}")
    return "".join(teile)


def pruefen(ziel, inhalt):
    hinweis = f"Erzeugen mit: {ERZEUGEN}"
    if not ziel.is_file():
        raise Verstoss(f"{ziel.name} fehlt. {hinweis}")
    vorhanden = ziel.read_bytes().decode("utf-8").replace("\r\n", "\n")
    if vorhanden != inhalt:
        raise Verstoss(f"{ziel.name} ist veraltet oder verändert. {hinweis}")


def main(argumente=None, wurzel=WURZEL):
    parser = argparse.ArgumentParser(
        description="Lizenzhinweise erzeugen oder prüfen", allow_abbrev=False
    )
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--output", type=Path)
    parser.add_argument("--crate-list", type=Path)
    args = parser.parse_args(argumente)
    ziel = args.output or wurzel / ZIELDATEI

    try:
        komponenten = sammeln(wurzel, args.crate_list)
        inhalt = render(komponenten)
        if args.check:
            pruefen(ziel, inhalt)
            print(f"OK: {ziel.name} ist aktuell")
        else:
            ziel.write_text(inhalt, encoding="utf-8", newline="\n")
            print(f"Geschrieben: {ziel.name}")
    except Verstoss as verstoss:
        for zeile in str(verstoss).split("\n"):
            print(f"FEHLER: {zeile}", file=sys.stderr)
        return 1

    crates = sum(k.art == "crate" for k in komponenten)
    print(f"{crates} Crates, {len(komponenten) - crates} npm-Pakete")
    return 0


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    sys.stderr.reconfigure(encoding="utf-8")
    try:
        sys.exit(main())
    except Exception as fehler:  # sonst Exit 1, nicht von einem Verstoß zu trennen
        print(f"Abbruch: {type(fehler).__name__}: {fehler}", file=sys.stderr)
        sys.exit(2)
