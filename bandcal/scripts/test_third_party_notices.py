#!/usr/bin/env python3
"""Negativtests zu third_party_notices.py.

Aufruf: python bandcal/scripts/test_third_party_notices.py
"""

import contextlib
import io
import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True  # kein __pycache__ im Repo

import third_party_notices as notices  # noqa: E402

SKRIPT = Path(__file__).with_name("third_party_notices.py")


def lauf(*argumente):
    return subprocess.run(
        [sys.executable, str(SKRIPT), *argumente],
        capture_output=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )


class Sammeln(unittest.TestCase):
    def test_unbekannte_lizenz_bricht_ab(self):
        with tempfile.TemporaryDirectory() as ordner:
            liste = Path(ordner, "crates.txt")
            liste.write_text("beispiel v1.0.0|GPL-3.0-only\n", encoding="utf-8")
            ziel = Path(ordner, "notices.txt")
            ergebnis = lauf("--crate-list", str(liste), "--output", str(ziel))
            self.assertEqual(ergebnis.returncode, 1, ergebnis.stderr)
            self.assertIn("beispiel", ergebnis.stderr)
            self.assertIn("GPL-3.0-only", ergebnis.stderr)
            self.assertFalse(ziel.exists())

    def test_eigene_crate_faellt_vor_der_lizenzpruefung_weg(self):
        for lizenz in ("", "MIT"):
            with self.subTest(lizenz=lizenz):
                zeilen = (
                    f"bandcal v0.4.0 (C:\\repo\\src-tauri)|{lizenz}\n"
                    "ring v0.17.14|Apache-2.0 AND ISC\n"
                    "ring v0.17.14|Apache-2.0 AND ISC (*)\n"
                )
                self.assertEqual(
                    notices.crate_zeilen(zeilen),
                    [("ring", "0.17.14", "Apache-2.0 AND ISC")],
                )

    def test_npm_ohne_dev_und_devoptional(self):
        lock = {
            "packages": {
                "": {"name": "app", "version": "1.0.0"},
                "node_modules/laufzeit": {"version": "1.0.0", "license": "MIT"},
                "node_modules/a/node_modules/@b/tief": {
                    "version": "2.0.0",
                    "license": "ISC",
                },
                "node_modules/werkzeug": {
                    "version": "1.0.0",
                    "license": "MIT",
                    "dev": True,
                },
                "node_modules/beides": {
                    "version": "1.0.0",
                    "license": "MIT",
                    "devOptional": True,
                },
            }
        }
        self.assertEqual(
            [eintrag[:3] for eintrag in notices.npm_pakete(lock)],
            [("@b/tief", "2.0.0", "ISC"), ("laufzeit", "1.0.0", "MIT")],
        )


def probe_wurzel(ordner, pakete, tailwind=None, vite=None, rollup=None):
    """Kleines Repo mit npm-Paketen {name: (lizenz, {datei: inhalt})} ohne Crates."""
    echt = notices.gesperrte_versionen(notices.WURZEL / "bandcal")
    version = {name: min(menge) for name, menge in echt.items()}
    app = Path(ordner, "bandcal")
    shutil.copytree(SKRIPT.with_name("notices"), app / "scripts" / "notices")

    eintraege = {
        "": {},
        "node_modules/tailwindcss": {
            "version": tailwind or version["tailwindcss"],
            "license": "MIT",
            "dev": True,
        },
    }
    for name, anders in (("vite", vite), ("rollup", rollup)):
        eintraege[f"node_modules/{name}"] = {
            "version": anders or version.get(name, "0.0.0"),
            "license": "MIT",
            "dev": True,
        }
    for name, (lizenz, dateien) in pakete.items():
        eintraege[f"node_modules/{name}"] = {"version": "1.0.0", "license": lizenz}
        paket = app / "node_modules" / name
        paket.mkdir(parents=True)
        (paket / "package.json").write_text('{"version": "1.0.0"}', encoding="utf-8")
        for datei, inhalt in dateien.items():
            (paket / datei).parent.mkdir(parents=True, exist_ok=True)
            (paket / datei).write_text(inhalt, encoding="utf-8")
    (app / "package-lock.json").write_text(
        json.dumps({"packages": eintraege}), encoding="utf-8"
    )

    (app / "src-tauri").mkdir()
    (app / "src-tauri" / "Cargo.lock").write_text(
        "".join(
            f'[[package]]\nname = "{name}"\nversion = "{version[name]}"\n'
            for name in ("libsqlite3-sys", "webview2-com-sys")
        ),
        encoding="utf-8",
    )
    Path(ordner, "crates.txt").write_text("", encoding="utf-8")
    return Path(ordner)


def lauf_mit_ausgabe(wurzel, *argumente):
    """main() gegen eine Probe-Wurzel; liefert (Exit-Code, Ausgabe, Fehlerausgabe)."""
    ausgabe, fehler = io.StringIO(), io.StringIO()
    with contextlib.redirect_stderr(fehler), contextlib.redirect_stdout(ausgabe):
        code = notices.main(
            ["--crate-list", str(wurzel / "crates.txt"), *argumente], wurzel=wurzel
        )
    return code, ausgabe.getvalue(), fehler.getvalue()


