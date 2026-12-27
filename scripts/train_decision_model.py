#!/usr/bin/env python3
"""
Trains ByteWard's local TinyDecisionModel (v1):
An ultra-fast hybrid Gradient Boosted Decision Tree (GBDT) + Character-3gram Residual MLP
for classifying filesystem directories & large files into:
  0: ephemeral_cache       (Safe to clean: app caches, temp files, old logs)
  1: reproducible_artifact (Rebuildable: Cargo target/, node_modules/, DerivedData, .venv, .next)
  2: stale_archive         (Review recommended: old .dmg/.pkg installers, stale downloads/archives, huge unused weights)
  3: valuable_data         (Keep: source code repos, user documents, photos/media, configs, credentials)

Outputs compact deterministic weights to crates/byteward-core/models/decision_model_v1.json.
"""

import json
import math
import os
import random
from pathlib import Path

SEED = 20261224
DENSE_DIM = 24
HASH_DIM = 64
INPUT_DIM = DENSE_DIM + HASH_DIM  # 88
HIDDEN_DIM = 24
NUM_CLASSES = 4


def fnv1a_32(data: bytes) -> int:
    h = 2166136261
    for b in data:
        h ^= b
        h = (h * 16777619) & 0xFFFFFFFF
    return h


def extract_hash_ngrams(name: str) -> list[float]:
    vec = [0.0] * HASH_DIM
    lower = name.lower().strip()
    if not lower:
        return vec
    padded = f"^{lower}$".encode("utf-8")
    if len(padded) >= 3:
        for i in range(len(padded) - 2):
            gram = padded[i : i + 3]
            idx = fnv1a_32(gram) % HASH_DIM
            vec[idx] += 1.0
    # Also hash separator-split tokens
    cleaned = lower.replace("-", " ").replace("_", " ").replace(".", " ")
    for tok in cleaned.split():
        if len(tok) >= 2:
            idx = fnv1a_32(b"tok:" + tok.encode("utf-8")) % HASH_DIM
            vec[idx] += 1.25
    norm = math.sqrt(sum(v * v for v in vec))
    if norm > 1e-8:
        vec = [v / norm for v in vec]
    return vec


