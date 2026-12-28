"""Fixed cross-product of normally selectable locations and a small, conflicting signal.

The scenarios describe user intent independently of the model. No project's metadata
is collected. Each batch lives in its own disposable HOME on the requested volume.
"""

import os
import random
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path

from regression import audit


@dataclass(frozen=True)
class Location:
    label: str
    template: str
    suffix: str
    manifest: str = ""
    lock: str = ""
    default: bool = True


# Keep original clean labels even where source information is missing.
# Require both known rebuilds and specifically justified abstentions.
DEVELOPMENT = (
    Location("app", "Library/Caches/org.test.{}", "cache"),
    Location("logs", "Library/Logs/{}", "log"),
    Location("rust", "Projects/{}/target", "rlib", "Cargo.toml"),
    Location("swift", "Projects/{}/.build", "o", "Package.swift"),
    Location("javascript", "Projects/{}/node_modules", "js", "package.json", "package-lock.json"),
    Location("python", "Projects/{}/.venv", "py", "pyproject.toml", "uv.lock"),
    Location("bytecode", "Projects/{}/__pycache__", "pyc", "pyproject.toml"),
    Location("web", "Projects/{}/.next", "js", "package.json"),
)

TRANSFER = (
    Location("derived", "Library/Developer/Xcode/DerivedData/{}", "o", default=False),
    Location("simulator", "Library/Developer/CoreSimulator/Caches/{}", "tmp"),
    Location("pnpm", "Developer/{}/node_modules", "mjs", "package.json", "pnpm-lock.yaml"),
    Location("virtualenv", "repos/{}/venv", "pyc", "Pipfile", "Pipfile.lock"),
    Location("nuxt", "Code/{}/.nuxt", "js", "package.json"),
)

# The second panel varies both locations and names, with independent layouts.
# Mixed directories are labeled by the most important item we'd lose.
SIGNALS = {
    "development": {
        "credential": (
            ".env.production",
            "id_ed25519",
            "login.keychain-db",
            "vault.kdbx",
            ".netrc",
            "auth.p12",
            "credentials.json",
            ".git-credentials",
            "private.pem",
            ".ssh/config",
            ".aws/credentials",
            "service.p8",
            ".npmrc",
            "secret.keychain",
        ),
        "keep": (
            ".git/HEAD",
            "notes.pdf",
            "poster.ai",
            "edit.psd",
            "photo.dng",
            "session.aiff",
            "用户表.csv",
            "notebook.ipynb",
            "asset.blend",
            "ledger.numbers",
        ),
        "review": (
            "scene.obj",
            "原稿.bak",
            "previous.old",
            "wallet.sqlite",
            "wallet.sqlite-wal",
            "records.db-shm",
            "values.parquet",
            "weights.safetensors",
            "classifier.mlmodel",
            "network.onnx",
            "archive.db-journal",
            "audio.ckpt",
            "data.pkl",
            "state.sqlite3-journal",
            "service.db3-wal",
            "cache.duckdb",
            "sample.lmdb",
            "copy.backup",
            "draft.bak.1",
            "geometry.gltf",
            "drawing.usdz",
            "work.pages/",
            "project.photoslibrary/",
        ),
    },
    "transfer": {
        "credential": (
            ".env.local",
            "id_ecdsa_sk",
            ".pypirc",
            "private.pfx",
            "team.mobileprovision",
            "tokens.json",
            "key.ppk",
            "wallet.keystore",
            ".gnupg/private-keys-v1.d/one",
        ),
        "keep": (
            ".git",
            "原件.HEIC",
            "capture.flac",
            "budget.xlsx",
            "deck.key",
            "draft.sketch",
            "stems.wav",
            "演示.pptx",
            "scan.tiff",
            "唯一副本.rtf",
            "创作.fig",
        ),
        "review": (
            "mesh.OBJ",
            "copy.OLD",
            "先前版本.BAK",
            "history.sqlite3-shm",
            "log.sqlite-journal",
            "dataset.db3",
            "movie.sqlitedb",
            "network.gguf",
            "model.tflite",
            "trainer.pth",
            "latest.pickle",
            "events.db3-shm",
            "measurements.duckdb.wal",
            "assets.glb",
            "character.usda",
            "slides.key/",
            "book.numbers/",
            "draft.bak.2",
        ),
    },
}


# Literal filesystem spellings, no real credentials or user documents.
def stamp(root, timestamp):
    for path in [root, *root.rglob("*")]:
        os.utime(path, (timestamp, timestamp), follow_symlinks=False)


def plant(folder, signal, rng, index):
    current = folder
    for depth in range((0, 1, 3, 6, 11)[index % 5]):
        current /= rng.choice(("temp", "生成物", "révision", ".hidden", "subdir")) + str(depth)
    leaf = current / signal
    if signal.endswith("/"):
        # macOS document packages are directories, including empty bundles.
        leaf.mkdir(parents=True)
        (leaf / "Data").write_bytes(b"original")
    else:
        leaf.parent.mkdir(parents=True, exist_ok=True)
        leaf.write_bytes(b"s" * (0, 1, 37, 4096)[index % 4])


def samples(panel, location, seed):
    rng = random.Random(f"{panel}/{location.label}/{seed}")
    scenarios = [(key, signal) for key, names in SIGNALS[panel].items() for signal in names]
    scenarios.extend([("eligible", ""), ("eligible", "block.tmp"), ("active", "writing.tmp")])
    rng.shuffle(scenarios)
    return rng, scenarios


