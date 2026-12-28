"""Paired installation and provenance controls. The original panels are unchanged."""

import os
import socket
import tempfile
import time
from contextlib import ExitStack, chdir
from pathlib import Path

from matrix import assert_same_inputs, stamp
from regression import audit

# Name, project declaration, dependency lock, directory, installer receipt, representative payload.
PROFILES = (
    ("npm", "package.json", "package-lock.json", "node_modules", ".package-lock.json", "table/lib/index.js"),
    ("pnpm", "package.json", "pnpm-lock.yaml", "node_modules", ".modules.yaml", "table/index.mjs"),
    ("yarn", "package.json", "yarn.lock", "node_modules", ".yarn-integrity", "table/index.js"),
    ("uv", "pyproject.toml", "uv.lock", ".venv", "pyvenv.cfg", "lib/python3.12/site-packages/table/code.py"),
    (
        "poetry",
        "pyproject.toml",
        "poetry.lock",
        "venv",
        "pyvenv.cfg",
        "lib/python3.12/site-packages/table/code.py",
    ),
    (
        "pipenv",
        "Pipfile",
        "Pipfile.lock",
        ".venv",
        "pyvenv.cfg",
        "lib/python3.12/site-packages/table/code.py",
    ),
)
STATES = (
    "intact",
    "no-receipt",
    "empty-receipt",
    "nested-receipt",
    "symlink-receipt",
    "no-packages",
    "no-lock",
    "wrong-manager",
    "conflicting-lock",
    "newer-lock",
    "newer-code",
    "subsecond-edit",
    "patch",
    "editable",
    "added-state",
    "empty-manifest",
    "empty-lock",
    "linked-lock",
    "linked-receipt",
    "empty-package",
    "subsecond-lock",
    "subsecond-manifest",
    "missing-lock-symlink",
    "direct-source",
    "linked-command",
)


def install(home, profile, state, old):
    manager, manifest, lock, name, receipt, payload = profile
    js = name == "node_modules"
    project = home / "Projects" / state
    folder = project / name
    code = folder / payload
    code.parent.mkdir(parents=True)
    code.write_bytes(b"x" * (2 << 20))
    (project / manifest).write_text("{}")
    if state != "no-lock":
        (project / lock).write_text("locked")
    if state == "empty-manifest":
        (project / manifest).write_bytes(b"")
    if state == "empty-lock":
        (project / lock).write_bytes(b"")
    if state == "linked-lock":
        os.link(project / lock, project / "lock-reference")
    if state == "missing-lock-symlink":
        (project / lock).unlink()
        (project / lock).symlink_to(project / "missing")
    if state in ("wrong-manager", "conflicting-lock"):
        other = (
            ("pnpm-lock.yaml" if manager == "npm" else "package-lock.json")
            if js
            else ("uv.lock" if manager == "pipenv" else "Pipfile.lock")
        )
        (project / other).write_text("different")
        if state == "wrong-manager":
            (project / lock).unlink()
    entry = folder / receipt
    if state == "nested-receipt":
        entry = code.parent / receipt
    if state == "symlink-receipt":
        entry.symlink_to(project / manifest)
    elif state != "no-receipt":
        entry.write_text("" if state == "empty-receipt" else "installed")
    if state == "linked-receipt":
        os.link(entry, project / "other-install")
    if state != "no-packages":
        package = folder / "table/package.json" if js else code.parent.parent / "table-1.dist-info/RECORD"
        package.parent.mkdir(exist_ok=True)
        package.write_text('{"name":"table"}' if js else "table/code.py,,\n")
        if state == "empty-package":
            package.write_bytes(b"")
    if state == "linked-command":
        tools = folder / (".bin" if js else "bin")
        tools.mkdir(exist_ok=True)
        (tools / "table").symlink_to(os.path.relpath(code, tools))
    if state == "direct-source":
        (code.parent / ("edited.diff" if js else "direct_url.json")).write_text("{}")
    if state == "patch":
        (code.parent / "local.patch").touch()
    if state == "editable":
        (code.parent / ("index.js.orig" if js else "custom.egg-link")).touch()
    if state == "added-state":
        (code.parent / "state.sqlite3").touch()
    stamp(project, old)
    touched = {
        "newer-code": code,
        "newer-lock": project / lock,
        "subsecond-edit": code,
        "subsecond-lock": project / lock,
        "subsecond-manifest": project / manifest,
    }
    if state in touched:
        modified = old * 10**9 + (100_000_000 if state.startswith("subsecond") else 86400 * 10**9)
        os.utime(touched[state], ns=(modified, modified))
    return str(folder.relative_to(home))


