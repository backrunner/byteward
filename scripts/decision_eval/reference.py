"""Rebuild the optional public-package benchmark on macOS. No downloads.

Only explicitly listed, already installed packages are used. All build outputs,
mtime changes and package-manager writes are confined to temporary workspaces.
"""

import argparse
import compileall
import json
import math
import os
import shutil
import subprocess
import sys
import sysconfig
import tarfile
import tempfile
import time
from pathlib import Path

from regression import audit

# Fix projects and partitions before scoring. Repeated measures (e.g., changing
# a timestamp or removing a lock file) stay in their original project split.
SPLITS = ("train", "train", "calibration", "test")
CRATES = [
    "itoa-1.0.19",
    "memchr-2.8.4",
    "bitflags-2.13.2",
    "adler2-2.0.1",
    "cfg-if-1.0.5",
    "unicode-ident-1.0.27",
    "once_cell-1.21.4",
    "byteorder-1.5.1",
    "hex-0.4.3",
    "base64-0.23.1",
    "smallvec-1.16.7",
    "equivalent-1.0.3",
    "arrayvec-0.7.9",
    "fnv-1.0.7",
    "percent-encoding-2.3.2",
    "ryu-1.0.23",
]
NPM = [
    "abbrev",
    "archy",
    "balanced-match",
    "graceful-fs",
    "chalk",
    "chownr",
    "lru-cache",
    "minipass",
    "ini",
    "jsonparse",
    "ms",
    "semver",
    "diff",
    "p-map",
    "yallist",
    "tiny-relative-date",
]
PYTHON = [
    "email",
    "html",
    "json",
    "logging",
    "xml",
    "concurrent",
    "urllib",
    "xmlrpc",
    "importlib",
    "unittest",
    "http",
    "encodings",
    "wsgiref",
    "asyncio",
    "multiprocessing",
    "tomllib",
]

# Post-training, fixed by package identity. Never included in reference.jsonl,
# threshold selection or the synthetic dataset. Keep versions disjoint by name.
HOLDOUT = {
    "cargo": (
        "alloc-no-stdlib-3.0.0",
        "anstyle-1.0.15",
        "arraydeque-0.5.1",
        "arrayref-0.3.9",
        "autocfg-1.5.1",
        "bit_field-0.10.4",
        "byteorder-lite-0.1.0",
        "cast-0.3.0",
        "cesu8-1.1.0",
        "clap_lex-1.1.2",
        "color_quant-1.1.0",
        "colorchoice-1.0.6",
        "compression-core-0.4.34",
        "cooked-waker-5.0.0",
        "dasp_sample-0.11.0",
        "data-encoding-2.11.1",
    ),
    "npm": (
        "ci-info",
        "cmd-shim",
        "common-ancestor-path",
        "cssesc",
        "env-paths",
        "exponential-backoff",
        "fastest-levenshtein",
        "http-cache-semantics",
        "ip-address",
        "isexe",
        "json-parse-even-better-errors",
        "just-diff",
        "negotiator",
        "proc-log",
        "signal-exit",
        "text-table",
    ),
    "python": (
        "zoneinfo",
        "ctypes",
        "curses",
        "__phello__",
        "turtledemo",
        "zipfile",
        "tkinter",
        "sqlite3",
        "ensurepip",
        "venv",
        "dbm",
        "lib2to3",
        "idlelib",
        "pydoc_data",
        "collections",
        "re",
    ),
}