def lauf_in(wurzel, *argumente):
    """Wie lauf_mit_ausgabe, aber nur (Exit-Code, Fehlerausgabe)."""
    code, _, fehler = lauf_mit_ausgabe(wurzel, *argumente)
    return code, fehler


MIT_TEXT = SKRIPT.with_name("notices").joinpath("MIT.txt").read_text(encoding="utf-8")


class Pruefen(unittest.TestCase):
    """--check gegen Kopien der committeten Datei."""

    def pruefe(self, inhalt):
        with tempfile.TemporaryDirectory() as ordner:
            kopie = Path(ordner, "notices.txt")
            if inhalt is not None:
                kopie.write_bytes(inhalt)
            return lauf("--check", "--output", str(kopie))

    def original(self):
        daten = (notices.WURZEL / notices.ZIELDATEI).read_bytes()
        return daten.replace(b"\r\n", b"\n")

    def test_entfernte_komponente_faellt_auf(self):
        zeilen = self.original().split(b"\n")
        ohne = [z for z in zeilen if not z.startswith(b"ring 0.17.14 (crate) - ")]
        self.assertEqual(len(ohne), len(zeilen) - 1)
        ergebnis = self.pruefe(b"\n".join(ohne))
        self.assertEqual(ergebnis.returncode, 1, ergebnis.stderr)
        self.assertIn("veraltet", ergebnis.stderr)

    def test_crlf_ist_kein_unterschied(self):
        ergebnis = self.pruefe(self.original().replace(b"\n", b"\r\n"))
        self.assertEqual(ergebnis.returncode, 0, ergebnis.stderr)

    def test_fehlende_datei_nennt_den_erzeugungsbefehl(self):
        ergebnis = self.pruefe(None)
        self.assertEqual(ergebnis.returncode, 1, ergebnis.stderr)
        self.assertIn("python bandcal/scripts/third_party_notices.py", ergebnis.stderr)


class Rueckfaelle(unittest.TestCase):
    def test_vollstaendiges_repo_laeuft_zweimal_bytegleich(self):
        """Gegenprobe: ohne eingebauten Fehler endet die Probe-Wurzel mit 0."""
        with tempfile.TemporaryDirectory() as ordner:
            wurzel = probe_wurzel(ordner, {"gut": ("MIT", {"LICENSE": MIT_TEXT})})
            self.assertEqual(lauf_in(wurzel), (0, ""))
            erster = (wurzel / notices.ZIELDATEI).read_bytes()
            self.assertEqual(lauf_in(wurzel), (0, ""))
            self.assertEqual((wurzel / notices.ZIELDATEI).read_bytes(), erster)
            self.assertEqual(lauf_in(wurzel, "--check"), (0, ""))

    def test_paket_ohne_lizenzdatei_und_ohne_urheber_bricht_ab(self):
        with tempfile.TemporaryDirectory() as ordner:
            wurzel = probe_wurzel(ordner, {"namenlos": ("MIT", {})})
            code, fehler = lauf_in(wurzel)
            self.assertEqual(code, 1, fehler)
            self.assertIn("namenlos 1.0.0: keine Lizenzdatei, kein Urheber", fehler)
            self.assertFalse((wurzel / notices.ZIELDATEI).exists())

    def test_datei_ohne_passenden_lizenztext_bricht_ab(self):
        pakete = {
            "nur-spdx": ("MIT", {"LICENSE.spdx": "PackageLicenseDeclared: MIT\n"}),
            "halb": ("BSD-3-Clause AND MIT", {"LICENSE": MIT_TEXT}),
        }
        with tempfile.TemporaryDirectory() as ordner:
            code, fehler = lauf_in(probe_wurzel(ordner, pakete))
            self.assertEqual(code, 1, fehler)
            self.assertIn("nur-spdx 1.0.0: Dateien ohne Lizenztext zu MIT", fehler)
            self.assertIn("halb 1.0.0: Dateien ohne Lizenztext zu BSD-3-Clause", fehler)

    def test_anhang_mit_anderer_tailwind_version_bricht_ab(self):
        with tempfile.TemporaryDirectory() as ordner:
            code, fehler = lauf_in(probe_wurzel(ordner, {}, tailwind="9.9.9"))
            self.assertEqual(code, 1, fehler)
            self.assertIn("Anhang: tailwindcss", fehler)
            self.assertIn("9.9.9", fehler)


    def test_anhang_mit_anderer_vite_oder_rollup_version_bricht_ab(self):
        for name, anzeige in (("vite", "Vite"), ("rollup", "Rollup")):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as ordner:
                wurzel = probe_wurzel(ordner, {}, **{name: "9.9.9"})
                code, fehler = lauf_in(wurzel)
                self.assertEqual(code, 1, fehler)
                self.assertIn(f"Anhang: {name}", fehler)
                self.assertIn("9.9.9", fehler)
                self.assertFalse((wurzel / notices.ZIELDATEI).exists(), anzeige)


