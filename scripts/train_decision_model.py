#!/usr/bin/env python3
"""Build TinyDM-v2 using the standard library. Labels describe kind, not consent."""

import argparse
import json
import math
import random
from pathlib import Path

REFERENCE = Path(__file__).resolve().parent / "decision_eval/reference.jsonl"
SEED = 20261228
DENSE_DIM, HASH_DIM, HIDDEN_DIM, NUM_CLASSES = 32, 64, 24, 4
INPUT_DIM = DENSE_DIM + HASH_DIM
CLASSES = ["ephemeral_cache", "reproducible_artifact", "stale_archive", "valuable_data"]
OUTPUT = Path(__file__).resolve().parents[1] / "crates/byteward-core/models/decision_model_v2.json"


def hash_index(data: bytes) -> int:
    h = 2166136261
    for byte in data:
        h = ((h ^ byte) * 16777619) & 0xFFFFFFFF
    return h % HASH_DIM


def extract_hash_ngrams(name: str) -> list[float]:
    # Match Rust's byte-oriented ASCII folding, token lengths and truncation.
    vec = [0.0] * HASH_DIM
    raw = name.strip().encode()[:124].lower()
    padded = b"^" + raw + b"$"
    for i in range(len(raw)):
        vec[hash_index(padded[i : i + 3])] += 1.0
    for tok in raw.replace(b"-", b" ").replace(b"_", b" ").replace(b".", b" ").split():
        if len(tok) >= 2:
            vec[hash_index(b"tok:" + tok)] += 1.25
    norm = math.sqrt(sum(v * v for v in vec)) or 1.0
    return [v / norm for v in vec]


# Relative byte weights in scanner bucket order, including "other". Each
# generated file contributes to exactly one bucket, and one nested age range.
PROFILES = {
    "cache": (1, 10, 1, 0, 0, 1, 0, 6),
    "log": (0, 20, 0, 0, 0, 0, 0, 1),
    "opaque": (0, 0, 0, 0, 0, 0, 0, 1),
    "compiler": (16, 1, 0, 1, 0, 0, 0, 3),
    "dependencies": (1, 0, 0, 14, 3, 1, 0, 1),
    "source": (0, 0, 0, 15, 2, 1, 0, 1),
    "document": (0, 0, 0, 1, 12, 1, 0, 1),
    "media": (0, 0, 0, 0, 1, 14, 0, 1),
    "archive": (0, 0, 10, 0, 0, 0, 0, 1),
    "database": (0, 1, 0, 0, 0, 0, 14, 1),
}
BUILD_NAMES = (
    "target",
    ".build",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
)
DEP_NAMES = (
    "node_modules",
    ".venv",
    "venv",
    ".next",
    ".nuxt",
    ".turbo",
    ".svelte-kit",
    ".parcel-cache",
)
AMBIGUOUS = ("dist", "build", "out")


