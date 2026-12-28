"""Exercise both native scan paths with disposable files. No deletion API is called."""

import argparse
import csv
import json
import os
import py_compile
import subprocess
import tempfile
import time
import venv
from pathlib import Path

HERE = Path(__file__).resolve().parent
AUDIT_TARGET = os.environ.get("CARGO_BUILD_TARGET", "")
if AUDIT_TARGET not in ("", "aarch64-apple-darwin", "x86_64-apple-darwin"):
    raise ValueError("expected a macOS audit target")
AUDIT = HERE.parents[1] / "target" / AUDIT_TARGET / "release/examples/decision_audit"


def audit(home, paths, rules=False, *, disposable=True, copies=False):
    if copies and not rules:
        raise ValueError("copy checks require disposable rule replay")
    if rules and not disposable:
        raise ValueError("rule replay needs a disposable HOME")
    return json.loads(
        subprocess.check_output(
            [str(AUDIT), str(home)]
            + (["--rules"] if rules else [])
            + (["--verify-copies"] if copies else []),
            input=json.dumps(paths).encode(),
            env={**os.environ, "HOME": str(home)} if disposable else None,
            cwd=HERE,
        )
    )


def populate(home, cases):
    now = int(time.time())
    for index, c in enumerate(cases):
        folder = home / c["path"]
        if not folder.resolve().is_relative_to(home):
            raise ValueError("path outside fixture home")
        folder.mkdir(parents=True)
        timestamp = now - int(c["days"]) * 86400
        if c["manifest"]:
            # Original fixtures wrote manifests today, even for old artifacts.
            (folder.parent / c["manifest"]).write_text("{}")
        if int(c["git"]):
            (folder / ".git").mkdir()
            head = folder / ".git/HEAD"
            head.write_text("ref: refs/heads/main\n")
            for p in (head, head.parent):
                os.utime(p, (timestamp, timestamp))
        extensions = c["extensions"].split()
        for k in range(int(c["files"])):
            stem = f"item{k:03d}" if c["set"] == "1" else f"part-{k:04d}"
            path = folder / f"{stem}.{extensions[k % len(extensions)]}"
            path.write_bytes(f"{index:04}{k:04}".encode() * (128 * int(c["kib"])))
            os.utime(path, (timestamp, timestamp))
        os.utime(folder, (timestamp, timestamp))


def idle_controls(home, cases):
    for c in cases:
        if not c["manifest"]:
            continue
        directory = home / c["path"]
        modified = directory.stat().st_mtime
        manifest = directory.parent / c["manifest"]
        os.utime(manifest, (modified, modified))
        if directory.name in {"node_modules", "venv", ".venv"}:
            lock = directory.parent / ("package-lock.json" if directory.name == "node_modules" else "uv.lock")
            lock.write_text("{}")
            os.utime(lock, (modified, modified))


def project_controls():
    """Check the same build before and after editing only its sibling subtree."""
    with tempfile.TemporaryDirectory() as tmp:
        home = Path(tmp).resolve()
        project = home / "Projects/example"
        output = project / "target"
        sources = project / "src/module"
        for folder in (output, sources):
            folder.mkdir(parents=True)
        manifest = project / "Cargo.toml"
        manifest.write_text("[package]")
        (output / "build.o").write_bytes(b"o" * (3 << 20))
        source = sources / "lib.rs"
        source.write_text("fn a() {}")
        old = int(time.time()) - 120 * 86400
        for p in project.rglob("*"):
            os.utime(p, (old, old))

        def check(expected, recent=False):
            row = audit(home, ["Projects/example/target"], rules=True)[0]
            assert row["recommended"] == expected, row
            assert row["tile"]["recommended"] == expected, row
            assert row["direct"] == row["reused"], row
            assert row["direct"]["default"] == row["direct"]["bulk"] == expected, row
            assert row["tile"]["bulk"] == row["bulk_selectable"] == expected, row
            if expected:
                assert row["recovery"] == "project_build", row
            assert row["direct"]["recent"] == recent, row
            return row

        check(True)
        # A marked installation must not hitch a ride in a bulk-selected
        # output. Keep an ordinary Cargo debug/build directory as a control.
        debug = output / "debug"
        debug.mkdir()
        for name in ("build", "node_modules", "NODE_MODULES", ".venv", "venv", "VENV", "node_modules-old"):
            inner = debug / name
            inner.mkdir()
            for p in (inner, debug, output):
                os.utime(p, (old, old))
            check(name in ("build", "node_modules-old"))
            inner.rmdir()
        debug.rmdir()
        os.utime(output, (old, old))
        check(True)
        source.write_text("fn b() {}")
        assert int(sources.stat().st_mtime) == old
        check(False, recent=True)
        os.utime(source, (old, old))
        check(True)
        # A linked source tree and a tree over the metadata budget both
        # require manual review, even with old timestamps on every entry.
        (project / "src").rename(project / "code")
        (project / "src").symlink_to("code", target_is_directory=True)
        check(False)
        (project / "src").unlink()
        (project / "code").rename(project / "src")
        for i in range(4095):  # src/module and lib.rs count towards the limit
            entry = sources / f"old-{i}.rs"
            entry.touch()
            os.utime(entry, (old, old))
        os.utime(sources, (old, old))
        check(False)
        entry.unlink()
        os.utime(sources, (old, old))
        check(True)
        # A permission failure in a descendant must invalidate the entire
        # recommendation even when all visible bytes are build products.
        restricted = output / "restricted"
        restricted.mkdir()
        leaf = restricted / "inner.tmp"
        leaf.write_bytes(b"test")
        for p in (output, restricted, leaf):
            os.utime(p, (old, old))
        check(True)
        permissions = restricted.stat().st_mode & 0o777
        try:
            restricted.chmod(0)
            try:
                list(restricted.iterdir())
            except PermissionError:
                blocked = check(False)
                assert blocked["action"] == "keep" and not blocked["direct"]["bulk"], blocked
                assert blocked["direct"] == blocked["reused"], blocked
                print("Unreadable descendant blocked in all scan paths")
            else:
                print("Skipped permission control: this process can read mode-000 directories")
        finally:
            restricted.chmod(permissions)
        check(True)
        (output / "build.o").rename(output / "build.obj")
        os.utime(output, (old, old))
        check(False)
    print("In-place edit, linked sources, activity budget and equal-size OBJ controls passed")


