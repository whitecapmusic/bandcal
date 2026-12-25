#!/usr/bin/env python3
"""Erzeugt und prüft THIRD-PARTY-NOTICES.txt in der Repo-Wurzel.

Aufruf:
    third_party_notices.py [--check] [--output <Datei>] [--crate-list <Datei>]

    (ohne)       Datei schreiben
    --check      vorhandene Datei mit dem aktuellen Stand vergleichen
    --output     andere Zieldatei als THIRD-PARTY-NOTICES.txt
    --crate-list Ersatz für die Ausgabe von cargo tree (Zeilen "name vX.Y.Z|Lizenz")

Quellen: bandcal/package-lock.json samt node_modules, cargo tree für
x86_64-pc-windows-msvc samt cargo-Registry und die festen Texte unter
bandcal/scripts/notices/. Kein Netzzugriff.

Exit 0: in Ordnung, 1: Verstoß (unbekannte Lizenz, fehlender Urheber oder
Lizenztext, veraltete Datei), 2: falscher Aufruf oder unlesbare Eingabe.
"""

import argparse
import json
import re
import subprocess
import sys
import tomllib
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

# Urheberzeilen für Pakete, denen der Lizenztext fehlt. Kein Eintrag ohne Beleg,
# unbekannte Pakete brechen ab.
_RADIX = "Copyright (c) 2022 WorkOS"  # LICENSE der installierten @radix-ui-Pakete
_UNIC = "Copyright (c) The UNIC Project Developers"  # Cargo.toml authors
# LICENSE in github.com/wravery/webview2-rs
_WEBVIEW2 = "Copyright (c) 2021 Bill Avery"
URHEBER = {
    ("npm", "@radix-ui/number"): _RADIX,
    ("npm", "@radix-ui/react-compose-refs"): _RADIX,
    ("npm", "@radix-ui/react-context"): _RADIX,
    ("npm", "@radix-ui/react-direction"): _RADIX,
    ("npm", "@radix-ui/react-id"): _RADIX,
    ("npm", "@radix-ui/react-use-callback-ref"): _RADIX,
    ("npm", "@radix-ui/react-use-escape-keydown"): _RADIX,
    ("npm", "@radix-ui/react-use-layout-effect"): _RADIX,
    ("npm", "@radix-ui/react-use-previous"): _RADIX,
    ("npm", "@radix-ui/react-use-rect"): _RADIX,
    ("npm", "@radix-ui/react-use-size"): _RADIX,
    ("npm", "@radix-ui/rect"): _RADIX,
    # PackageCopyrightText in LICENSE.spdx des Pakets
    ("npm", "@tauri-apps/plugin-opener"): (
        "Copyright (c) 2019-2022, The Tauri Programme in the Commons Conservancy"
    ),
    # package.json author
    ("npm", "react-remove-scroll-bar"): "Copyright (c) Anton Korzunov",
    # LICENSE in github.com/dropbox/rust-alloc-no-stdlib, auch in alloc-no-stdlib
    ("crate", "alloc-stdlib"): "Copyright (c) 2016 Dropbox, Inc.\nAll rights reserved.",
    # LICENSE.BSD-3-Clause in github.com/dropbox/rust-brotli
    ("crate", "brotli"): "Copyright (c) 2016 Dropbox, Inc.\nAll rights reserved.",
    # LICENSE in github.com/rust-bakery/nom
    ("crate", "nom-language"): "Copyright (c) 2014-2019 Geoffroy Couprie",
    # LICENSE-MIT in github.com/fmeringdal/rust-rrule
    ("crate", "rrule"): (
        "Copyright (c) 2021 Fredrik Meringdal\nCopyright (c) 2021 Ralph Bisschops"
    ),
    # COPYING der Crate
    ("crate", "siphasher"): (
        "Copyright 2012-2016 The Rust Project Developers.\n"
        "Copyright 2016-2026 Frank Denis."
    ),
    ("crate", "unic-char-property"): _UNIC,
    ("crate", "unic-char-range"): _UNIC,
    ("crate", "unic-common"): _UNIC,
    ("crate", "unic-ucd-ident"): _UNIC,
    ("crate", "unic-ucd-version"): _UNIC,
    ("crate", "webview2-com"): _WEBVIEW2,
    ("crate", "webview2-com-sys"): _WEBVIEW2,
}
# Standardtexte für den Rückfall, in der Reihenfolge der Wahl bei "A OR B"
VORLAGEN = ("MIT", "BSD-3-Clause")

