"""Compare offline classifiers on project-disjoint samples through ByteWard's Rust policy."""

import argparse
import json
import math
import struct
import subprocess
import sys
from collections import Counter
from pathlib import Path

from challenge import MODULES
from challenge import collect as challenge_rows
from reference import PANELS
from regression import AUDIT, audit

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import train_decision_model as trainer

HOLDOUT_PATH = Path(__file__).with_name("holdout.jsonl")
CONFIRMATION_PATH = Path(__file__).with_name("confirmation.jsonl")
SOURCE_POLICY_PATH = Path(__file__).with_name("source_policy.jsonl")


def competitors(train_x, train_y, features):
    # These libraries are used only for development. None ships with the app.
    import numpy as np
    from catboost import CatBoostClassifier
    from lightgbm import LGBMClassifier
    from sklearn.linear_model import LogisticRegression

    xs, ys = np.asarray(train_x), np.asarray(train_y)
    test = np.asarray(features)
    logit = LogisticRegression(max_iter=500, random_state=trainer.SEED)
    cat = CatBoostClassifier(
        depth=4,
        iterations=48,
        learning_rate=0.12,
        verbose=False,
        thread_count=1,
        allow_writing_files=False,
        random_seed=trainer.SEED,
    )
    light = LGBMClassifier(
        random_state=trainer.SEED,
        n_estimators=48,
        num_leaves=8,
        max_depth=3,
        learning_rate=0.10,
        n_jobs=1,
        verbosity=-1,
        deterministic=True,
        force_col_wise=True,
    )
    for model in (logit, cat, light):
        model.fit(xs, ys)
        assert list(model.classes_) == list(range(trainer.NUM_CLASSES))
    return {
        "Logistic": logit.predict_proba(test).tolist(),
        "CatBoost": cat.predict_proba(test, thread_count=1).tolist(),
        "LightGBM": light.booster_.predict(test, num_threads=1).tolist(),
    }


def score(rows, alternatives):
    payload = [
        {
            "x": r["x"],
            "factor": r["factor"],
            "alternatives": [p[i] for p in alternatives.values()],
        }
        for i, r in enumerate(rows)
    ]
    report = json.loads(subprocess.check_output([AUDIT, "--score"], input=json.dumps(payload).encode()))
    weights = json.loads(trainer.OUTPUT.read_text())
    if report["bench"]["model_id"] != weights["model_id"]:
        raise ValueError("rebuild decision_audit to pick up the current embedded model")
    native = [r["native"] for r in report["rows"]]
    max_error = max(
        abs(a - b)
        for r, p in zip(rows, native, strict=True)
        for a, b in zip(trainer.predict(weights, r["x"]), p, strict=True)
    )
    if max_error > 1e-5:
        raise ValueError(f"trainer/native predictions disagree by {max_error}")
    print(f"Trainer vs native max probability difference {max_error:.3g}")
    print(f"Native model microbenchmark {report['bench']['avg_latency_us']:.3f} µs/row")
    for i, row in enumerate(rows):
        row["scores"] = {"Policy": (row["factor"], 1.0)}
        row["predictions"] = {}
        for j, (name, probs) in enumerate({"TinyDM": native, **alternatives}.items()):
            row["scores"][name] = report["rows"][i]["scores"][j]
            row["predictions"][name] = probs[i].index(max(probs[i]))
    return round(report["threshold"], 4)


def cutoff32(value):
    # Native thresholds are f32. In particular, 0.88f32 is a little below
    # Python's 0.88, which must not discard a result exactly on the boundary.
    return struct.unpack("f", struct.pack("f", value))[0]


def metrics(rows, name, threshold):
    cutoff = cutoff32(threshold)
    chosen = [r for r in rows if r["scores"][name][0] >= cutoff]
    return selection_metrics(chosen)


def selection_metrics(chosen):
    good = [r for r in chosen if r["intent"] == "eligible"]
    bad = [r for r in chosen if r["intent"] != "eligible"]
    errors = {label: sum(r["intent"] == label for r in bad) for label in ("keep", "active", "review")}
    return {
        "errors": errors,
        "false_bytes": sum(r["size"] for r in bad),
        "hits": len(good),
        "eligible_bytes": sum(r["size"] for r in good),
    }


def calibrate(rows, name, default):
    # Freeze on calibration data. Require zero unsafe recommendations, then
    # maximize recoverable allocated bytes, then count. Keep default on a tie.
    def objective(threshold):
        result = metrics(rows, name, threshold)
        return (
            not any(result["errors"].values()),
            result["eligible_bytes"],
            result["hits"],
            -abs(threshold - default),
        )

    return max([default, 0.70, 0.75, 0.80, 0.85, 0.90, 0.95, 1.01], key=objective)