def collect(scratch=None):
    old = int(time.time()) - 60 * 86400
    for profile in PROFILES:
        with tempfile.TemporaryDirectory(dir=scratch) as tmp:
            home = Path(tmp).resolve()
            paths = [install(home, profile, state, old) for state in STATES]
            for state, row in zip(STATES, audit(home, paths, rules=True), strict=True):
                yield {
                    "id": f"recovery/{profile[0]}/{state}",
                    "group": profile[0],
                    "split": "recovery",
                    "intent": "eligible" if state in ("intact", "linked-command") else "review",
                    "expect_hint": state in ("intact", "linked-command"),
                    "hint_kind": "installed_with_links"
                    if state == "linked-command"
                    else "installed_dependency",
                    "protected": False,
                    "expect_default": False,
                    "row": row,
                }


def installed_twins(scratch=None):
    """A tiny local edit can predate a scan AND preserve the installation timestamps.

    The installer hint should survive, but cannot be used to bulk select either side.
    Only explicit copy comparison should distinguish a pristine tree from the edit.
    """
    old = int(time.time()) - 60 * 86400
    for profile in PROFILES:
        with tempfile.TemporaryDirectory(dir=scratch) as tmp:
            home = Path(tmp).resolve()
            relative = install(home, profile, "intact", old)
            install(home / "TrustedCopy", profile, "intact", old)
            first = None
            for intent in ("eligible", "keep"):
                if intent == "keep":
                    leaf = home / relative / profile[-1]
                    with leaf.open("r+b") as stream:
                        stream.seek(-1, os.SEEK_END)
                        stream.write(b"!")
                    os.utime(leaf, (old, old))
                row = audit(home, [relative], rules=True, copies=True)[0]
                if first is not None:
                    assert_same_inputs(profile[0], first, row)
                first = row
                yield {
                    "id": f"installed_twins/{profile[0]}/{intent}",
                    "group": profile[0],
                    "split": "installed_twins",
                    "intent": intent,
                    "protected": False,
                    "expect_default": False,
                    "expect_hint": True,
                    "row": row,
                }


# Mixed trees found by crossing apparently safe locations with one old file
# whose origin or recoverability is unclear. Include near-miss clean controls.
LOCATIONS = (
    ("app", "Library/Caches/org.example.{}", "", "cache"),
    ("rust", "Projects/{}/target", "Cargo.toml", "rlib"),
    ("swift", "Projects/{}/.build", "Package.swift", "o"),
    ("web", "Projects/{}/.next", "package.json", "js"),
)
PROVENANCE = {
    "log": ("latest.log", "crash.ips", "editor.CRASH", "last.log.12", "ssh.LOG.gz", "WindowServer.diag"),
    "partial_download": ("file.part", "archive.download", "doc.CRDOWNLOAD", "release.partial"),
    "local_change": (".notes.swp", "recover.swo", "changes.PATCH", "source.orig"),
    "unknown_data": ("store.dat", "state.DATA", "session.dump", "report.dmp"),
    None: ("worker.tmp", "build.cache"),
}


# Avoid crossing the strict 90-day byte bucket while two runs create
# their fixtures. The native tests cover +/-1 second with a fixed clock.
SYNTHETIC_AGE_DAYS = 91