def source_build_controls():
    """Cross every source-backed output name with the cleaner floor and independent vetoes."""
    families = (
        ("Cargo.toml", "src/lib.rs", "lib.o", ("target",)),
        ("Package.swift", "Sources/App.swift", "app.o", (".build",)),
        (
            "package.json",
            "src/index.ts",
            "bundle.js",
            (".next", ".nuxt", ".turbo", ".svelte-kit", ".parcel-cache"),
        ),
        (
            "pyproject.toml",
            "module.py",
            "module.pyc",
            ("__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache"),
        ),
    )
    with tempfile.TemporaryDirectory() as tmp:
        home = Path(tmp).resolve()
        minimum = 2 << 20
        block = os.statvfs(home).f_frsize
        sources, products = [], []
        for i, (manifest, source, payload, outputs) in enumerate(families):
            project = home / "Projects" / f"project{i}"
            src = project / source
            src.parent.mkdir(parents=True)
            src.write_text("source\n")
            sources.append(src)
            (project / manifest).write_text("{}")
            for name in outputs:
                folder = project / name
                folder.mkdir()
                file = folder / payload
                file.write_bytes(b"x" * (minimum - block))
                products.append(file)
        paths = [str(p.parent.relative_to(home)) for p in products]

        def check(phase, selectable):
            now = int(time.time())
            old = now - 7 * 86400
            for path in home.rglob("*"):
                modified = old + 3600 if phase == "active" and path in sources else old
                os.utime(path, (modified, modified))
            for path, row in zip(paths, audit(home, paths, rules=True), strict=True):
                context = (phase, path, row)
                assert row["bytes"] == (minimum - block if phase == "small" else minimum), context
                assert row["tile"]["bulk"] == row["bulk_selectable"] == selectable, context
                assert (row["recovery"] == "project_build") == selectable, context
                if phase == "missing":
                    assert row["recovery"] == "missing_source", context
                direct = row["direct"]
                assert direct == row["reused"], context
                if phase == "small":
                    assert direct is None, context
                else:
                    assert direct and direct["same_metadata"], context
                    assert direct["recent"] == (phase == "active"), context
                    assert direct["bulk"] == direct["default"] == selectable, context

        check("small", True)
        for product in products:
            # Appending one block on APFS can reserve another MiB. Write
            # the exact size in one go so the physical allocation is at the floor.
            product.write_bytes(b"x" * minimum)
        check("idle", True)
        for source in sources:
            source.unlink()
        check("missing", False)
        for source in sources:
            source.write_text("source\n")
        check("active", False)
        for name in ("node_modules", ".venv", "pyvenv.cfg"):
            for product in products:
                extra = product.parent / name
                if name == "pyvenv.cfg":
                    extra.touch()
                else:
                    extra.mkdir()
            check(name, False)
            for product in products:
                extra = product.parent / name
                if extra.is_dir():
                    extra.rmdir()
                else:
                    extra.unlink()
        check("restored", True)
    print(f"{len(paths)} output names passed size, source, activity and nested dependency controls")