# Versionen, die der Anhang nennt und die zum Lockfile passen müssen
ANHANG_VERSIONEN = {
    "tailwindcss": r"^Tailwind CSS Preflight (\d+\.\d+\.\d+)",
    "vite": r"\bVite (\d+\.\d+\.\d+)",
    "rollup": r"\bRollup (\d+\.\d+\.\d+)",
    "libsqlite3-sys": r"libsqlite3-sys (\d+\.\d+\.\d+)",
    "webview2-com-sys": r"webview2-com-sys (\d+\.\d+\.\d+)",
}
WEBVIEW2_TEXTE = ("webview2-sdk-LICENSE.txt", "webview2-sdk-NOTICE.txt")

# Gesucht wird im ganzen Paketordner: Name enthält eines der Wörter, oder die Datei
# liegt in einem Ordner LICENSES/ (auch licence, ohne s).
LIZENZDATEI = re.compile(r"licen[cs]e|copying|unlicense|notice|copyright", re.I)
LIZENZORDNER = re.compile(r"licen[cs]es?", re.I)

# Was nicht ausgeliefert wird, fällt nur über diese Regeln und die Liste darunter
# weg, und jeder Treffer wird gemeldet. Erster Ordner im Paket:
NICHT_AUSGELIEFERT = {
    "tests": "Testcode",
    "benches": "Benchmarks",
    "examples": "Beispiele",
}
# In jeder Tiefe:
EINGEBETTET = "node_modules"
EINGEBETTET_GRUND = "ausgelieferte npm-Pakete stehen einzeln im Lockfile"
# (art, name, Pfad im Paket): Begründung
AUSSCHLUESSE = {
    ("npm", "lucide-react", "dist/esm/icons/copyright.js"): (
        "Programmcode des Icons namens copyright"
    ),
    ("npm", "lucide-react", "dist/esm/icons/copyright.js.map"): (
        "Source-Map dieses Icons"
    ),
    ("crate", "wry", ".license_template"): (
        "Vorlage für Dateiköpfe mit Platzhalter statt Jahr, kein Lizenztext"
    ),
}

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


def ausschlussgrund(art, name, pfad):
    """Begründung, warum der Pfad (relativ zum Paket) wegfällt, sonst None."""
    ordner = [teil.lower() for teil in pfad.split("/")[:-1]]
    if ordner and ordner[0] in NICHT_AUSGELIEFERT:
        return f"Regel {ordner[0]}/: {NICHT_AUSGELIEFERT[ordner[0]]}"
    if EINGEBETTET in ordner:
        return f"Regel {EINGEBETTET}/: {EINGEBETTET_GRUND}"
    return AUSSCHLUESSE.get((art, name, pfad))


def lizenzdateien(art, name, ordner):
    """Lizenzdateien eines Pakets als (eigene, weitere, ausgelassen).

    Eigene liegen oben oder unter LICENSES/ und gelten für das Paket. Weitere
    liegen tiefer und gehören meist zu eingebautem Fremdcode. ausgelassen sind
    (Pfad, Begründung).
    """
    eigene, weitere, ausgelassen = [], [], []
    alle = (p for p in Path(ordner).rglob("*") if p.is_file())
    for pfad in sorted(alle, key=lambda p: p.relative_to(ordner).as_posix()):
        relativ = pfad.relative_to(ordner).as_posix()
        eltern = relativ.split("/")[:-1]
        in_lizenzordner = any(map(LIZENZORDNER.fullmatch, eltern))
        if not (in_lizenzordner or LIZENZDATEI.search(pfad.name)):
            continue
        grund = ausschlussgrund(art, name, relativ)
        if grund:
            ausgelassen.append((relativ, grund))
        elif not eltern or LIZENZORDNER.fullmatch(eltern[0]):
            eigene.append(pfad)
        else:
            weitere.append(pfad)
    return eigene, weitere, ausgelassen