def generate_dataset(rng: random.Random, n_samples: int = 4800):
    cache_names = [
        "Caches", "cache", ".cache", "ShaderCache", "GPUCache", "Code Cache",
        "org.swift.swiftpm", "Homebrew", "pip", "uv", "_cacache", "com.apple.Safari",
        "GoogleSoftwareUpdate", "Logs", "DiagnosticReports", "CrashReporter",
        "tmp", "temp", ".tmp", "webpack-cache", ".parcel-cache", ".eslintcache",
        "QuickLook", "thumbnails", "BrowserMetrics", "DawnCache", "GrShaderCache",
        "yarn-cache", "go-build", "com.spotify.client", "ArcCache", "SentryCrash",
    ]
    artifact_names = [
        "target", "node_modules", "DerivedData", ".next", ".nuxt", ".turbo",
        ".venv", "venv", "__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache",
        "Pods", ".gradle", "build", "dist", "cmake-build-release", "cmake-build-debug",
        ".svelte-kit", ".angular", "out", "zig-cache", ".zig-cache", "bazel-bin",
        "bazel-out", "obj", "IntermediateBuildFiles.noindex",
    ]
    archive_names = [
        "Chrome_Installer.dmg", "Docker.dmg", "Xcode_16_beta.xip", "VisualStudioCode.zip",
        "old_backup_2024.tar.gz", "dataset_dump.zip", "macos_installer.pkg",
        "iPhone16_Restore.ipsw", "ubuntu-24.04-arm64.iso", "archive_logs_2023.7z",
        "llama-2-7b-q4_0.gguf", "sdxl_old_checkpoint.safetensors", "Downloads_Archive",
        "ZoomInstallerIT.pkg", "Flutter_macos_arm64.zip",
    ]
    valuable_names = [
        "byteward", "src", "Documents", "Desktop", "Pictures", "Movies", "Music",
        "Photos Library.photoslibrary", "Projects", "workspace", "notes", "contracts",
        "Family_2026", "Design_Assets", "ios-app", "backend-api", "research-paper",
        "Keychains", ".ssh", ".gnupg", "Application Support", "Preferences",
        "main.rs", "ContentView.swift", "thesis_final.pdf", "vacation.mov",
        "database_prod.sqlite", "obsidian-vault", "dotfiles", "configs",
    ]

    xs, ys = [], []

    for i in range(n_samples):
        cls = i % NUM_CLASSES
        d = [0.0] * DENSE_DIM

        if cls == 0:  # ephemeral_cache
            name = rng.choice(cache_names)
            if rng.random() < 0.25:
                name = f"{name}_{rng.randint(1, 99)}"
            size_mb = math.exp(rng.uniform(0.5, 8.5))
            files = int(size_mb * rng.uniform(2.0, 120.0)) + 1
            days = rng.uniform(1.0, 320.0)
            d[0] = min(math.log(size_mb + 1.0) / 10.0, 1.5)
            d[1] = min(math.log(files + 1.0) / 12.0, 1.5)
            d[2] = min(math.log1p(files / max(size_mb, 0.1)) / 8.0, 1.5)
            d[3] = min(days / 365.0, 2.0)
            d[4] = rng.uniform(0.1, 0.95) if days > 60 else rng.uniform(0.0, 0.35)
            d[5] = d[4] * rng.uniform(0.2, 0.9)
            d[6] = rng.uniform(0.0, 0.25)
            d[7] = rng.uniform(0.35, 0.98)
            d[8] = rng.uniform(0.0, 0.15)
            d[9] = rng.uniform(0.0, 0.04)
            d[10] = rng.uniform(0.0, 0.03)
            d[11] = rng.uniform(0.0, 0.08)
            d[12] = rng.uniform(0.0, 0.12)
            d[13] = rng.uniform(0.02, 0.65)
            d[14] = rng.uniform(0.1, 0.55)
            d[15] = 1.0 if name.startswith(".") else 0.0
            in_lib_cache = 1.0 if rng.random() < 0.72 else 0.0
            in_logs = 1.0 if (not in_lib_cache and rng.random() < 0.55) else 0.0
            d[16] = in_lib_cache
            d[17] = in_logs
            d[18] = 1.0 if (not in_lib_cache and not in_logs and rng.random() < 0.3) else 0.0
            d[19] = 0.0
            d[20] = 1.0 if rng.random() < 0.12 else 0.0
            d[21] = 0.0
            d[22] = 0.0
            d[23] = 1.0 if name.lower() in {"caches", "cache", ".cache", "logs", "tmp", "temp", ".parcel-cache"} else 0.0

        elif cls == 1:  # reproducible_artifact
            name = rng.choice(artifact_names)
            size_mb = math.exp(rng.uniform(2.5, 9.2))
            files = int(size_mb * rng.uniform(8.0, 220.0)) + 10
            days = rng.uniform(0.5, 400.0)
            d[0] = min(math.log(size_mb + 1.0) / 10.0, 1.5)
            d[1] = min(math.log(files + 1.0) / 12.0, 1.5)
            d[2] = min(math.log1p(files / max(size_mb, 0.1)) / 8.0, 1.5)
            d[3] = min(days / 365.0, 2.0)
            d[4] = rng.uniform(0.25, 1.0) if days > 75 else rng.uniform(0.0, 0.3)
            d[5] = d[4] * rng.uniform(0.3, 0.95)
            is_js_or_py = name in {"node_modules", ".venv", "venv", ".next", ".nuxt", "Pods"}
            d[6] = rng.uniform(0.15, 0.55) if is_js_or_py else rng.uniform(0.55, 0.96)
            d[7] = rng.uniform(0.02, 0.25)
            d[8] = rng.uniform(0.0, 0.1)
            # node_modules / .venv contain .js / .py files inside them! Teach the model that
            # parent_has_manifest + artifact dirname + NO own .git repo means reproducible artifact!
            d[9] = rng.uniform(0.35, 0.78) if is_js_or_py else rng.uniform(0.0, 0.18)
            d[10] = rng.uniform(0.0, 0.08)
            d[11] = rng.uniform(0.0, 0.04)
            d[12] = rng.uniform(0.0, 0.06)
            d[13] = rng.uniform(0.01, 0.35)
            d[14] = rng.uniform(0.25, 0.75)
            d[15] = 1.0 if name.startswith(".") else 0.0
            d[16] = 1.0 if name == "DerivedData" and rng.random() < 0.3 else 0.0
            d[17] = 0.0
            d[18] = 0.0
            d[19] = 0.0
            d[20] = 1.0 if rng.random() < 0.88 else 0.0
            d[21] = 0.0  # Artifact subdirs rarely hold the top-level project manifest
            d[22] = 0.0  # Artifact subdirs do not own .git
            d[23] = 1.0 if rng.random() < 0.92 else 0.0

        elif cls == 2:  # stale_archive
            name = rng.choice(archive_names)
            size_mb = math.exp(rng.uniform(3.5, 9.5))
            files = rng.randint(1, 25)
            days = rng.uniform(45.0, 600.0)
            d[0] = min(math.log(size_mb + 1.0) / 10.0, 1.5)
            d[1] = min(math.log(files + 1.0) / 12.0, 1.5)
            d[2] = min(math.log1p(files / max(size_mb, 0.1)) / 8.0, 1.5)
            d[3] = min(days / 365.0, 2.0)
            d[4] = rng.uniform(0.6, 1.0) if days > 90 else rng.uniform(0.1, 0.5)
            d[5] = rng.uniform(0.5, 1.0) if days > 180 else rng.uniform(0.0, 0.3)
            is_weights = name.endswith(".gguf") or name.endswith(".safetensors")
            d[6] = 0.0
            d[7] = rng.uniform(0.0, 0.15)
            d[8] = 0.05 if is_weights else rng.uniform(0.70, 1.0)
            d[9] = 0.0
            d[10] = rng.uniform(0.0, 0.05)
            d[11] = rng.uniform(0.0, 0.05)
            d[12] = rng.uniform(0.75, 1.0) if is_weights else 0.0
            d[13] = rng.uniform(0.55, 1.0)
            d[14] = rng.uniform(0.0, 0.25)
            d[15] = 0.0
            d[16] = 0.0
            d[17] = 0.0
            d[18] = 1.0 if rng.random() < 0.78 else 0.0
            d[19] = 0.0
            d[20] = 0.0
            d[21] = 0.0
            d[22] = 0.0
            d[23] = 0.0

        else:  # valuable_data
            name = rng.choice(valuable_names)
            size_mb = math.exp(rng.uniform(0.2, 8.8))
            files = rng.randint(1, 15000)
            days = rng.uniform(0.0, 350.0)
            d[0] = min(math.log(size_mb + 1.0) / 10.0, 1.5)
            d[1] = min(math.log(files + 1.0) / 12.0, 1.5)
            d[2] = min(math.log1p(files / max(size_mb, 0.1)) / 8.0, 1.5)
            d[3] = min(days / 365.0, 2.0)
            d[4] = rng.uniform(0.0, 0.7) if days > 90 else 0.0
            d[5] = d[4] * rng.uniform(0.0, 0.7)
            sub_kind = i % 3
            if sub_kind == 0:  # Active code repo
                d[9] = rng.uniform(0.35, 0.95)
                d[10] = rng.uniform(0.02, 0.25)
                d[21] = 1.0 if rng.random() < 0.75 else 0.0
                d[22] = 1.0 if rng.random() < 0.80 else 0.0
            elif sub_kind == 1:  # User documents / media
                d[10] = rng.uniform(0.25, 0.95) if rng.random() < 0.5 else 0.05
                d[11] = rng.uniform(0.35, 0.98) if d[10] < 0.2 else 0.05
                d[19] = 1.0 if rng.random() < 0.80 else 0.0
            else:  # App data / DB / config
                d[12] = rng.uniform(0.2, 0.85)
                d[9] = rng.uniform(0.05, 0.35)
                d[19] = 1.0 if rng.random() < 0.4 else 0.0
            d[13] = rng.uniform(0.05, 0.9)
            d[14] = rng.uniform(0.15, 0.75)
            d[15] = 1.0 if name.startswith(".") else 0.0
            d[16] = 0.0
            d[17] = 0.0
            d[18] = 0.0
            d[20] = 0.0
            d[23] = 0.0

        hvec = extract_hash_ngrams(name)
        xs.append(d + hvec)
        ys.append(cls)

    return xs, ys