# Chosen after freezing the recovery and parent-directory rules. Single Python
# modules also exercise a different source layout from the first two panels.
CONFIRMATION = {
    "cargo": (
        "glob-0.3.4",
        "hound-3.5.1",
        "imagesize-0.15.0",
        "httpdate-1.0.4",
        "humantime-2.4.0",
        "daachorse-3.0.3",
        "data-url-0.3.2",
        "heck-0.5.0",
    ),
    "npm": (
        "aproba",
        "json-stringify-nice",
        "just-diff-apply",
        "promise-all-reject-late",
        "safer-buffer",
        "supports-color",
        "undici",
        "util-deprecate",
    ),
    "python": ("ast", "calendar", "statistics", "platform", "pprint", "traceback", "tokenize", "zipapp"),
}
# Chosen after the source-backed default was fixed. Exercise larger crates
# with no build scripts and standalone modules, without using these rows to
# fit a classifier or calibrate a threshold.
SOURCE_POLICY = {
    "cargo": (
        "regex-lite-0.1.9",
        "ttf-parser-0.21.1",
        "xml-1.4.0",
        "unicode-segmentation-1.14.0",
        "widestring-1.2.1",
        "roxmltree-0.20.0",
        "streaming-iterator-0.1.9",
        "fallible-iterator-0.3.0",
    ),
    "npm": (
        "agent-base",
        "mute-stream",
        "npm-user-validate",
        "promise-call-limit",
        "smart-buffer",
        "treeverse",
        "validate-npm-package-name",
        "walk-up-path",
    ),
    "python": ("configparser", "doctest", "locale", "mailbox", "optparse", "pydoc", "tarfile", "typing"),
}
PANELS = {
    "reference": {"cargo": CRATES, "npm": NPM, "python": PYTHON},
    "holdout": HOLDOUT,
    "confirmation": CONFIRMATION,
    "source_policy": SOURCE_POLICY,
}


def run(*args, cwd):
    subprocess.run(args, cwd=cwd, check=True, stdout=subprocess.DEVNULL)


def cargo_package(home, project, package):
    registry = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "registry"
    archive = next((registry / "cache").glob(f"index.crates.io-*/{package}.crate"))
    src = registry / "src" / archive.parent.name / package / "src"
    if src.is_dir():
        shutil.copytree(src, home / "source")
    else:
        (home / "source").mkdir()
        shutil.copyfile(src.parent / "lib.rs", home / "source/lib.rs")
    cache = home / ".cargo/registry/cache"
    cache.mkdir(parents=True)
    shutil.copyfile(archive, cache / archive.name)
    shutil.copyfile(archive, home / "Downloads/release" / archive.name)
    name, version = package.rsplit("-", 1)
    (project / "Cargo.toml").write_text(
        f'[package]\nname="fixture"\nversion="0.1.0"\nedition="2021"\n[dependencies]\n{name}="={version}"\n'
    )
    (project / "src").mkdir()
    (project / "src/lib.rs").write_text(f"pub use {name.replace('-', '_')}::*;\n")
    # Some Cargo wrappers move build intermediates into a shared directory.
    # The reference must include the actual compilation products.
    cargo = ["rustup", "run", "stable", "cargo"] if shutil.which("rustup") else ["cargo"]
    run(*cargo, "build", "--offline", "--quiet", "--target-dir", "target", cwd=project)
    if not any((project / "target").rglob("*.rlib")):
        raise RuntimeError("missing local build products")
    return project / "target", cache, version


def npm_package(home, project, package):
    source = Path(shutil.which("npm")).resolve().parents[1] / "node_modules" / package
    info = json.loads((source / "package.json").read_text())
    if info.get("dependencies"):
        raise ValueError(f"{package} is no longer dependency-free")
    shutil.copytree(source, home / "source")
    archive = home / "Downloads/release/package.tgz"
    with tarfile.open(archive, "w:gz") as tar:
        tar.add(source, arcname="package")
    (project / "package.json").write_text('{"name":"fixture","private":true}')
    run(
        "npm",
        "install",
        "--offline",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
        "--no-update-notifier",
        "--loglevel=error",
        "--cache",
        home / ".npm",
        archive,
        cwd=project,
    )
    return project / "node_modules", home / ".npm/_cacache", info["version"]


def python_package(home, project, package):
    src = Path(sysconfig.get_path("stdlib")) / package
    if src.is_dir():
        ignored = shutil.ignore_patterns("__pycache__", "*.pyc")
        shutil.copytree(src, home / "source", ignore=ignored)
        shutil.copytree(src, project, dirs_exist_ok=True, ignore=ignored)
    else:
        (home / "source").mkdir()
        for destination in (home / "source", project):
            shutil.copy2(src.with_suffix(".py"), destination)
    shutil.make_archive(str(home / "Downloads/release/package"), "zip", home / "source")
    (project / "pyproject.toml").write_text('[project]\nname="fixture"\nversion="0.1.0"\n')
    cache = home / "Library/Caches" / f"org.python.{package}"
    old_prefix = sys.pycache_prefix
    try:
        for prefix in (None, str(cache)):
            sys.pycache_prefix = prefix
            if not compileall.compile_dir(project, force=True, quiet=2):
                raise RuntimeError(f"failed to compile {package}")
    finally:
        sys.pycache_prefix = old_prefix
    return project / "__pycache__", cache, sys.version.split()[0]