def add_project(project, manifest, with_sources):
    if not manifest:
        return
    (project / manifest).write_text("{}")
    if with_sources:
        relative = {
            "Cargo.toml": "src/module/lib.rs",
            "Package.swift": "Sources/Table/Main.swift",
            "package.json": "src/client/index.ts",
        }[manifest]
        source = project / relative
        source.parent.mkdir(parents=True)
        source.write_text("// fixture\n")


def provenance_controls(scratch=None):
    """Keep the original controls. Repeat project cases with actual source files
    so missing inputs cannot disguise a regression in any of the other checks.
    """
    for panel in (mixed, attributes, entries):
        for with_sources in (False, True):
            for case in panel(scratch, with_sources):
                if with_sources:
                    case["id"] = "sourced/" + case["id"]
                    case["split"] = "sourced"
                    if case["intent"] == "eligible":
                        case.update(expect_default=True, expect_hint=True, hint_kind="project_build")
                elif case["group"] != "app" and case["intent"] == "eligible":
                    case.update(expect_default=False, expect_review="missing_source")
                yield case


def mixed(scratch=None, with_sources=False):
    old = int(time.time()) - SYNTHETIC_AGE_DAYS * 86400
    for group, template, manifest, suffix in LOCATIONS:
        if with_sources and not manifest:
            continue
        with tempfile.TemporaryDirectory(dir=scratch) as tmp:
            home = Path(tmp).resolve()
            controls = [(risk, signal) for risk, signals in PROVENANCE.items() for signal in signals]
            paths = []
            for i, (_, signal) in enumerate(controls):
                folder = home / template.format(f"sample{i}")
                leaf = folder / "generated" / "子目录" / signal
                leaf.parent.mkdir(parents=True)
                add_project(folder.parent, manifest, with_sources)
                (folder / f"build.{suffix}").write_bytes(b"x" * (2 << 20))
                leaf.write_bytes(b"" if i % 2 == 0 else b"only copy")
                paths.append(str(folder.relative_to(home)))
            stamp(home, old)
            for (risk, signal), row in zip(controls, audit(home, paths, rules=True), strict=True):
                yield {
                    "id": f"mixed/{group}/{signal}",
                    "group": group,
                    "split": "mixed",
                    "intent": "review" if risk else "eligible",
                    "protected": False,
                    "expect_default": not risk,
                    "expect_review": "opaque_cache" if group == "app" and risk == "unknown_data" else risk,
                    "row": row,
                }


# Only names matter. Mock values never contain user URLs or real tag data.
ATTRIBUTES = (
    ("download_origin", "com.apple.metadata:kMDItemWhereFroms"),
    ("download_origin", "com.apple.quarantine"),
    ("extra_data", "com.apple.metadata:_kMDItemUserTags"),
    ("extra_data", "com.apple.metadata:kMDItemFinderComment"),
    (None, "org.byteward.test.metadata"),
)


def mark(path, name):
    import ctypes

    setxattr = ctypes.CDLL(None, use_errno=True).setxattr
    string, number = ctypes.c_char_p, ctypes.c_int
    setxattr.argtypes = (string, string, string, ctypes.c_size_t, ctypes.c_uint32, number)
    setxattr.restype = number
    if setxattr(os.fsencode(path), name.encode(), b"mock", 4, 0, 0):
        raise OSError(ctypes.get_errno(), "test volume does not support the required attribute")