class Verschachtelt(unittest.TestCase):
    """Lizenzdateien unterhalb der obersten Ebene eines Pakets."""

    def erzeugen(self, name, dateien):
        with tempfile.TemporaryDirectory() as ordner:
            alle = {"LICENSE": MIT_TEXT, **dateien}
            wurzel = probe_wurzel(ordner, {name: ("MIT", alle)})
            code, ausgabe, fehler = lauf_mit_ausgabe(wurzel)
            self.assertEqual(code, 0, fehler)
            return (wurzel / notices.ZIELDATEI).read_text(encoding="utf-8"), ausgabe

    def test_verschachtelte_lizenzdateien_stehen_in_der_datei(self):
        inhalt, _ = self.erzeugen(
            "tief",
            {
                "third_party/x/LICENSE": "Copyright 2001 Urheber-Fremdcode\n",
                "src/tabellen/LICENSE-UNICODE": "Copyright 2002 Urheber-Tabellen\n",
                "vendor/THIRD_PARTY_NOTICES": "Copyright 2003 Urheber-Sammlung\n",
                "vendor/LICENSES/foo.txt": "Copyright 2004 Urheber-Ordner\n",
                "src/tests/LICENSE": "Copyright 2005 Urheber-Zweifel\n",
            },
        )
        for name in ("Fremdcode", "Tabellen", "Sammlung", "Ordner", "Zweifel"):
            self.assertIn(f"Urheber-{name}", inhalt)

    def test_ordner_faellt_nur_per_regel_weg_und_wird_gemeldet(self):
        dateien = {
            f"{ordner}/LICENSE": f"Copyright 2001 Urheber-{ordner}\n"
            for ordner in ("tests", "benches", "examples", "vendor")
        }
        dateien["dist/node_modules/y/LICENSE"] = "Copyright 2001 Urheber-eingebettet\n"
        inhalt, ausgabe = self.erzeugen("regeln", dateien)
        self.assertIn("Urheber-vendor", inhalt)
        for name in ("tests", "benches", "examples", "eingebettet"):
            self.assertNotIn(f"Urheber-{name}", inhalt)
        for datei in dateien:
            if datei != "vendor/LICENSE":
                self.assertIn(f"Ausgelassen: npm regeln 1.0.0: {datei} (", ausgabe)
        self.assertNotIn("vendor/LICENSE", ausgabe)

    def test_einzelausschluss_gilt_nur_fuer_sein_paket(self):
        datei = "dist/esm/icons/copyright.js"
        code = {datei: "const Copyright = 'Urheber-Icon';\n"}
        inhalt, ausgabe = self.erzeugen("lucide-react", code)
        self.assertNotIn("Urheber-Icon", inhalt)
        self.assertIn(f"Ausgelassen: npm lucide-react 1.0.0: {datei} (", ausgabe)
        inhalt, _ = self.erzeugen("anderes", code)
        self.assertIn("Urheber-Icon", inhalt)

    def test_fremde_lizenz_ersetzt_nicht_die_des_pakets(self):
        pakete = {"huelle": ("MIT", {"vendor/x/LICENSE": MIT_TEXT})}
        with tempfile.TemporaryDirectory() as ordner:
            code, fehler = lauf_in(probe_wurzel(ordner, pakete))
            self.assertEqual(code, 1, fehler)
            self.assertIn("huelle 1.0.0: keine Lizenzdatei, kein Urheber", fehler)


class Anhang(unittest.TestCase):
    def test_hilfscode_des_bauwerkzeugs_steht_mit_urheber_darin(self):
        text = notices.lesen(SKRIPT.with_name("notices") / "annex.txt")
        for zeile in (
            "Copyright (c) 2019-present, VoidZero Inc. and Vite contributors",
            "Copyright (C) 2018-2021 Guy Bedford",
            "Copyright (c) 2019 RollupJS Plugin Contributors "
            "(https://github.com/rollup/plugins/graphs/contributors)",
            "Copyright (c) 2017 [these people]"
            "(https://github.com/rollup/rollup/graphs/contributors)",
        ):
            self.assertIn(zeile, text)


class Ausgabe(unittest.TestCase):
    def test_gleiche_bytes_unabhaengig_von_der_eingabereihenfolge(self):
        komponenten = [
            notices.Komponente("crate", "zeta", "1.0.0", "MIT", ("Text A\n",)),
            notices.Komponente("npm", "alpha", "2.0.0", "MIT", ("Text B\n",)),
            notices.Komponente("crate", "Mitte", "0.1.0", "MIT", ("Text A\n",)),
        ]
        vorwaerts = notices.render(komponenten)
        self.assertEqual(vorwaerts, notices.render(komponenten[::-1]))
        self.assertEqual(vorwaerts.count("Text A\n"), 1)
        self.assertLess(vorwaerts.index("alpha 2.0.0"), vorwaerts.index("Mitte 0.1.0"))
        self.assertLess(vorwaerts.index("Mitte 0.1.0"), vorwaerts.index("zeta 1.0.0"))


if __name__ == "__main__":
    unittest.main()