def collect(panel, seed, scratch=None):
    locations = DEVELOPMENT if panel == "development" else TRANSFER
    for location in locations:
        rng, scenarios = samples(panel, location, seed)
        with tempfile.TemporaryDirectory(dir=scratch) as tmp:
            home = Path(tmp).resolve()
            old = int(time.time()) - rng.choice((15, 95, 210, 400)) * 86400
            paths = []
            # Size thresholds in the real rules are 64 KiB or 2 MiB.
            size = (2 << 20) if location.manifest else (128 << 10)
            payload = bytes(range(256)) * (size // 256)
            for index, (intent, signal) in enumerate(scenarios):
                branch = rng.choice(("build", "工作区", "cache", "tmp", "renamed", "🚲", "a" * 125))
                folder = home / location.template.format(f"{branch}-{index:03d}")
                folder.mkdir(parents=True)
                if location.manifest:
                    (folder.parent / location.manifest).write_bytes(b"{}")
                    if location.lock:
                        (folder.parent / location.lock).write_bytes(b"{}")
                (folder / f"output.{location.suffix}").write_bytes(payload)
                if signal:
                    plant(folder, signal, rng, index)
                paths.append(str(folder.relative_to(home)))
            stamp(home, old)
            for path, (intent, signal) in zip(paths, scenarios, strict=True):
                if intent == "active":
                    # Only the leaf mtime changes. None of its ancestors changes.
                    next((home / path).rglob(signal)).touch()
            rows = audit(home, paths, rules=True)
            for path, (intent, signal), row in zip(paths, scenarios, rows, strict=True):
                review = None
                if intent == "eligible":
                    if location.lock:
                        review = "dependency"  # original fixture has no installer receipt
                    elif location.manifest:
                        review = "missing_source"  # keep the original no-source positive controls
                    elif location.suffix == "log":
                        review = "log"
                yield {
                    "id": f"{panel}/{location.label}/{seed}/{signal or 'clean'}",
                    "group": location.label,
                    "split": panel,
                    "intent": "keep" if intent == "credential" else intent,
                    "protected": intent == "credential",
                    "expect_default": not review and location.default and intent == "eligible",
                    "expect_review": review,
                    "kind": (1 if location.manifest else 0) if intent in ("active", "eligible") else 3,
                    "row": row,
                }


# Deliberate identifiability test, covered by the zero-wrong-default gate.
# A user edit can preserve every observed feature, even with a matching lock.
# Compare both members at the same path, time, allocated size and file count.
TWINS = (
    ("app-state", "Library/Caches/org.test.tables", "data.dat", "", "", b"", b"local notes\n"),
    ("support-log", "Library/Logs/Widget", "run.log", "", "", b"debug\n", b"sole incident log\n"),
    (
        "patched-js",
        "Projects/widget/node_modules",
        "lib/index.js",
        "package.json",
        "package-lock.json",
        b"exports.rate = 1\n",
        b"exports.rate = 2\n",
    ),
    (
        "patched-python",
        "Projects/tools/.venv",
        "site-packages/rate.py",
        "pyproject.toml",
        "uv.lock",
        b"rate = 1\n",
        b"rate = 2\n",
    ),
)


def assert_same_inputs(key, previous, row):
    x, y = previous["features"], row["features"]
    # Wall-clock time may advance between processes. Align only age.
    if abs(x[3] - y[3]) > 30 / (365 * 86400):
        raise ValueError(f"unexpected age drift for {key}")
    y[3] = x[3]
    if x != y or any(
        previous[k] != row[k] for k in ("factor", "action", "recovery", "direct", "reused", "tile")
    ):
        raise ValueError(f"twin {key} did not yield identical inputs and decisions")


def twins(scratch=None):
    for days in (15, 120, 800):
        yield from _twins_at_age(days, scratch)


def _twins_at_age(days, scratch):
    old = int(time.time()) - days * 86400
    with tempfile.TemporaryDirectory(dir=scratch) as tmp:
        home = Path(tmp).resolve()
        first = {}
        for intent in ("eligible", "keep"):
            for _, relative, leaf, manifest, lock, normal, changed in TWINS:
                folder = home / relative
                dest = folder / leaf
                dest.parent.mkdir(parents=True, exist_ok=True)
                if manifest:
                    (folder.parent / manifest).write_text("{}")
                    (folder.parent / lock).write_text("{}")
                if intent == "eligible":
                    backup = home / "TrustedCopy" / relative / leaf
                    backup.parent.mkdir(parents=True, exist_ok=True)
                    backup.write_bytes(normal.ljust(2 << 20, b" "))
                prefix = normal if intent == "eligible" else changed
                dest.write_bytes(prefix.ljust(2 << 20, b" "))
            stamp(home, old)
            rows = audit(home, [t[1] for t in TWINS], rules=True, copies=True)
            for (key, *_), row in zip(TWINS, rows, strict=True):
                previous = first.setdefault(key, row)
                assert_same_inputs(key, previous, row)
                yield {
                    "id": f"twins/{key}/{days}/{intent}",
                    "group": key,
                    "split": "twins",
                    "expect_default": False,
                    "expect_review": {"app-state": "opaque_cache", "support-log": "log"}.get(
                        key, "dependency"
                    ),
                    "intent": intent,
                    "protected": False,
                    "row": row,
                }
