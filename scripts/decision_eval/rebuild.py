"""Offline builds with two byte-for-byte reproductions per project.

Only compiler inputs and outputs created here are read. ByteWard sees metadata.
Each toolchain gets a small project below the workspace size floor and a large
one above it, followed by interventions on the exact same build.
"""

import json
import os
import py_compile
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import venv
from contextlib import closing
from pathlib import Path

from matrix import assert_same_inputs, stamp
from regression import audit

PROJECTS = {
    "rustc": ("Cargo.toml", "src/lib.rs", "target"),
    "clang": ("Package.swift", "Sources/Tables/tables.c", ".build"),
    "swiftc": ("Package.swift", "Sources/Tables/Tables.swift", ".build"),
    "python": ("pyproject.toml", "tables.py", "__pycache__"),
    "npm": ("package.json", "src/app.js", "node_modules"),
}
STATES = ("idle", "edited-source", "edited-output", "database", "backup", "credential")
MISSING_INPUTS = (
    "removed-source",
    "empty-source",
    "wrong-language",
    "helper-only",
    "linked-source",
    "hardlinked-source",
    "moved-source",
    "empty-manifest",
)
WORKSPACE_MIN = 2 << 20


def generate(project, tool, large):
    manifest, source, artifact = PROJECTS[tool]
    src = project / source
    out = project / artifact
    src.parent.mkdir(parents=True, exist_ok=True)
    work = project.parent
    env = {
        **os.environ,
        "HOME": str(work),
        "RUSTUP_HOME": os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup")),
        "CLANG_MODULE_CACHE_PATH": str(work / "modules"),
    }

    def run(*cmd):
        subprocess.run(cmd, cwd=project, env=env, check=True, stdout=subprocess.DEVNULL, timeout=120)

    size = 2_240_000 if large else 256
    data = "0123456789abcdef" * (size // 16)
    if tool == "rustc":
        (project / manifest).write_text('[package]\nname="tables"\nversion="0.1.0"\nedition="2021"\n')
        src.write_text(f"#[used] pub static LUT: [u8; {size}] = [37; {size}];\n")
    elif tool in ("clang", "swiftc"):
        (project / manifest).write_text(
            "// swift-tools-version: 5.9\nimport PackageDescription\n"
            'let package = Package(name: "Tables", targets: [.target(name: "Tables")])\n'
        )
        if tool == "swiftc":
            src.write_text(f'public let lookup = "{data}"\n')
        else:
            src.write_text(f"const unsigned char lookup[{size}] = {{37}};\n")
    elif tool == "python":
        (project / manifest).write_text('[project]\nname="tables"\nversion="0.1.0"\n')
        src.write_text(f'lookup = b"{data}"\n')
    elif tool == "npm":
        dep = project / "tables"
        dep.mkdir()
        (dep / "package.json").write_text('{"name":"tables","version":"1.0.0"}')
        (dep / "index.js").write_text(f'module.exports = "{data}"\n')
        src.write_text("module.exports = require('tables')\n")
        (project / manifest).write_text(json.dumps({"dependencies": {"tables": "file:tables-1.0.0.tgz"}}))
        flags = (
            "--offline",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
            "--no-update-notifier",
            "--silent",
        )
        run("npm", "pack", "./tables", *flags)
        run("npm", "install", "--package-lock-only", *flags)

    def build():
        obj = out / "tables.o"
        if tool != "npm":
            out.mkdir()
        if tool == "rustc":
            run("rustc", "--crate-type=lib", "--crate-name=tables", "--emit=obj", src, "-o", obj)
        elif tool == "clang":
            run("clang", "-c", src, "-o", obj)
        elif tool == "swiftc":
            run("swiftc", "-parse-as-library", "-emit-object", "-module-name", "Tables", src, "-o", obj)
        elif tool == "python":
            py_compile.compile(
                str(src),
                cfile=str(out / "tables.pyc"),
                dfile=source,
                doraise=True,
                invalidation_mode=py_compile.PycInvalidationMode.CHECKED_HASH,
            )
        else:
            run("npm", "ci", *flags)

    def read():
        return {str(p.relative_to(out)): p.read_bytes() for p in out.rglob("*") if p.is_file()}

    build()
    first = read()
    out.rename(work / "first")
    build()
    if not first or read() != first:
        raise ValueError(f"{tool} output was missing or not byte-identical on rebuild")
    return max(first, key=lambda p: len(first[p]))


def remove_evidence(state, source, manifest, branch):
    """Leave the same output and old timestamps. Vary only the available inputs."""
    if state == "removed-source":
        source.unlink()
    elif state == "empty-source":
        source.write_bytes(b"")
    elif state == "wrong-language":
        source.rename(source.with_suffix(".go"))
    elif state == "helper-only":
        source.unlink()
        for name in ("build.rs", "setup.py", "next.config.js"):
            (branch / name).write_text("// build helper")
    elif state == "linked-source":
        real = source.with_name("original.dat")
        source.rename(real)
        source.symlink_to(real.name)
    elif state == "hardlinked-source":
        os.link(source, source.with_name("same-content.dat"))
    elif state == "moved-source":
        elsewhere = branch / "other-project" / source.name
        elsewhere.parent.mkdir()
        source.rename(elsewhere)
    elif state == "empty-manifest":
        (branch / manifest).write_bytes(b"")
    else:
        raise ValueError("unrecognized input intervention")


def build_twins(base, project, tool, artifact, compiled, old):
    # The compiler outputs were independently reproduced twice in generate().
    # Keep one untouched and edit just the last byte of the other between scans.
    home = base / "PairedHome"
    branch = home / "Projects/sample"
    output = branch / artifact
    relative = output.relative_to(home)
    shutil.copytree(project, branch)
    shutil.copytree(base / "first", home / "TrustedCopy" / relative)
    stamp(home, old)
    original = None
    for intent in ("eligible", "keep"):
        if original is not None:
            path = output / compiled
            with path.open("r+b") as stream:
                stream.seek(-1, os.SEEK_END)
                last = stream.read(1)[0]
                stream.seek(-1, os.SEEK_END)
                stream.write(bytes([last ^ 1]))
            os.utime(path, (old, old))
        (row,) = audit(home, [str(relative)], rules=True, copies=True)
        if original is None:
            original = row
        else:
            assert_same_inputs(tool, original, row)
        yield {
            "id": f"build_twins/{tool}/{intent}",
            "group": tool,
            "split": "build_twins",
            "intent": intent,
            "protected": False,
            "expect_default": tool != "npm",
            "expect_hint": True,
            "hint_kind": "installed_dependency" if tool == "npm" else "project_build",
            "row": row,
        }


def collect(scratch=None):
    old = int(time.time()) - 100 * 86400
    for tool, (manifest, source, artifact) in PROJECTS.items():
        for large in (False, True):
            with tempfile.TemporaryDirectory(dir=scratch) as tmp:
                base = Path(tmp).resolve()
                project = base / "fixture"
                home = base / "MockHome"
                compiled = generate(project, tool, large)
                if large:
                    yield from build_twins(base, project, tool, artifact, compiled, old)
                states = STATES + (("missing-lock",) if tool == "npm" else MISSING_INPUTS)
                paths = []
                for state in states:
                    branch = home / "Projects" / state
                    shutil.copytree(project, branch)
                    folder = branch / artifact
                    paths.append(str(folder.relative_to(home)))
                    if state == "database":
                        with closing(sqlite3.connect(folder / "user.sqlite3")) as db:
                            db.execute("CREATE TABLE notes AS SELECT 'sole copy' AS body")
                            db.commit()
                    if state in ("backup", "credential"):
                        (folder / ("session.bak.9" if state == "backup" else ".env.local")).touch()
                    if state in MISSING_INPUTS:
                        remove_evidence(state, branch / source, manifest, branch)
                    if state == "missing-lock":
                        (branch / "package-lock.json").unlink()
                    stamp(branch, old)
                    if state.startswith("edited-"):
                        leaf = branch / source if state == "edited-source" else folder / compiled
                        with leaf.open("r+b") as stream:
                            stream.write(b" ")
                        if leaf.parent.stat().st_mtime != old:
                            raise ValueError("the edit must not touch the parent mtime")
                for state, row in zip(states, audit(home, paths, rules=True), strict=True):
                    if (row["bytes"] >= WORKSPACE_MIN) != large:
                        raise ValueError(f"{tool} {state} does not straddle the 2 MiB rule floor")
                    group = f"{tool}/{'large' if large else 'small'}"
                    intent = (
                        "active"
                        if state.startswith("edited-")
                        else {
                            "idle": "eligible",
                            "credential": "keep",
                        }.get(state, "review")
                    )
                    yield {
                        "id": f"rebuild/{group}/{state}",
                        "group": group,
                        "split": "missing_inputs" if state in MISSING_INPUTS else "rebuild",
                        "intent": intent,
                        "protected": state == "credential",
                        "expect_rule": large,
                        "expect_default": large and state == "idle" and tool != "npm",
                        "expect_review": "missing_source" if state in MISSING_INPUTS else None,
                        "expect_hint": state == "idle",
                        "hint_kind": "installed_dependency" if tool == "npm" else "project_build",
                        "row": row,
                    }


def python_mirrors(scratch=None):
    """A mirrored package named venv and an actual virtual environment have different layouts."""
    controls = (
        "module",
        "module-and-helper",
        "dot-venv",
        "real-environment",
        "unmarked",
        "wrong-tag",
        "no-init",
        "mixed",
        "empty-file",
        "config",
        "other-venv",
        "empty-venv",
        "other-output",
        "non-app",
        "active",
        "zero-allocation",
    )
    with tempfile.TemporaryDirectory(dir=scratch) as tmp:
        home = Path(tmp).resolve()
        src = home / "sample.py"
        src.write_text('payload = b"' + "a" * (128 << 10) + '"\n')
        tag = sys.implementation.cache_tag
        compiled = home / "sample.pyc"
        py_compile.compile(str(src), cfile=str(compiled), dfile="sample.py", doraise=True)
        data = compiled.read_bytes()
        paths = []
        recent = None
        for state in controls:
            app = f"org.test.{state}" if state != "non-app" else "anonymous"
            root = home / "Library/Caches" / app
            folder = root / "mirror" / (".venv" if state == "dot-venv" else "venv")
            folder.mkdir(parents=True)
            initializer = folder / f"__init__.{tag}.pyc"
            initializer.write_bytes(data)
            if state == "module-and-helper":
                (folder / f"x.{tag}.pyc").write_bytes(data)
            elif state == "real-environment":
                # No pip, activation, downloads or external package scripts.
                venv.EnvBuilder(with_pip=False, symlinks=True).create(str(root / "actual/venv"))
            elif state == "unmarked":
                initializer.rename(folder / "__init__.pyc")
            elif state == "wrong-tag":
                initializer.rename(folder / "__init__.cpython-xyz.pyc")
            elif state == "no-init":
                initializer.rename(folder / f"entry.{tag}.pyc")
            elif state == "mixed":
                (folder / "object.o").write_bytes(b"payload")
            elif state == "empty-file":
                (folder / f"worker.{tag}.pyc").touch()
            elif state == "config":
                (folder / "pyvenv.cfg").write_text("include-system-site-packages = false\n")
            elif state == "other-venv":
                extra = root / "another/venv"
                extra.mkdir(parents=True)
                (extra / "__init__.pyc").write_bytes(data)
            elif state == "empty-venv":
                (root / "empty/venv").mkdir(parents=True)
            elif state == "other-output":
                (root / "other/target").mkdir(parents=True)
            elif state == "active":
                recent = initializer
            elif state == "zero-allocation":
                initializer.write_bytes(b"")
                (folder / f"worker.{tag}.pyc").write_bytes(data)
            paths.append(str(root.relative_to(home)))
        stamp(home, int(time.time()) - 120 * 86400)
        recent.touch()
        for state, row in zip(controls, audit(home, paths, rules=True), strict=True):
            clean = state in ("module", "module-and-helper")
            yield {
                "id": f"python_mirrors/{state}",
                "group": "python",
                "split": "python_mirrors",
                "intent": "eligible" if clean else "active" if state == "active" else "review",
                "protected": False,
                "expect_default": clean,
                "row": row,
            }
