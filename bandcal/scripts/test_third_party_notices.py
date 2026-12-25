#!/usr/bin/env python3
"""Negativtests zu third_party_notices.py.

Aufruf: python bandcal/scripts/test_third_party_notices.py
"""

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