def sample(rng, category, validation):
    x = [0.0] * DENSE_DIM
    pick = rng.choice

    def flag(probability):
        return float(rng.random() < probability)

    is_dir = True
    if category == 0:
        name = pick(
            ("com.demo.web", "IndexCache", "ShellLogs", "pip", "uv", "诊断")
            if validation
            else (
                "ShaderCache",
                "GPUCache",
                "Homebrew",
                "go-build",
                "_cacache",
                "Code Cache",
                "tmp",
                "Logs",
                "DiagnosticReports",
                "临时文件",
            )
        )
        profile = pick(("cache", "log", "opaque", "opaque", "compiler", "archive"))
        x[17] = float(profile == "log" and rng.random() < 0.9)
        x[16] = float(not x[17] and rng.random() < 0.88)
        is_dir = rng.random() < 0.9
        if not is_dir:
            name += ".log" if x[17] else ".tmp"
            profile = "log"
    elif category == 1:
        name = pick(BUILD_NAMES + DEP_NAMES)
        profile = (
            pick(("compiler", "compiler", "opaque"))
            if name in BUILD_NAMES
            else pick(("dependencies", "source", "dependencies", "compiler", "opaque"))
        )
        x[20] = x[28] = 1.0
        x[29] = flag(0.72)
        x[19] = flag(0.1)
    elif category == 2:
        name = pick(
            ("未归档", "TestKit", "PhotosBackup", "Containers")
            if validation
            else ("Installers", "old_assets", "Archive", "Checkpoints", "镜像")
        )
        profile = pick(("archive", "archive", "archive", "database"))
        is_dir = rng.random() < 0.48
        if profile == "database":
            x[27] = 1.0
        if not is_dir:
            name += ".gguf" if x[27] else pick((".zip", ".dmg", ".tar", ".pkg"))
        x[18] = flag(0.64)
        x[16] = float(not x[18] and rng.random() < 0.2)
    else:
        name = pick(
            ("Research", "图集", "Geometry", "DevTools", "records", "Uploads")
            if validation
            else (
                "Notes",
                "Studio",
                "Backups",
                "Family_Album",
                "源代码",
                "src",
                "Papers",
                "Layouts",
            )
        )
        case = rng.randrange(9)
        profile = pick(("media", "document", "source", "opaque"))
        x[19] = flag(0.42)
        if case == 0:
            profile = "database"
            x[26] = 1.0
        elif case in (1, 2):
            x[23 + case] = 1.0  # backup or ambiguous OBJ
            profile = pick(("opaque", "cache", "media"))
        elif case in (3, 4):
            name = pick(AMBIGUOUS + BUILD_NAMES + DEP_NAMES)
            x[20] = flag(0.84)
            if case == 4:
                x[22] = 1.0
                x[21] = flag(0.6)
                x[28] = float(x[20] and name not in AMBIGUOUS)
                x[29] = x[28] * flag(0.75)
        elif case == 5:
            x[21] = 1.0
            x[22] = flag(0.75)
            profile = pick(("source", "compiler", "dependencies"))
        elif case == 6:
            profile = pick(("log", "compiler", "dependencies"))
        elif case == 7:
            is_dir = False
            name += ".txt"
            profile = "document"
        if (x[24] or x[25] or x[26] or x[22] or profile in ("document", "media")) and rng.random() < 0.30:
            x[16 + rng.randrange(2)] = 1.0
            x[19] = 0.0
    x[15] = float(name.startswith("."))
    x[23] = float(
        is_dir
        and name.lower()
        in BUILD_NAMES + DEP_NAMES + ("dist", "build", "logs", "tmp", "temp", "cache", ".cache")
    )
    x[30] = float(is_dir and name in AMBIGUOUS)
    x[31] = float(is_dir)

    # Model a collection of files, then replicate each file equally. This keeps
    # file density, largest file, bucket shares, entropy and cutoffs consistent.
    n = pick((1, 2, 4, 8, 16, 32, 64)) if is_dir else 1
    repeats = 1 if not is_dir or category == 2 else pick((1, 1, 2, 8, 32, 128, 512))
    days = pick((rng.uniform(0, 7), rng.uniform(7, 90), rng.uniform(90, 640)))
    base = 2 ** rng.uniform(0, 12 if category == 2 else 8)
    weights = PROFILES[profile]
    kinds = rng.choices(range(8), weights, k=n)
    if x[26] or x[27]:
        kinds[0] = 6
    if x[24] or x[25]:
        kinds[0] = 7
    sizes = [max(1, int(base * rng.lognormvariate(0, 1.1))) for _ in kinds]
    buckets = [0] * 8
    old90 = old180 = 0
    for i, (kind, size) in enumerate(zip(kinds, sizes)):
        buckets[kind] += size
        age = days + (0 if i == 0 else rng.expovariate(1 / 75))
        old90 += size if age > 90 else 0
        old180 += size if age > 180 else 0
    total = sum(sizes)
    files = n * repeats
    mb = total * repeats / 256
    x[:6] = [
        min(math.log1p(mb) / 10, 1.5),
        min(math.log1p(files) / 12, 1.5),
        min(math.log1p(files / max(mb, 0.1)) / 8, 1.5),
        days / 365,
        old90 / total,
        old180 / total,
    ]
    fractions = [b / total for b in buckets]
    x[6:13] = fractions[:7]
    x[13] = max(sizes) / (repeats * total)
    x[14] = -sum(p * math.log(p) for p in fractions if p) / math.log(8)
    return x + extract_hash_ngrams(name)