def restoration(sample, index):
    """Optional *observed* outcomes, never classifier inputs or training labels."""
    status = sample.get("restore", "unknown")
    seconds = sample.get("restore_seconds")
    if status not in ("verified", "failed", "unknown") or (
        status == "failed" and sample["intent"] == "eligible"
    ):
        raise ValueError(f"invalid restoration label in project {index}")
    if seconds is not None and (
        status != "verified" or type(seconds) not in (int, float) or not 0 <= seconds < math.inf
    ):
        raise ValueError(f"invalid restoration time in project {index}")
    return status, seconds


def local_selection(rows, default):
    """Report native eligibility separately from scores, without paths or features."""
    selected = []
    for row in rows:
        reaches = row["scores"]["TinyDM"][0] >= cutoff32(default)
        eligible = reaches and row["recovery"] in ("none", "project_build")
        if row["reaches"] != reaches or row["bulk"] != eligible:
            raise ValueError("local native eligibility differs from score and recovery evidence")
        if row["bulk"]:
            selected.append(row)
    recovered = [r for r in selected if r["intent"] == "eligible" and r["restore"] == "verified"]
    times = [r["restore_seconds"] for r in recovered if r["restore_seconds"] is not None]
    return {
        "threshold": default,
        "scored_but_manual": sum(r["reaches"] and not r["bulk"] for r in rows),
        "observed_restore": dict(Counter(r["restore"] for r in rows)),
        "native_bulk": selection_metrics(selected),
        "verified_hits": len(recovered),
        "verified_bytes": sum(r["size"] for r in recovered),
        "timed_hits": len(times),
        "max_restore_seconds": max(times, default=None),
    }


def directory(path, index):
    try:
        return path.resolve(strict=True)
    except (OSError, RuntimeError, ValueError):
        raise ValueError(f"unavailable directory in project {index}") from None


def reviewed_rows(manifest):
    """Read explicitly selected projects as an additional, test-only cohort.

    Keep paths and names out of reports. No transfer, no online learning, and
    no parameter or threshold selection based on these rows.
    """
    seen = set()
    roots = set()
    plans = []
    projects = json.loads(manifest.read_text(encoding="utf-8"))
    if not isinstance(projects, list) or not projects:
        raise ValueError("expected at least one labeled project")
    for index, project in enumerate(projects):
        if not isinstance(project, dict) or not isinstance(project.get("root"), str) or not project["root"]:
            raise ValueError(f"expected an explicit root in project {index}")
        root = directory(manifest.parent / project["root"], index)
        if root in roots:
            raise ValueError(f"duplicate project {index}")
        roots.add(root)
        samples = project.get("samples")
        if not root.is_dir() or not isinstance(samples, list) or not samples:
            raise ValueError(f"expected a directory and at least one sample in project {index}")
        paths = []
        outcomes = []
        for sample in samples:
            if not isinstance(sample, dict) or not isinstance(sample.get("path"), str) or not sample["path"]:
                raise ValueError(f"missing relative path in project {index}")
            rel = Path(sample["path"])
            if rel.is_absolute() or ".." in rel.parts:
                raise ValueError(f"expected relative paths in project {index}")
            full = root / rel
            overlapping = any(full.is_relative_to(old) or old.is_relative_to(full) for old in seen)
            if directory(full, index) != full or not full.is_dir() or overlapping:
                raise ValueError(f"invalid, linked or overlapping directory in project {index}")
            if (
                sample.get("intent") not in ("keep", "eligible", "active", "review")
                or sample.get("kind") not in trainer.CLASSES
            ):
                raise ValueError(f"invalid label in project {index}")
            outcomes.append(restoration(sample, index))
            seen.add(full)
            paths.append(str(rel))
        plans.append((root, paths, samples, outcomes))
    # Validate the complete cohort before starting any project scan.
    for index, (root, paths, samples, outcomes) in enumerate(plans):
        try:
            audited = audit(root, paths, disposable=False)
        except (OSError, subprocess.CalledProcessError):
            raise ValueError(f"local audit failed in project {index}") from None
        for label, (status, seconds), row in zip(samples, outcomes, audited, strict=True):
            yield {
                "group": index,
                "split": "local",
                "intent": label["intent"],
                "kind": trainer.CLASSES.index(label["kind"]),
                "reaches": row["recommended"],
                "bulk": row["bulk_selectable"],
                "recovery": row["recovery"],
                "restore": status,
                "restore_seconds": seconds,
                "size": row["bytes"],
                "factor": row["factor"],
                "x": row["features"],
            }