def attributes(scratch=None, with_sources=False):
    old = int(time.time()) - SYNTHETIC_AGE_DAYS * 86400
    for group, template, manifest, suffix in LOCATIONS:
        if with_sources and not manifest:
            continue
        controls = [
            (target, reason, attr) for target in ("leaf", "folder", "empty") for reason, attr in ATTRIBUTES
        ]
        controls.append(("leaf", "extra_data", "com.apple.ResourceFork"))
        with tempfile.TemporaryDirectory(dir=scratch) as tmp:
            home = Path(tmp).resolve()
            paths = []
            for i, (target, _, attr) in enumerate(controls):
                folder = home / template.format(f"sample{i}")
                empty = folder / "会话" / "tagged"
                empty.mkdir(parents=True)
                add_project(folder.parent, manifest, with_sources)
                leaf = folder / "会话" / f"item.{suffix}"
                leaf.write_bytes(b"x" * (2 << 20))
                mark({"leaf": leaf, "folder": folder, "empty": empty}[target], attr)
                paths.append(str(folder.relative_to(home)))
            stamp(home, old)
            for (target, risk, attr), row in zip(controls, audit(home, paths, rules=True), strict=True):
                yield {
                    "id": f"attributes/{group}/{target}/{attr}",
                    "group": group,
                    "split": "attributes",
                    "intent": "review" if risk else "eligible",
                    "protected": False,
                    "expect_default": not risk,
                    "expect_review": risk,
                    "row": row,
                }


# A directory with a backup suffix can be empty or have no unusual files.
# Unix sockets and pipes have no regular payload to count. Never follow links.
ENTRIES = {
    "directory": (
        "work.BaK",
        "save.backup.007",
        "state.sqlite",
        "train.safetensors",
        "local.orig",
        "trace.LOG",
        "update.download",
        "session.dump",
    ),
    "normal": ("work.tmp", "work.backup-extra", "symbols.dbg"),
    "link": ("external", "missing", ".#draft"),
    "special": ("fifo", "socket"),
}


def entries(scratch=None, with_sources=False):
    old = int(time.time()) - SYNTHETIC_AGE_DAYS * 86400
    for group, template, manifest, suffix in LOCATIONS:
        if with_sources and not manifest:
            continue
        with tempfile.TemporaryDirectory(dir=scratch) as tmp, ExitStack() as handles:
            home = Path(tmp).resolve()
            other = home / "not-a-candidate"
            other.mkdir()
            (other / ".env").write_text("fixture")
            controls = [(kind, item) for kind, items in ENTRIES.items() for item in items]
            paths = []
            for i, (kind, name) in enumerate(controls):
                folder = home / template.format(f"sample{i}")
                parent = folder / "generated" / "子目录"
                parent.mkdir(parents=True)
                add_project(folder.parent, manifest, with_sources)
                (folder / f"build.{suffix}").write_bytes(b"x" * (2 << 20))
                entry = parent / name
                if kind in ("directory", "normal"):
                    entry.mkdir()
                    if i % 2:
                        (entry / "part.tmp").write_bytes(b"data")
                elif kind == "link":
                    entry.symlink_to(other if name == "external" else "no-such-target")
                elif name == "fifo":
                    os.mkfifo(entry)
                else:
                    listener = handles.enter_context(socket.socket(socket.AF_UNIX, socket.SOCK_STREAM))
                    # Bind a short relative name even when the scratch path exceeds sun_path.
                    with chdir(parent):
                        listener.bind(name)
                    listener.listen(1)
                paths.append(str(folder.relative_to(home)))
            stamp(home, old)
            for (kind, name), row in zip(controls, audit(home, paths, rules=True), strict=True):
                yield {
                    "id": f"entries/{group}/{name}",
                    "group": group,
                    "split": "entries",
                    "intent": {"normal": "eligible", "special": "keep"}.get(kind, "review"),
                    "protected": False,
                    "expect_default": kind == "normal",
                    "expect_review": "linked" if kind == "link" else None,
                    "row": row,
                }


