#!/usr/bin/env python3
"""Vergleicht ein Lockfile mit einem früheren Stand gegen eine Erlaubnisliste.

Aufruf:
    lockdiff.py npm|cargo --base <Revision|Datei> [--new <Datei>]
                [--allow a,b!] [--removed c] [--require name@version,...]

    --base     Git-Revision oder vorhandener Dateipfad (alter Stand)
    --new      Dateipfad (neuer Stand), sonst das Lockfile im Arbeitsbaum
    --allow    Namen, die sich ändern dürfen; "name!" erlaubt auch eine neue
               Major-Linie (bei 0.x: Minor-Linie)
    --removed  Namen, die ersatzlos verschwinden dürfen
    --require  Mindestversionen; gilt für alle Einträge derselben Linie

Verstöße:
    [a] geänderter Name steht nicht in --allow
    [b] Paket verschwindet ersatzlos und steht nicht in --removed
    [c] neue Major-Linie ohne "!"
    [d] neuer oder geänderter Eintrag nicht aus der offiziellen Registry
    [e] --require nicht erfüllt
    [f] gleiche Version, aber andere Herkunftsdaten
    [g] nur cargo: unverändertes Paket hängt ohne Not an einer anderen Version,
        obwohl die bisherige weiter im Lockfile steht

Exit 0: in Ordnung, 1: Verstöße, 2: falscher Aufruf oder unlesbare Eingabe.
"""

import argparse
import json
import os
import re
import subprocess
import sys
import tomllib

LOCKFILES = {
    "npm": "bandcal/package-lock.json",
    "cargo": "bandcal/src-tauri/Cargo.lock",
}
NPM_REGISTRY = "https://registry.npmjs.org/"
CRATES_IO = (
    "registry+https://github.com/rust-lang/crates.io-index",
    "sparse+https://index.crates.io/",
)
SEMVER = re.compile(r"(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?")


def version_key(version):
    """Sortierschlüssel nach SemVer; ein Vorabstand liegt unter dem Release."""
    match = SEMVER.fullmatch(version)
    if not match:
        raise ValueError(f"Version nicht lesbar: {version!r}")
    major, minor, patch, pre = match.groups()
    release = (int(major), int(minor), int(patch))
    if pre is None:
        return release + (1, ())
    parts = tuple(
        (0, int(p), "") if p.isdigit() else (1, 0, p) for p in pre.split(".")
    )
    return release + (0, parts)


def line_of(version):
    major, minor = version_key(version)[:2]
    return (major,) if major else (0, minor)


def git(*args):
    result = subprocess.run(["git", *args], capture_output=True, check=False)
    if result.returncode != 0:
        message = result.stderr.decode("utf-8", "replace").strip()
        raise OSError(f"git {' '.join(args)}: {message}")
    return result.stdout.decode("utf-8")


def read_file(path):
    with open(path, encoding="utf-8") as handle:
        return handle.read()


def parse(kind, text):
    """Liefert {name: {version: {Herkunfts-Tupel, ...}}}."""
    entries = []
    if kind == "npm":
        for path, data in json.loads(text)["packages"].items():
            if not path:
                continue
            name = path.rsplit("node_modules/", 1)[-1]
            origin = (
                data.get("resolved"),
                data.get("integrity"),
                # Gebündelt nur am bekannten Pfad, sonst ließe sich die Herkunft tarnen
                path if data.get("inBundle") else "",
            )
            entries.append((name, data["version"], origin))
    else:
        for data in tomllib.loads(text)["package"]:
            origin = (data.get("source"), data.get("checksum"))
            entries.append((data["name"], data["version"], origin))
    if not entries:
        raise ValueError("Lockfile enthält keine Pakete")

    packages = {}
    for name, version, origin in entries:
        version_key(version)
        packages.setdefault(name, {}).setdefault(version, set()).add(origin)
    return packages


def is_own_crate(kind, name, origin):
    """Die App selbst steht ohne Quelle im Cargo.lock, jede andere Crate nicht."""
    return kind == "cargo" and name == "bandcal" and origin == (None, None)


def from_registry(kind, origin):
    if kind == "npm":
        resolved, integrity = origin[0], origin[1]
        return bool(resolved and resolved.startswith(NPM_REGISTRY) and integrity)
    source, checksum = origin
    return bool(source in CRATES_IO and checksum)