def generate_dataset(seed=SEED, n_samples=4800, validation=False):
    rng = random.Random(seed)
    ys = [i % NUM_CLASSES for i in range(n_samples)]
    return [sample(rng, y, validation) for y in ys], ys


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
                h[j] = max(0.0, s)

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
        h[j] = max(0.0, s)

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

    # Search candidate thresholds over the dense structural features
    for f in range(DENSE_DIM):
        vals = sorted({round(xs[i][f], 3) for i in sample_indices})
        if len(vals) <= 1:
            continue
        step = max(1, len(vals) // 10)
        candidates = [(vals[k - 1] + vals[k]) / 2 for k in range(step, len(vals), step)]
        for thr in candidates:
            thr = round(thr, 5)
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


def predict(weights, x):
    z = mlp_predict_logits(x, *(weights[k] for k in ("w_lin", "b_lin", "w1", "b1", "w2")))
    for c, trees in enumerate(weights["gbdt_trees"]):
        z[c] += weights["gbdt_learning_rate"] * sum(eval_tree(t, x) for t in trees)
    return softmax(z)


def read_reference(path=REFERENCE, *, partitions=("train", "calibration", "test")):
    """Read frozen samples and prohibit any project from crossing partitions."""
    rows, groups = [], {}
    for line in path.read_text(encoding="utf-8").splitlines():
        row = json.loads(line)
        key = row["group"]
        split = row["split"]
        if split not in partitions or groups.setdefault(key, split) != split:
            raise ValueError(f"invalid partition for project {key}")
        if len(row["x"]) != INPUT_DIM or not all(math.isfinite(v) for v in row["x"]):
            raise ValueError(f"invalid features for project {key}")
        if row["kind"] not in range(NUM_CLASSES) or row["intent"] not in (
            "eligible",
            "active",
            "review",
            "keep",
        ):
            raise ValueError(f"invalid label for project {key}")
        rows.append(row)
    if set(groups.values()) != set(partitions):
        raise ValueError(f"missing project partition in {path.name}")
    return rows


def training_data(rows):
    xs, ys = generate_dataset()
    for r in rows:
        if r["split"] == "train":
            xs.append(r["x"].copy())
            ys.append(r["kind"])
    # Whole-name dropout keeps the model from learning a lookup table for
    # package and app names. Held-out inputs always retain the full name hash.
    rng = random.Random(SEED + 2)
    for x in xs:
        if rng.random() < 0.70:
            x[DENSE_DIM:] = [0.0] * HASH_DIM
    return xs, ys


def train():
    rows = read_reference()
    xs, ys = training_data(rows)
    params = train_residual_mlp(xs, ys, random.Random(SEED), epochs=26, lr=0.035)
    base = [mlp_predict_logits(x, *params) for x in xs]
    trees, lr = train_gbdt_on_mlp_residuals(xs, ys, base)
    weights = {
        "model_id": "ByteWard-TinyDM-v2",
        "training_samples": len(xs),
        "reference_train_projects": len({r["group"] for r in rows if r["split"] == "train"}),
        "architecture": "Residual MLP 96→24→4 + 48 GBDT",
        "dense_dim": DENSE_DIM,
        "hash_dim": HASH_DIM,
        "hidden_dim": HIDDEN_DIM,
        "num_classes": NUM_CLASSES,
        "gbdt_learning_rate": lr,
        "class_names": CLASSES,
        "gbdt_trees": trees,
    }
    for name, values in zip(("w_lin", "b_lin", "w1", "b1", "w2"), params):
        weights[name] = [
            [round(v, 5) for v in row] if isinstance(row, list) else round(row, 5) for row in values
        ]

    # Measure the actual rounded artifact. This is a synthetic classification
    # sanity check, not a measure of whether a directory is safe to remove.
    vx, vy = generate_dataset(SEED + 1, 1200, validation=True)
    confusion = [[0] * NUM_CLASSES for _ in CLASSES]
    for x, y in zip(vx, vy):
        probs = predict(weights, x)
        confusion[y][probs.index(max(probs))] += 1
    weights["validation_accuracy"] = round(sum(r[i] for i, r in enumerate(confusion)) / len(vy), 5)
    weights["validation_source"] = "synthetic"
    weights["validation_samples"] = len(vy)
    print("Synthetic classification accuracy", weights["validation_accuracy"])
    print("Rows = truth, columns = prediction", confusion)
    return weights


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=OUTPUT)
    args = parser.parse_args()
    payload = train()
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(payload, separators=(",", ":")) + "\n", encoding="utf-8")
    print("Wrote", args.output, args.output.stat().st_size, "bytes")