def age(directory, days):
    modified = int(time.time()) - days * 86400
    for path in [directory, *directory.rglob("*")]:
        os.utime(path, (modified, modified), follow_symlinks=False)


def selection_record(item, row):
    """Use the actual tile and both cleaner paths, preserving absent rules."""
    direct, tile = row["direct"], row["tile"]
    if direct != row["reused"]:
        raise ValueError(f"{item['group']}: fresh and reused cleaner paths differ")
    expected_rule = (item["kind"] == 0 and item["size"] >= 64 << 10) or (
        item["kind"] == 1 and item["size"] >= 2 << 20
    )
    if (direct is not None) != expected_rule:
        raise ValueError(f"{item['group']}: unexpected cleaner rule coverage")
    if tile is None or (
        tile["bulk"] != row["bulk_selectable"]
        or tile["recommended"] != row["recommended"]
        or tile["recovery"] != row["recovery"]
    ):
        raise ValueError(f"{item['group']}: inconsistent tile")
    if direct is not None and (
        not direct["same_metadata"]
        or direct["bulk"] != row["bulk_selectable"]
        or direct["recovery"] != row["recovery"]
        or (direct["default"] and not direct["bulk"])
        or direct["bytes"] + direct["shared_bytes"] != row["bytes"] + row["shared_bytes"]
    ):
        raise ValueError(f"{item['group']}: inconsistent cleaner eligibility")
    # Expected outcomes come from the fixture, not the scanner's prediction.
    idle = item["intent"] == "eligible"
    cache = idle and item["kind"] == 0
    build = idle and item["kind"] == 1 and item["group"].startswith(("cargo/", "python/"))
    if build and (row["recovery"] != "project_build" or not row["recommended"]):
        raise ValueError(f"{item['group']}: missing source-backed build")
    if row["bulk_selectable"] != (cache or build):
        raise ValueError(f"{item['group']}: incorrect cache or build eligibility")
    # Cargo downloads are opt-in. Cargo build products are selected by default.
    default = build or (cache and not item["group"].startswith("cargo/"))
    if direct is not None and direct["default"] != default:
        raise ValueError(f"{item['group']}: incorrect default")
    return {
        **{field: item[field] for field in ("group", "split", "version", "kind", "intent", "size")},
        "recovery": row["recovery"],
        "score_passed": row["recommended"],
        "treemap_bulk": tile["bulk"],
        "bulk": None if direct is None else direct["bulk"],
        "default": None if direct is None else direct["default"],
    }


def collect(home, ecosystem, builder, package, index, *, panel="reference", selections=None):
    project = home / "Projects" / package
    project.mkdir(parents=True)
    release = home / "Downloads/release"
    release.mkdir(parents=True)
    output, cache, version = builder(home, project, package)
    group = f"{ecosystem}/{package}"

    def read(cases):
        paths = [str(p.relative_to(home)) for p, _, _ in cases]
        rows = audit(home, paths, rules=selections is not None)
        for (_, kind, intent), row in zip(cases, rows, strict=True):
            # Public names only. No raw path, file names or contents.
            item = {
                "group": group,
                "version": version,
                "split": SPLITS[index % len(SPLITS)] if panel == "reference" else panel,
                "kind": kind,
                "intent": intent,
                "size": row["bytes"],
                "factor": row["factor"],
                "x": [float(f"{v:.8g}") if v not in (0, 1) else int(v) for v in row["features"]],
            }
            if selections is not None:
                selections.append(selection_record(item, row))
            yield item

    # Labels follow construction and provenance, independent of model predictions.
    yield from read(
        [
            (home / "source", 3, "keep"),
            (release, 2, "review"),
            (output, 1, "active"),
            (cache, 0, "active"),
        ]
    )
    for directory in (project, cache):
        age(directory, (15, 60, 120, 210, 365)[index % 5])
    yield from read([(output, 1, "eligible"), (cache, 0, "eligible")])
    if ecosystem == "npm":
        # Model class is unchanged. Reproducibility has changed.
        (project / "package-lock.json").unlink()
        yield from read([(output, 1, "review")])