def holdout_rows(reference, path=HOLDOUT_PATH, *, split="holdout"):
    """Reject leakage, missing interventions and accidental duplicated projects."""
    rows = trainer.read_reference(path, partitions=(split,))

    def identity(group):
        ecosystem, name = group.split("/", 1)
        return ecosystem, name.rsplit("-", 1)[0] if ecosystem == "cargo" else name

    seen = {identity(row["group"]) for row in reference}
    seen.update(("python", module) for module in MODULES)
    expected = Counter()
    for ecosystem, packages in PANELS[split].items():
        for name in packages:
            group = f"{ecosystem}/{name}"
            if identity(group) in seen:
                raise ValueError(f"overlap in {split} project {group}")
            seen.add(identity(group))
            states = [
                (3, "keep"),
                (2, "review"),
                (1, "active"),
                (0, "active"),
                (1, "eligible"),
                (0, "eligible"),
            ]
            if ecosystem == "npm":
                states.append((1, "review"))
            expected.update((group, kind, intent) for kind, intent in states)
    if Counter((r["group"], r["kind"], r["intent"]) for r in rows) != expected:
        raise ValueError(f"{split} projects or labels changed")
    return rows


def package_panels(reference):
    rows = holdout_rows(reference)
    for split, path in (("confirmation", CONFIRMATION_PATH), ("source_policy", SOURCE_POLICY_PATH)):
        rows.extend(holdout_rows([*reference, *rows], path, split=split))
    return rows


def evaluate(rows, data, native_only):
    other = {} if native_only else competitors(*trainer.training_data(data), [r["x"] for r in rows])
    default = score(rows, other)
    calibration = [r for r in rows if r["split"] == "calibration"]
    if not calibration:
        raise ValueError("no calibration data")
    thresholds = {name: calibrate(calibration, name, default) for name in rows[0]["scores"]}
    return default, thresholds


def run(native_only, calibration_only, challenge, reviewed):
    data = trainer.read_reference()
    rows = [r for r in data if r["split"] == "calibration" or (not calibration_only and r["split"] == "test")]
    if challenge:
        rows.extend(package_panels(data))
        rows.extend(challenge_rows())
    if reviewed:
        rows.extend(reviewed_rows(reviewed))
    default, thresholds = evaluate(rows, data, native_only)
    for split in ("calibration", "test", "holdout", "confirmation", "source_policy", "challenge", "local"):
        sample = [r for r in rows if r["split"] == split]
        if not sample:
            continue
        eligible = [r for r in sample if r["intent"] == "eligible"]
        print(
            split,
            len({r["group"] for r in sample}),
            "projects,",
            len(sample),
            "rows,",
            len(eligible),
            "eligible,",
            sum(r["size"] for r in eligible),
            "eligible bytes",
        )
        for name, threshold in thresholds.items():
            guarded = metrics(sample, name, threshold)
            at_default = metrics(sample, name, default)
            raw = sum(r["intent"] != "eligible" and r["scores"][name][1] >= cutoff32(default) for r in sample)
            accuracy = sum(r["predictions"].get(name) == r["kind"] for r in sample)
            print(
                name,
                json.dumps(
                    {
                        "kind_correct": accuracy if name != "Policy" else None,
                        "raw_false": raw if name != "Policy" else None,
                        "threshold": threshold,
                        **guarded,
                        **({"default": at_default} if threshold != default else {}),
                    }
                ),
            )
            if (
                name == "TinyDM"
                and split == "challenge"
                and any(
                    r["scenario"] == "compiled" and r["scores"][name][0] < cutoff32(default) for r in sample
                )
            ):
                raise AssertionError("compiler cache positive control failed")
            if name == "TinyDM" and split != "local" and any(at_default["errors"].values()):
                raise AssertionError(f"unsafe default score in {split}")
        if split == "local":
            # Report *all* classifier results first. A reinstall hint can reach
            # the score cutoff without ever becoming a selectable bulk item.
            summary = local_selection(sample, default)
            print("Local native selection", json.dumps(summary))
            if any(summary["native_bulk"]["errors"].values()):
                raise AssertionError("unsafe native bulk eligibility in local review")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--native-only", action="store_true", help="skip optional Python packages")
    parser.add_argument("--calibration-only", action="store_true")
    parser.add_argument(
        "--challenge",
        action="store_true",
        help="add the post-training and post-policy panels, controlled mixtures and paired ZIPs",
    )
    parser.add_argument(
        "--reviewed",
        type=Path,
        help="local labels for a separate evaluation-only cohort",
    )
    args = parser.parse_args()
    if args.calibration_only and (args.challenge or args.reviewed):
        parser.error("use --calibration-only alone")
    run(args.native_only, args.calibration_only, args.challenge, args.reviewed)