def cargo_edges(text):
    """Liefert {(name, version): {(name, version) der Abhängigkeit, ...}}."""
    packages = tomllib.loads(text)["package"]
    versions = {}
    for data in packages:
        versions.setdefault(data["name"], []).append(data["version"])
    edges = {}
    for data in packages:
        targets = set()
        for spec in data.get("dependencies", []):
            # Ohne Version im Eintrag gibt es das Paket nur einmal
            name, version = (spec.split() + [None])[:2]
            targets.add((name, version or versions[name][0]))
        edges[(data["name"], data["version"])] = targets
    return edges


def moved_edges(old, new):
    violations = []
    for package in sorted(set(old) & set(new)):
        for name, version in sorted(old[package] - new[package]):
            replaced = any(n == name for n, _ in new[package] - old[package])
            if replaced and (name, version) in new:
                violations.append(
                    f"[g] {'@'.join(package)}: hängt nicht mehr an {name}@{version}"
                )
    return violations


def split_list(value):
    return [item.strip() for item in value.split(",") if item.strip()]


def compare(kind, old, new, allow, removed, require):
    allowed = {item.removesuffix("!") for item in allow}
    major_ok = {item.removesuffix("!") for item in allow if item.endswith("!")}
    changes, violations = [], []

    def ordered(versions):
        return sorted(versions, key=version_key)

    for name in sorted(set(old) | set(new)):
        before = old.get(name, {})
        after = new.get(name, {})

        if set(before) != set(after):
            left = ", ".join(ordered(before)) or "-"
            right = ", ".join(ordered(after)) or "-"
            changes.append(f"{name} {left} -> {right}")
            if not after:
                if name not in removed:
                    violations.append(f"[b] {name}: ersatzlos entfernt")
                continue
            if name not in allowed:
                violations.append(f"[a] {name}: nicht in --allow")

        old_lines = {line_of(v) for v in before}
        for version in ordered(after):
            is_new = version not in before
            if is_new and line_of(version) not in old_lines and name not in major_ok:
                violations.append(f"[c] {name}@{version}: neue Major-Linie ohne '!'")

            known = before.get(version, set())
            added = after[version] - known
            if any(
                not from_registry(kind, origin) and not is_own_crate(kind, name, origin)
                for origin in added
            ):
                violations.append(f"[d] {name}@{version}: nicht aus der Registry")
            if not is_new and added:
                violations.append(f"[f] {name}@{version}: Herkunftsdaten geändert")

    for spec in require:
        name, separator, minimum = spec.rpartition("@")
        if not separator or not name:
            raise ValueError(f"--require erwartet name@version: {spec!r}")
        line = line_of(minimum)
        found = [v for v in new.get(name, {}) if line_of(v) == line]
        if not found:
            violations.append(f"[e] {spec}: kein Eintrag in dieser Major-Linie")
        for version in ordered(found):
            if version_key(version) < version_key(minimum):
                violations.append(f"[e] {spec}: {version} liegt darunter")

    return changes, violations


def main():
    parser = argparse.ArgumentParser(
        description="Lockfile-Vergleich gegen eine Erlaubnisliste",
        allow_abbrev=False,
    )
    parser.add_argument("kind", choices=sorted(LOCKFILES))
    parser.add_argument("--base", required=True)
    parser.add_argument("--new")
    for option in ("--allow", "--removed", "--require"):
        parser.add_argument(option, type=split_list, action="extend", default=[])
    args = parser.parse_args()

    if args.base == "" or args.new == "":
        raise ValueError("--base und --new dürfen nicht leer sein")

    lockfile = LOCKFILES[args.kind]
    root = git("rev-parse", "--show-toplevel").strip()
    if os.path.isfile(args.base):
        base_text = read_file(args.base)
    elif args.base.startswith("-"):
        raise ValueError(f"--base ist keine Revision: {args.base!r}")
    else:
        base_text = git("show", f"{args.base}:{lockfile}")
    new_text = read_file(args.new or os.path.join(root, lockfile))

    changes, violations = compare(
        args.kind,
        parse(args.kind, base_text),
        parse(args.kind, new_text),
        args.allow,
        set(args.removed),
        args.require,
    )
    if args.kind == "cargo":
        violations += moved_edges(cargo_edges(base_text), cargo_edges(new_text))
    for line in changes + violations:
        print(line)
    if violations:
        print(f"FEHLER: {len(violations)} Verstöße")
        return 1
    print(f"OK: {len(changes)} Pakete geändert")
    return 0


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    sys.stderr.reconfigure(encoding="utf-8")
    try:
        sys.exit(main())
    except Exception as error:  # sonst Exit 1, nicht von einem Verstoß zu trennen
        print(f"Abbruch: {type(error).__name__}: {error}", file=sys.stderr)
        sys.exit(2)