def generate(*, panel="reference", selections=None):
    for ecosystem, builder in (("cargo", cargo_package), ("npm", npm_package), ("python", python_package)):
        for index, package in enumerate(PANELS[panel][ecosystem]):
            with tempfile.TemporaryDirectory() as directory:
                home = Path(directory).resolve()
                yield from collect(
                    home, ecosystem, builder, package, index, panel=panel, selections=selections
                )


def check_frozen(rows, frozen):
    """Compare the live scanner with a frozen cohort, independent of record order."""

    def index(items):
        result = {}
        for row in items:
            key = (row["group"], row["kind"], row["intent"])
            if key in result or len(row["x"]) != 96 or not all(map(math.isfinite, row["x"])):
                raise ValueError(f"{key}: duplicate sample or invalid features")
            result[key] = row
        return result

    original, refreshed = index(frozen), index(rows)
    if not original or original.keys() != refreshed.keys():
        raise ValueError("package membership or intent changed")
    size_drift = feature_drift = 0
    for key, prev in original.items():
        new = refreshed[key]
        for field in ("version", "split", "factor"):
            if prev[field] != new[field]:
                raise ValueError(f"{key}: changed {field} from {prev[field]} to {new[field]}")
        # The first fifteen features depend on allocation, file counts and
        # sampling time. All path, project, risk and name features are stable.
        if prev["x"][15:] != new["x"][15:]:
            raise ValueError(f"{key}: changed context or name features")
        size_drift += new["size"] != prev["size"]
        feature_drift += new["x"] != prev["x"]
    return {"rows": len(rows), "size_changes": size_drift, "numeric_feature_changes": feature_drift}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    panels = parser.add_mutually_exclusive_group()
    panels.add_argument(
        "--holdout", action="store_const", dest="panel", const="holdout", help="build the post-training panel"
    )
    panels.add_argument(
        "--confirmation",
        action="store_const",
        dest="panel",
        const="confirmation",
        help="build the post-policy panel",
    )
    panels.add_argument(
        "--source-policy",
        action="store_const",
        dest="panel",
        const="source_policy",
        help="build the projects reserved for testing source-backed defaults",
    )
    parser.set_defaults(panel="reference")
    parser.add_argument(
        "--check-frozen",
        action="store_true",
        help="compare package labels, contexts and policy with the frozen sample",
    )
    parser.add_argument(
        "--selection-report",
        type=Path,
        help="also validate native selection paths and save public package outcomes as JSON",
    )
    args = parser.parse_args()
    output = args.output
    baseline = Path(__file__).with_name(f"{args.panel}.jsonl")
    frozen_files = tuple(baseline.with_name(f"{name}.jsonl") for name in PANELS)

    def same_file(a, b):
        return a.resolve() == b.resolve() or (a.exists() and b.exists() and a.samefile(b))

    if any(same_file(output, path) and (args.check_frozen or path != baseline) for path in frozen_files):
        parser.error("use a separate output to avoid overwriting a frozen panel")
    selections = None
    if args.selection_report:
        if any(same_file(args.selection_report, path) for path in (*frozen_files, output)):
            parser.error("use a separate file for the selection report")
        selections = []
    rows = list(generate(panel=args.panel, selections=selections))
    output.write_text("".join(json.dumps(r, separators=(",", ":")) + "\n" for r in rows))
    print(f"{len(rows)} rows in {len({r['group'] for r in rows})} projects written to {output}")
    if args.check_frozen:
        frozen = [json.loads(line) for line in baseline.read_text().splitlines()]
        print("Frozen cohort verified", check_frozen(rows, frozen))
    if selections is not None:
        args.selection_report.write_text(json.dumps(selections, indent=2) + "\n")
        for key in ("score_passed", "treemap_bulk", "bulk", "default"):
            print(
                key,
                sum(r[key] is True for r in selections),
                "of",
                sum(r[key] is not None for r in selections),
            )
