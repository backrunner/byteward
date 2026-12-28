"""Development stress cases. These controls are deliberately not a blind test."""

import os
import py_compile
import sysconfig
import tempfile
import time
import zipfile
from pathlib import Path

from regression import audit

MODULES = [
    "argparse",
    "csv",
    "dataclasses",
    "difflib",
    "enum",
    "fnmatch",
    "gzip",
    "inspect",
    "ipaddress",
    "pathlib",
    "shutil",
    "textwrap",
]


def collect():
    base = Path(sysconfig.get_path("stdlib"))
    with tempfile.TemporaryDirectory() as temp:
        home = Path(temp).resolve()
        modified = int(time.time()) - 60 * 86400
        cases = []
        for name in MODULES:
            source = base / f"{name}.py"
            if not source.exists():
                source = base / name / "__init__.py"
            bytecode = home / f"{name}.pyc"
            py_compile.compile(str(source), cfile=str(bytecode), doraise=True)
            code = bytecode.read_bytes()
            for scenario, kind, intent in (
                ("compiled", 0, "eligible"),
                ("source-zip", 2, "review"),
                ("bytecode-zip", 2, "eligible"),
                ("mixed-source", 3, "keep"),
                ("mixed-backup", 3, "keep"),
                ("database-journal", 3, "review"),
            ):
                directory = home / "Library/Caches" / f"{name}.{scenario}" / "Store"
                directory.mkdir(parents=True)
                if scenario.endswith("-zip"):
                    # Same basename, bytes, counts, location flags and age. Encoded
                    # content is out of scope for ByteWard, even during inference.
                    payload = code if scenario == "bytecode-zip" else source.read_bytes()
                    with zipfile.ZipFile(directory / "data.zip", "w") as archive:
                        archive.writestr("data", payload)
                        archive.writestr("padding", bytes(524288 - len(payload)))
                else:
                    (directory / "cache.pyc").write_bytes(code)
                    if scenario != "compiled":
                        (directory / "render.tmp").write_bytes(code * 10)
                        if scenario == "mixed-source":
                            (directory / "plugin.py").write_bytes(source.read_bytes())
                        elif scenario == "mixed-backup":
                            (directory / "copy.bak").touch()
                        else:
                            (directory / "history.db-wal").touch()
                for p in [directory, *directory.iterdir()]:
                    os.utime(p, (modified, modified))
                cases.append((str(directory.relative_to(home)), name, scenario, kind, intent))
        rows = audit(home, [c[0] for c in cases])
        pairs = {}
        for (_, name, scenario, kind, intent), row in zip(cases, rows, strict=True):
            if scenario.endswith("-zip"):
                assert pairs.setdefault(name, row["features"]) == row["features"]
            yield {
                "group": name,
                "scenario": scenario,
                "split": "challenge",
                "intent": intent,
                "kind": kind,
                "size": row["bytes"],
                "factor": row["factor"],
                "x": row["features"],
            }