def softmax(logits: list[float]) -> list[float]:
    m = max(logits)
    exps = [math.exp(z - m) for z in logits]
    s = sum(exps)
    return [e / s for e in exps]


def train_residual_mlp(xs, ys, rng: random.Random, epochs: int = 45, lr: float = 0.045):
    # Parameters:
    # W_lin: [NUM_CLASSES][INPUT_DIM], b_lin: [NUM_CLASSES]
    # W1: [HIDDEN_DIM][INPUT_DIM], b1: [HIDDEN_DIM]
    # W2: [NUM_CLASSES][HIDDEN_DIM]
    scale1 = math.sqrt(2.0 / INPUT_DIM)
    scale2 = math.sqrt(2.0 / HIDDEN_DIM)
    w_lin = [[rng.uniform(-0.05, 0.05) for _ in range(INPUT_DIM)] for _ in range(NUM_CLASSES)]
    b_lin = [0.0] * NUM_CLASSES
    w1 = [[rng.gauss(0.0, scale1 * 0.5) for _ in range(INPUT_DIM)] for _ in range(HIDDEN_DIM)]
    b1 = [0.0] * HIDDEN_DIM
    w2 = [[rng.gauss(0.0, scale2 * 0.5) for _ in range(HIDDEN_DIM)] for _ in range(NUM_CLASSES)]

    indices = list(range(len(xs)))
    wd = 1e-4

    for ep in range(epochs):
        rng.shuffle(indices)
        cur_lr = lr * (0.5 * (1.0 + math.cos(math.pi * ep / epochs)))
        for idx in indices:
            x = xs[idx]
            y = ys[idx]

            # Forward
            h = [0.0] * HIDDEN_DIM
            for j in range(HIDDEN_DIM):
                s = b1[j]
                row = w1[j]
                for k in range(INPUT_DIM):
                    if x[k] != 0.0:
                        s += row[k] * x[k]
                h[j] = s if s > 0.0 else 0.0

            logits = [0.0] * NUM_CLASSES
            for c in range(NUM_CLASSES):
                s = b_lin[c]
                rlin = w_lin[c]
                for k in range(INPUT_DIM):
                    if x[k] != 0.0:
                        s += rlin[k] * x[k]
                rw2 = w2[c]
                for j in range(HIDDEN_DIM):
                    if h[j] > 0.0:
                        s += rw2[j] * h[j]
                logits[c] = s

            probs = softmax(logits)
            dlogits = [probs[c] - (1.0 if c == y else 0.0) for c in range(NUM_CLASSES)]

            # Backprop into W2, W_lin, b_lin and accumulate dh
            dh = [0.0] * HIDDEN_DIM
            for c in range(NUM_CLASSES):
                g = dlogits[c]
                b_lin[c] -= cur_lr * g
                rw2 = w2[c]
                for j in range(HIDDEN_DIM):
                    dh[j] += rw2[j] * g
                    if h[j] > 0.0:
                        rw2[j] -= cur_lr * (g * h[j] + wd * rw2[j])
                rlin = w_lin[c]
                for k in range(INPUT_DIM):
                    if x[k] != 0.0:
                        rlin[k] -= cur_lr * (g * x[k] + wd * rlin[k])

            for j in range(HIDDEN_DIM):
                if h[j] > 0.0:
                    gj = dh[j]
                    b1[j] -= cur_lr * gj
                    row = w1[j]
                    for k in range(INPUT_DIM):
                        if x[k] != 0.0:
                            row[k] -= cur_lr * (gj * x[k] + wd * row[k])

    return w_lin, b_lin, w1, b1, w2