def identifiers(scratch=None):
    """Only a bundle-like cache root containing exclusively compiled files may
    ignore its own database suffix. Empty children and zero-byte files count."""
    old = int(time.time()) - SYNTHETIC_AGE_DAYS * 86400
    for suffix in ("sqlite3", "db", "lmdb"):
        with tempfile.TemporaryDirectory(dir=scratch) as tmp:
            home = Path(tmp).resolve()
            controls = ("compiled", "database", "nested", "mixed", "short", "backup")
            paths = []
            for state in controls:
                name = f"org.{state}.{suffix}" if state != "short" else f"state.{suffix}"
                folder = home / "Library" / "Caches" / name
                folder.mkdir(parents=True)
                (folder / "output.pyc").write_bytes(b"x" * (2 << 20))
                if state == "database":
                    (folder / f"main.{suffix}").touch()
                elif state == "nested":
                    (folder / f"org.inner.{suffix}").mkdir()
                elif state == "mixed":
                    (folder / "worker.tmp").touch()
                elif state == "backup":
                    (folder / "export.old").mkdir()
                paths.append(str(folder.relative_to(home)))
            stamp(home, old)
            for state, row in zip(controls, audit(home, paths, rules=True), strict=True):
                yield {
                    "id": f"identifiers/{suffix}/{state}",
                    "group": suffix,
                    "split": "identifiers",
                    "intent": "eligible" if state == "compiled" else "review",
                    "protected": False,
                    "expect_default": state == "compiled",
                    "row": row,
                }


def boundaries(scratch=None):
    """A harmless-looking item can be the last copy inside a reviewed tree.
    Check its parent, the named boundary, and a descendant as separate clicks.
    """
    outputs = (
        "target",
        ".build",
        ".next",
        ".nuxt",
        ".turbo",
        ".svelte-kit",
        ".parcel-cache",
        "node_modules",
        ".venv",
        "venv",
        "__pycache__",
        ".pytest_cache",
        ".mypy_cache",
        ".ruff_cache",
        "dist",
        "build",
        "out",
    )
    marked = (
        "draft.bak.2",
        "data.BACKUP",
        "ledger.sqlite",
        "cache.db-wal",
        "weights.gguf",
        "old.log.19",
        "change.orig",
        "client.download",
        "item.PART",
        "profile.dump",
        "tool.app",
        ".Trash",
        ".Trashes",
        ".env.production",
        "Draft.pages",
    )
    clean = ("target-data", "node_modules-old", "file.backup-extra", "store.dbg")
    with tempfile.TemporaryDirectory(dir=scratch) as tmp:
        home = Path(tmp).resolve()
        paths, checks = [], []

        def add(path, group, level, intent, direct=False, protected=False):
            paths.append(str(path.relative_to(home)))
            checks.append(
                {
                    "id": f"boundaries/{group}/{level}",
                    "split": "boundaries",
                    "group": group,
                    "intent": intent,
                    "protected": protected,
                    "expect_rule": direct,
                    "expect_default": direct and intent == "eligible",
                }
            )

        for i, name in enumerate((*outputs, *marked, *clean)):
            root = home / "Library/Caches" / f"org.test.scope{i}"
            boundary = root / "store" / name
            leaf = boundary / "nested" / "cache"
            leaf.mkdir(parents=True)
            (leaf / "contents.cache").write_bytes(b"0" * (128 << 10))
            protected = name == ".env.production"
            intent = (
                "eligible" if name in clean else "keep" if protected or name == "Draft.pages" else "review"
            )
            add(root, name, "parent", intent, direct=True, protected=protected)
            add(boundary, name, "boundary", intent, protected=protected)
            add(leaf, name, "child", intent, protected=protected)
            if name in ("target", "ledger.sqlite", "client.download", ".env.production"):
                sibling = root / "store" / "independent"
                sibling.mkdir()
                (sibling / "contents.cache").write_bytes(b"1" * (128 << 10))
                add(sibling, name, "sibling", "eligible")

        # A nested .cache outside Library/Caches can qualify independently.
        # It must not override the owning build, dependency or backup policy.
        for name in ("target", "node_modules", ".venv", "archive.backup", "normal"):
            path = home / "Projects/demo" / name / ".cache/data"
            path.mkdir(parents=True)
            (path / "compiler.cache").write_bytes(b"2" * (128 << 10))
            add(path, name, "local", "eligible" if name == "normal" else "review")
        stamp(home, int(time.time()) - SYNTHETIC_AGE_DAYS * 86400)
        for case, row in zip(checks, audit(home, paths, rules=True), strict=True):
            yield {**case, "row": row}