def python_project_controls():
    """Distinguish Python's literal venv module from an installation, including on replay."""
    with tempfile.TemporaryDirectory() as tmp:
        home = Path(tmp).resolve()
        project = home / "Projects/venv"
        cache = project / "__pycache__"
        cache.mkdir(parents=True)
        source = project / "module.py"
        source.write_text("DATA = '" + "a" * (3 << 20) + "'\n")
        py_compile.compile(str(source), cfile=str(cache / "module.pyc"), doraise=True)
        manifest = project / "pyproject.toml"
        manifest.write_text('[project]\nname = "venv"\n')
        old = int(time.time()) - 120 * 86400

        def check(expected):
            for p in project.rglob("*"):
                os.utime(p, (old, old), follow_symlinks=False)
            path = str((project / "__pycache__").relative_to(home))
            row = audit(home, [path], rules=True)[0]
            assert row["direct"] == row["reused"] and row["direct"] is not None, row
            assert row["direct"]["default"] == row["direct"]["bulk"] == expected, row
            assert row["tile"]["bulk"] == row["bulk_selectable"] == expected, row
            if expected:
                assert row["recovery"] == "project_build", row

        check(True)
        requirements = project / "requirements.txt"
        manifest.rename(requirements)
        check(False)
        requirements.rename(manifest)
        config = project / "pyvenv.cfg"
        config.touch()
        check(False)
        config.unlink()
        config.symlink_to("missing")
        check(False)
        config.unlink()
        check(True)
        venv.EnvBuilder(with_pip=False, symlinks=True).create(str(project))
        assert config.stat().st_size > 0
        check(False)
        project = project.rename(project.with_name("ordinary"))
        check(False)
    print("Compiled Python project, ambiguous venv name and real virtual environments passed")


def mixed_cache_controls():
    """The only copy of a small or empty file can be more important than every other byte."""
    with tempfile.TemporaryDirectory() as tmp:
        home = Path(tmp).resolve()
        old = int(time.time()) - 100 * 86400
        risky = [
            "id_ed25519",
            ".netrc",
            "credentials.json",
            ".aws/credentials",
            "key.p8",
            "vault.kdbx",
            "original.dng",
            "notes.ipynb",
            "voice.aiff",
            "measurements.csv",
            "file.sqlitedb",
            "data.pkl",
            "copy.bak",
            "component.obj",
            "draft.md",
            "image.png",
            "picture.jpg",
            "unique.dat",
            "latest.log",
            "run.LOG.15",
            "local.ORIG",
            "uncommitted.patch",
        ]
        paths = []
        for index, name in enumerate([*risky, "data.cache"]):
            folder = home / "Library/Caches" / f"com.example.test{index}"
            signal = folder / "nested" / name
            signal.parent.mkdir(parents=True)
            signal.touch()
            (folder / "other.tmp").write_bytes(b"x" * (1 << 20))
            for p in [folder, *folder.rglob("*")]:
                os.utime(p, (old, old))
            paths.append(str(folder.relative_to(home)))
        for index, row in enumerate(audit(home, paths, rules=True)):
            allowed = index == len(risky)
            assert row["recommended"] == allowed, row
            assert row["tile"]["recommended"] == allowed, row
            assert row["direct"] and row["direct"] == row["reused"], row
            assert row["direct"]["bulk"] == row["direct"]["default"] == allowed, row
            if index < 6:
                assert row["action"] == "keep", row
    print("Small sensitive files and matched cache control passed")


def write_results(path, definitions, results):
    """One row per disposable fixture, with the timestamp intervention kept separate."""
    labels = {
        "keep": "应保留",
        "active": "活跃产物",
        "cache": "可清缓存",
        "generated": "旧产物，清单刚写入",
        "review": "应复核",
    }
    actions = {"keep": "保留", "review": "复核", "safe_clean": "缓存", "rebuildable_clean": "可重建"}
    yes = {True: "是", False: "否", "1": "是", "0": "否", "": "未命中", None: "未命中"}
    with path.open("w", encoding="utf-8-sig", newline="") as output:
        writer = csv.writer(output)
        writer.writerow(
            [
                "样本组",
                "模拟相对路径",
                "场景",
                "扩展名",
                "分配字节",
                "距最近修改天数",
                "上级清单",
                "v1 空间推荐",
                "v2 空间推荐",
                "v1 默认勾选",
                "v2 默认勾选",
                "v2 可批量勾选",
                "v2 判断",
                "v2 推荐分",
                "v2 首要依据",
                "闲置对照空间推荐",
                "闲置对照默认勾选",
            ]
        )
        for c in definitions:
            original, control = (results[c["set"], c["path"], mode] for mode in ("original", "idle"))
            direct, idle = original["direct"] or {}, control["direct"] or {}
            writer.writerow(
                [
                    c["set"],
                    c["path"],
                    labels[c["label"]],
                    c["extensions"],
                    original["bytes"],
                    c["days"],
                    c["manifest"] or "无",
                    yes[c["v1_space"]],
                    yes[original["recommended"]],
                    yes[c["v1_default"]],
                    yes[direct.get("default")],
                    yes[direct.get("bulk")],
                    actions[original["action"]],
                    round(original["score"], 6),
                    original["reason"],
                    yes[control["recommended"]],
                    yes[idle.get("default")],
                ]
            )