def paket_texte(art, name, version, lizenz, ordner, vorlagen, urheber=URHEBER):
    """Liefert die Texte eines Pakets, notfalls mit Standardtext, sonst Verstoss."""
    eigene, weitere, ausgelassen = lizenzdateien(art, name, ordner)
    for pfad, grund in ausgelassen:
        print(f"Ausgelassen: {art} {name} {version}: {pfad} ({grund})")
    # Nur eigene Texte belegen die Lizenz des Pakets, sonst ersetzte die Lizenz
    # von eingebautem Fremdcode den fehlenden Urheber.
    texte = tuple(lesen(p) for p in eigene)
    fremde = tuple(lesen(p) for p in weitere)
    offen = fehlende_lizenzen(lizenz, texte)
    if not offen:
        return texte + fremde

    grund = (
        f"Dateien ohne Lizenztext zu {', '.join(offen)}"
        if texte
        else "keine Lizenzdatei"
    )
    befund = f"{art} {name} {version}: {grund}"
    # "A AND B" braucht jeden offenen Text, "A OR B" genau einen
    if " AND " in lizenz:
        noetig = offen
    else:
        noetig = [k for k in VORLAGEN if k in offen][:1]
    if not noetig or any(k not in vorlagen for k in noetig):
        raise Verstoss(f"{befund}, kein Standardtext hinterlegt")
    if (art, name) not in urheber:
        raise Verstoss(f"{befund}, kein Urheber hinterlegt")
    zeilen = urheber[(art, name)]
    ersatz = tuple(vorlagen[k].replace("{urheber}", zeilen) for k in noetig)
    return texte + ersatz + fremde


def gesperrte_versionen(app):
    """{Name: {Versionen}} der im Anhang genannten Pakete aus beiden Lockfiles."""
    npm = json.loads(lesen(app / "package-lock.json"))["packages"]
    crates = tomllib.loads(lesen(app / "src-tauri" / "Cargo.lock"))["package"]
    versionen = {name: set() for name in ANHANG_VERSIONEN}
    for pfad, daten in npm.items():
        name = pfad.removeprefix("node_modules/")
        if name in versionen:
            versionen[name].add(daten["version"])
    for daten in crates:
        if daten["name"] in versionen:
            versionen[daten["name"]].add(daten["version"])
    return versionen


def anhang_fehler(text, versionen):
    fehler = []
    for name, muster in ANHANG_VERSIONEN.items():
        genannt = set(re.findall(muster, text, re.M))
        gesperrt = versionen.get(name, set())
        if not genannt or genannt != gesperrt:
            fehler.append(
                f"Anhang: {name} steht mit {', '.join(sorted(genannt)) or '-'}, "
                f"im Lockfile {', '.join(sorted(gesperrt)) or '-'}"
            )
    return fehler


def anhang_lesen(app):
    ordner = app / "scripts" / "notices"
    text = lesen(ordner / "annex.txt")
    fehler = anhang_fehler(text, gesperrte_versionen(app))
    if fehler:
        raise Verstoss("\n".join(fehler))
    for datei in WEBVIEW2_TEXTE:
        text += f"\n{TRENNER}\n{datei}\n{TRENNER}\n\n{lesen(ordner / datei)}"
    return text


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
    notices = app / "scripts" / "notices"
    vorlagen = {k: lesen(notices / f"{k}.txt") for k in VORLAGEN}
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
            texte = paket_texte(art, name, version, lizenz, pfad, vorlagen)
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


def render(komponenten, anhang=""):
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
    if anhang:
        teile.append(f"\n{anhang}")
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
        inhalt = render(komponenten, anhang_lesen(wurzel / "bandcal"))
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