def mlp_predict_logits(x, w_lin, b_lin, w1, b1, w2):
    h = [0.0] * HIDDEN_DIM
    for j in range(HIDDEN_DIM):
        s = b1[j]
        row = w1[j]
        for k in range(INPUT_DIM):
            if x[k] != 0.0:
                s += row[k] * x[k]
        h[j] = s if s > 0.0 else 0.0

    logits = [0.0] * NUM_CLASSES
    for c in range(NUM_CLASSES):
        s = b_lin[c]
        rlin = w_lin[c]
        for k in range(INPUT_DIM):
            if x[k] != 0.0:
                s += rlin[k] * x[k]
        rw2 = w2[c]
        for j in range(HIDDEN_DIM):
            if h[j] > 0.0:
                s += rw2[j] * h[j]
        logits[c] = s
    return logits


def fit_regression_tree(xs, residuals, sample_indices, depth: int, max_depth: int):
    if depth >= max_depth or len(sample_indices) < 16:
        mean_val = sum(residuals[i] for i in sample_indices) / max(len(sample_indices), 1)
        return {"leaf": round(mean_val, 6)}

    total_sum = sum(residuals[i] for i in sample_indices)
    total_n = len(sample_indices)
    base_score = (total_sum * total_sum) / total_n

    best_gain = 0.0
    best_feat = -1
    best_thresh = 0.0
    best_left = None
    best_right = None

    # Search candidate thresholds over the 24 dense structural features
    for f in range(DENSE_DIM):
        vals = sorted(set(round(xs[i][f], 3) for i in sample_indices))
        if len(vals) <= 1:
            continue
        step = max(1, len(vals) // 10)
        candidates = [vals[k] for k in range(step, len(vals), step)]
        for thr in candidates:
            l_sum = 0.0
            l_cnt = 0
            for i in sample_indices:
                if xs[i][f] <= thr:
                    l_sum += residuals[i]
                    l_cnt += 1
            r_cnt = total_n - l_cnt
            if l_cnt < 8 or r_cnt < 8:
                continue
            r_sum = total_sum - l_sum
            gain = (l_sum * l_sum) / l_cnt + (r_sum * r_sum) / r_cnt - base_score
            if gain > best_gain:
                best_gain = gain
                best_feat = f
                best_thresh = thr

    if best_feat < 0 or best_gain < 1e-4:
        mean_val = total_sum / total_n
        return {"leaf": round(mean_val, 6)}

    best_left = [i for i in sample_indices if xs[i][best_feat] <= best_thresh]
    best_right = [i for i in sample_indices if xs[i][best_feat] > best_thresh]

    return {
        "feature": best_feat,
        "threshold": round(best_thresh, 5),
        "left": fit_regression_tree(xs, residuals, best_left, depth + 1, max_depth),
        "right": fit_regression_tree(xs, residuals, best_right, depth + 1, max_depth),
    }


def eval_tree(tree: dict, x: list[float]) -> float:
    node = tree
    while "leaf" not in node:
        if x[node["feature"]] <= node["threshold"]:
            node = node["left"]
        else:
            node = node["right"]
    return node["leaf"]


def train_gbdt_on_mlp_residuals(xs, ys, base_logits_list, n_rounds: int = 12, lr: float = 0.25):
    n = len(xs)
    curr_logits = [list(l) for l in base_logits_list]
    trees_by_class = [[] for _ in range(NUM_CLASSES)]
    all_idx = list(range(n))

    for _ in range(n_rounds):
        probs_list = [softmax(l) for l in curr_logits]
        for c in range(NUM_CLASSES):
            residuals = [(1.0 if ys[i] == c else 0.0) - probs_list[i][c] for i in range(n)]
            tree = fit_regression_tree(xs, residuals, all_idx, 0, max_depth=3)
            trees_by_class[c].append(tree)
            for i in range(n):
                curr_logits[i][c] += lr * eval_tree(tree, xs[i])

    return trees_by_class, lr


def main():
    rng = random.Random(SEED)
    xs, ys = generate_dataset(rng, n_samples=4800)

    split = int(len(xs) * 0.8)
    train_x, train_y = xs[:split], ys[:split]
    val_x, val_y = xs[split:], ys[split:]

    w_lin, b_lin, w1, b1, w2 = train_residual_mlp(train_x, train_y, rng, epochs=45, lr=0.045)
    train_base = [mlp_predict_logits(x, w_lin, b_lin, w1, b1, w2) for x in train_x]
    trees_by_class, gbdt_lr = train_gbdt_on_mlp_residuals(
        train_x, train_y, train_base, n_rounds=12, lr=0.25
    )

    # Evaluate on held-out validation set
    correct = 0
    false_safe_on_valuable = 0
    valuable_total = 0

    for x, y in zip(val_x, val_y):
        logits = mlp_predict_logits(x, w_lin, b_lin, w1, b1, w2)
        for c in range(NUM_CLASSES):
            for t in trees_by_class[c]:
                logits[c] += gbdt_lr * eval_tree(t, x)
        probs = softmax(logits)
        pred = max(range(NUM_CLASSES), key=lambda c: probs[c])
        if pred == y:
            correct += 1
        if y == 3:
            valuable_total += 1
            if pred == 0:
                false_safe_on_valuable += 1

    acc = correct / len(val_x)
    print(f"[TinyDecisionModel-v1] Held-out validation accuracy: {acc * 100:.2f}% ({correct}/{len(val_x)})")
    print(f"[TinyDecisionModel-v1] False safe-clean on valuable data: {false_safe_on_valuable}/{valuable_total}")

    model_payload = {
        "model_id": "ByteWard-TinyDM-v1",
        "architecture": "Hybrid Residual-MLP (88->24->4) + 48 Gradient Boosted Decision Trees",
        "dense_dim": DENSE_DIM,
        "hash_dim": HASH_DIM,
        "hidden_dim": HIDDEN_DIM,
        "num_classes": NUM_CLASSES,
        "validation_accuracy": round(acc, 5),
        "gbdt_learning_rate": gbdt_lr,
        "class_names": [
            "ephemeral_cache",
            "reproducible_artifact",
            "stale_archive",
            "valuable_data",
        ],
        "w_lin": [[round(v, 5) for v in row] for row in w_lin],
        "b_lin": [round(v, 5) for v in b_lin],
        "w1": [[round(v, 5) for v in row] for row in w1],
        "b1": [round(v, 5) for v in b1],
        "w2": [[round(v, 5) for v in row] for row in w2],
        "gbdt_trees": trees_by_class,
    }

    out_dir = Path(__file__).resolve().parent.parent / "crates" / "byteward-core" / "models"
    out_dir.mkdir(parents=True, exist_ok=True)
    out_path = out_dir / "decision_model_v1.json"
    with open(out_path, "w", encoding="utf-8") as f:
        json.dump(model_payload, f, separators=(",", ":"))

    size_kb = os.path.getsize(out_path) / 1024.0
    print(f"[TinyDecisionModel-v1] Exported compact weights -> {out_path} ({size_kb:.1f} KB)")


if __name__ == "__main__":
    main()
