"""Optional offline installer integration. Only build generated packages.

Preserve real installer layouts, symlinks, and the relative order of mtimes.
Compare an independent reinstall, a saved copy, and an edit with the mtime
restored. The Python oracle sees only these generated test files. The normal
scanner never receives file contents.
"""

import os
import shutil
import subprocess
import sys
import tempfile
import time
import zipfile
from pathlib import Path

from rebuild import generate
from regression import audit

MANAGERS = ("npm", "pnpm-hoisted", "pnpm-isolated", "uv")
STATES = ("reinstall", "saved", "restored-time", "edited", "missing-lock", "missing-copy")


def wheel(project):
    dist = "tables-1.0.0.dist-info"
    name = "tables-1.0.0-py3-none-any.whl"
    with zipfile.ZipFile(project / name, "w") as whl:
        whl.writestr("tables/__init__.py", 'table=b"' + "x" * (2**21) + '"\n')
        whl.writestr(f"{dist}/METADATA", "Metadata-Version: 2.1\nName: tables\nVersion: 1.0.0\n\n")
        whl.writestr(f"{dist}/WHEEL", "Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: py3-none-any\n")
        entries = [*whl.namelist(), f"{dist}/RECORD"]
        whl.writestr(f"{dist}/RECORD", "".join(f"{leaf},,\n" for leaf in entries))
    (project / "pyproject.toml").write_text(
        '[project]\nname="demo"\nversion="1.0.0"\nrequires-python=">=3.10"\n'
        'dependencies=["tables==1.0.0"]\n[tool.uv.sources]\ntables={path="' + name + '"}\n'
    )


def prepare(manager, project, work):
    if manager == "uv":
        wheel(project)
        return (
            ".venv",
            "uv.lock",
            (
                "uv",
                "sync",
                "--no-index",
                "--offline",
                "--no-install-project",
                "--link-mode=copy",
                "--python",
                sys.executable,
                "--quiet",
            ),
        )
    fixture = work / "fixture"
    generate(fixture, "npm", True)
    for leaf in ["package.json", "tables-1.0.0.tgz"]:
        shutil.copyfile(fixture / leaf, project / leaf)
    if manager == "npm":
        shutil.copyfile(fixture / "package-lock.json", project / "package-lock.json")
        return (
            "node_modules",
            "package-lock.json",
            (
                "npm",
                "ci",
                "--offline",
                "--ignore-scripts",
                "--no-audit",
                "--no-fund",
                "--no-update-notifier",
                "--silent",
            ),
        )
    linker = manager.split("-")[1]
    return (
        "node_modules",
        "pnpm-lock.yaml",
        (
            "pnpm",
            "install",
            "--offline",
            "--ignore-scripts",
            "--config.node-linker=" + linker,
            "--store-dir",
            str(work / "store"),
            "--package-import-method=copy",
            "--reporter=silent",
        ),
    )


def snapshot(folder):
    files, dirs, links = {}, set(), 0
    for p in folder.rglob("*"):
        relative = p.relative_to(folder)
        if p.is_symlink():
            links += 1
        elif p.is_dir():
            dirs.add(relative)
        elif p.is_file():
            links += int(p.stat().st_nlink > 1)
            files[relative] = p.read_bytes()
        else:
            raise ValueError("unexpected special file in generated fixture")
    return files, dirs, links


def exercise(manager, base):
    home = base / "MockHome"
    project = home / "Projects" / "app"
    project.mkdir(parents=True)
    work = base / "work"
    work.mkdir()
    env = {
        **os.environ,
        "HOME": str(work),
        "COREPACK_ENABLE_NETWORK": "0",
        "npm_config_offline": "true",
        "PNPM_HOME": str(work / "pnpm"),
        "UV_OFFLINE": "1",
        "UV_CACHE_DIR": str(work / "cache"),
        "UV_PYTHON_DOWNLOADS": "never",
    }
    for key in ["VIRTUAL_ENV", "UV_PROJECT_ENVIRONMENT", "UV_PYTHON", "NPM_CONFIG_USERCONFIG"]:
        env.pop(key, None)
    name, lock, command = prepare(manager, project, work)
    folder = project / name
    relative = folder.relative_to(home)
    reference = home / "TrustedCopy" / relative
    reference.parent.mkdir(parents=True)
    subprocess.run(command, env=env, cwd=project, check=True, timeout=90)
    folder.rename(reference)
    subprocess.run(command, env=env, cwd=project, check=True, timeout=90)
    first, _, _ = snapshot(reference)
    after, _, links = snapshot(folder)
    if not first or not after:
        raise ValueError("installer created no payload")
    changed_files = sum(first.get(p) != after.get(p) for p in set(first) | set(after))
    # Shift the timeline instead of making the lock, receipt and payload all
    # appear to have been written at exactly the same instant.
    for p in [project, *project.rglob("*")]:
        t = p.lstat().st_mtime_ns - 60 * 86400 * 10**9
        if t > 0:
            os.utime(p, ns=(t, t), follow_symlinks=False)
    code = folder / max(after, key=lambda p: len(after[p]))
    if code.suffix not in (".js", ".py") or code.stat().st_size < 2**21:
        raise ValueError("expected generated package source as largest file")
    original = code.stat().st_mtime_ns
    for state in STATES:
        if state == "saved":
            reference.rename(base / "first-install")
            shutil.copytree(folder, reference, symlinks=True)
        elif state == "restored-time":
            with code.open("r+b") as stream:
                stream.seek(-1, os.SEEK_END)
                stream.write(b"!")
            os.utime(code, ns=(original, original))
        elif state == "edited":
            newer = int(time.time()) - 20 * 86400
            os.utime(code, (newer, newer))
        elif state == "missing-lock":
            (project / lock).unlink()
        elif state == "missing-copy":
            reference.rename(base / "removed-copy")

        if not reference.exists():
            expected = "blocked"
        else:
            a, b = snapshot(folder), snapshot(reference)
            expected = "blocked" if a[2] or b[2] else ("matched" if a[:2] == b[:2] else "different")
        row = audit(home, [str(relative)], rules=True, copies=True)[0]
        rule = row["direct"]
        if (
            not rule
            or not rule["same_metadata"]
            or rule != row["reused"]
            or not row["tile"]
            or row["tile"]["recovery"] != row["recovery"]
            or rule["recovery"] != row["recovery"]
            or row["tile"]["bulk"]
            or rule["bulk"]
            or rule["default"]
            or rule["tier"] != "review"
            or rule["bytes"] + rule["shared_bytes"] != row["bytes"] + row["shared_bytes"]
            or row["copy_status"] != expected
        ):
            raise ValueError(
                f"{manager}/{state}: inconsistent selection or copy comparison, expected {expected}"
            )
        if manager == "npm" and state in ("reinstall", "saved") and expected != "matched":
            raise ValueError("lost a real independent npm copy control")
        if state in ("restored-time", "edited", "missing-lock", "missing-copy") and expected == "matched":
            raise ValueError("the edit must remain observable in the independent oracle")
        yield {
            "installer": manager,
            "state": state,
            "regular_files": len(after),
            "links": links,
            "reinstall_file_differences": changed_files,
            "recovery": row["recovery"],
            "hint": row["recommended"],
            "default": rule["default"],
            "bulk": rule["bulk"],
            "expected_copy": expected,
            "copy_status": row["copy_status"],
        }


def collect(scratch=None):
    for manager in MANAGERS:
        with tempfile.TemporaryDirectory(dir=scratch) as tmp:
            yield from exercise(manager, Path(tmp).resolve())