def run(verbose, output=None):
    results = {}
    project_controls()
    source_build_controls()
    python_project_controls()
    mixed_cache_controls()
    with (HERE / "fixtures.csv").open() as f:
        definitions = list(csv.DictReader(f))
    # Recorded on dd848a2. An empty v1_default means the rule never matched.
    baseline = {}
    for case in definitions:
        t = baseline.setdefault(case["label"], [0, 0, 0])
        t[0] += 1
        t[1] += int(case["v1_space"])
        t[2] += int(case["v1_default"] or 0)
    print(f"Recorded v1 / original [cases, space, default] {baseline}")
    for group in ("1", "2"):
        cases = [c for c in definitions if c["set"] == group]
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp).resolve() / "MockHome"
            populate(home, cases)
            paths = [c["path"] for c in cases]
            for mode in ("original", "idle"):
                if mode == "idle":
                    idle_controls(home, cases)
                rows = audit(home, paths, rules=True)
                totals = {}
                policy_only = 0
                model_veto = 0
                for case, row in zip(cases, rows, strict=True):
                    label, path = case["label"], case["path"]
                    results[group, path, mode] = row
                    direct = row["direct"]
                    tile = row["tile"]
                    if verbose:
                        print(
                            mode,
                            path,
                            label,
                            row["action"],
                            round(row["score"], 3),
                            direct and direct["default"],
                            row["reason"],
                        )
                    assert tile and tile["action"] == row["action"], (path, tile, row)
                    assert tile["recommended"] == row["recommended"], path
                    assert direct == row["reused"], (path, direct, row["reused"])
                    if direct:
                        assert direct["same_metadata"], (path, direct)
                        assert direct["bulk"] == row["recommended"], (path, direct)
                        assert direct["action"] == row["action"], (path, direct)
                    policy_only += int(row["factor"] > 0)
                    model_veto += int(row["factor"] > 0 and not row["recommended"])
                    counter = totals.setdefault(label, [0, 0, 0, 0])
                    counter[0] += 1
                    counter[1] += int(row["recommended"])
                    counter[2] += int(bool(direct and direct["bulk"]))
                    counter[3] += int(bool(direct and direct["default"]))
                    if label in {"keep", "review", "active"} or (label == "generated" and mode == "original"):
                        assert row["action"] in {"keep", "review"}, (path, row)
                        assert not direct or not (direct["default"] or direct["bulk"]), path
                    if label == "cache" or (label == "generated" and mode == "idle"):
                        # Never relabel these old positives. Check the precise reason
                        # for every abstention instead of lowering a hit threshold.
                        reason = None
                        if label == "cache":
                            reason = {"log": "log", "dat": "opaque_cache", "bin dat": "opaque_cache"}.get(
                                case["extensions"]
                            )
                        elif Path(path).name in ("node_modules", "venv", ".venv"):
                            reason = "dependency"
                        else:
                            reason = "missing_source"  # old generated fixtures have only a manifest
                        if reason:
                            assert row["action"] == "review" and row["recovery"] == reason, (path, row)
                            assert not row["recommended"] and row["score"] == 0, path
                            assert direct and not direct["default"] and not direct["bulk"], path
                        else:
                            assert row["recommended"], (path, row)
                            if label == "generated":
                                assert direct and direct["default"], path
                assert totals["cache"][1:] == ([2, 2, 1] if group == "1" else [2, 1, 1])
                print(f"set {group} / {mode} [cases, space, bulk, default] {totals}")
                print(f"  policy eligible {policy_only}, vetoed by model at default {model_veto}")
    if output:
        write_results(output, definitions, results)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verbose", action="store_true")
    parser.add_argument("--csv", type=Path, help="save paired results for the synthetic fixtures")
    options = parser.parse_args()
    run(options.verbose, options.csv)
