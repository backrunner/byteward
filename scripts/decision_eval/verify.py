"""Exercise the native decision paths and compare models with frozen calibration.

Run after building the release decision_audit example. All generated directories
are disposable. Outputs contain scenario IDs and aggregate results only.
"""

import argparse
import csv
import hashlib
import json
import math
import tempfile
from collections import Counter, defaultdict
from pathlib import Path

import challenge
import compare
import installers
import matrix
import rebuild
import recovery
import regression

DEFAULT_SEED = 20261228
PANEL_SIZES = {
    "development": 400,
    "transfer": 205,
    "rebuild": 62,
    "missing_inputs": 64,
    "build_twins": 10,
    "python_mirrors": 16,
    "twins": 24,
    "recovery": 150,
    "identifiers": 18,
    "sourced": 156,
    "boundaries": 117,
    "installed_twins": 12,
    "mixed": 80,
    "attributes": 64,
    "entries": 64,
}
THRESHOLDS = (0.50, 0.60, 0.65, 0.70, 0.75, 0.80, 0.85, 0.88, 0.90, 0.95)


# These particular generated builds have the same metadata before and
# after a one-byte edit. They remain labelled "keep". This list is used
# only by the regression suite, never by the scanner or local label runs.
EDITED_BUILD_IDS = {f"build_twins/{tool}/keep" for tool in ("rustc", "clang", "swiftc", "python")}


def problems(case):
    """Check each entry point independently, including the intended absence of a rule."""
    row = case["row"]
    rule = row["direct"]
    twin = case["split"] in ("twins", "installed_twins", "build_twins")
    hint = case.get("expect_hint", False)
    build = hint and case.get("hint_kind") == "project_build"
    bulk = row["recommended"] and (not hint or build)
    review = case.get("expect_review")
    positive = case["intent"] == "eligible"
    if len(row["features"]) != 96 or not all(map(math.isfinite, row["features"])):
        yield "invalid features"
    p = row["probs"]
    if len(p) != 4 or not all(0 <= v <= 1 for v in p) or abs(sum(p) - 1) > 1e-5:
        yield "invalid probabilities"
    if row["bytes"] <= 0 or not 0 <= row["score"] <= 1:
        yield "invalid size or score"
    if row["tile"] != {
        "action": row["action"],
        "recommended": row["recommended"],
        "recovery": row["recovery"],
        "bulk": bulk,
    }:
        yield "missing or inconsistent tile"
    if row["bulk_selectable"] != bulk:
        yield "incorrect native bulk eligibility"
    if row["reused"] != rule:
        yield "rules differ with arena"
    if (rule is not None) != case.get("expect_rule", True):
        yield "wrong rule coverage"
    if row["hard_protected"] != case["protected"]:
        yield "wrong credential protection"
    if case["intent"] == "keep" and not twin and row["action"] != "keep":
        yield "keep was weakened"
    if hint:
        if row["recovery"] != case.get("hint_kind", "installed_dependency") or not row["recommended"]:
            yield "lost conditional rebuild or reinstall hint"
    elif review:
        if row["action"] != "review" or row["recovery"] != review or row["score"] != 0:
            yield "missing explanation for manual recovery check"
    elif row["recommended"] != positive:
        yield "missed positive" if positive else "unsafe recommendation"
    if not hint and not positive and (row["score"] != 0 or row["action"] not in ("keep", "review")):
        yield "risk can escape at a lower threshold"
    known_edit = (
        case["split"] == "build_twins"
        and case["intent"] == "keep"
        and build
        and case["id"] in EDITED_BUILD_IDS
    )
    if not positive and row["tile"] and row["tile"]["bulk"] and not known_edit:
        yield "unsafe treemap selection"
    if twin:
        if row["copy_status"] != ("matched" if positive else "different"):
            yield "trusted copy check did not distinguish contents"
    elif row["copy_status"] is not None:
        yield "unexpected content comparison"
    if rule is not None:
        if not rule["same_metadata"] or rule["bytes"] != row["bytes"]:
            yield "different metadata or allocation"
        if rule["recovery"] != row["recovery"]:
            yield "different recovery evidence"
        if hint and rule["tier"] != ("recreate_cost" if build else "review"):
            yield "wrong build or dependency tier"
        if rule["action"] != row["action"] or rule["bulk"] != bulk:
            yield "inconsistent action or bulk selection"
        if rule["recent"] != (case["intent"] == "active"):
            yield "incorrect activity"
        if rule["default"] and not rule["bulk"]:
            yield "default outside bulk"
        if rule["default"] != case["expect_default"]:
            yield "wrong default selection"


def path_metrics(cases):
    eligible = [c for c in cases if c["intent"] == "eligible"]
    manual = [c for c in eligible if not (c["row"]["tile"] or {}).get("bulk")]
    results = {
        "rows": len(cases),
        "eligible": len(eligible),
        "eligible_bytes": sum(c["row"]["bytes"] for c in eligible),
        "credential": sum(c["protected"] for c in cases),
        "manual_eligible": len(manual),
        "manual_eligible_bytes": sum(c["row"]["bytes"] for c in manual),
        "copy_checks": dict(Counter(c["row"]["copy_status"] for c in cases if c["row"]["copy_status"])),
        "build_hints": sum(c["row"]["recovery"] == "project_build" for c in cases),
        "hints": sum(c["row"]["recovery"] in ("installed_dependency", "installed_with_links") for c in cases),
        "rule_matched": sum(c["row"]["direct"] is not None for c in cases),
    }
    for key in ("recommended", "treemap_bulk", "bulk", "default"):
        if key == "treemap_bulk":
            chosen = [c for c in cases if (c["row"]["tile"] or {}).get("bulk")]
        else:
            chosen = [
                c for c in cases if (c["row"] if key == "recommended" else c["row"]["direct"] or {}).get(key)
            ]
        bad = [c for c in chosen if c["intent"] != "eligible"]
        results[key] = {
            "hits": len(chosen) - len(bad),
            "hit_bytes": sum(c["row"]["bytes"] for c in chosen if c["intent"] == "eligible"),
            "unsafe": len(bad),
            "false_bytes": sum(c["row"]["bytes"] for c in bad),
        }
    return results


def selection_risks(detail, builds, strict, failures):
    """Report the unfiltered mistakes and gate their identities, not just counts."""
    expected = EDITED_BUILD_IDS if builds and not strict else set()
    risks = {}
    for key in ("treemap_bulk", "bulk", "default"):
        selected = [r for r in detail if r["intent"] != "eligible" and r[key]]
        risks[key] = sorted(r["id"] for r in selected)
        if risks[key] != sorted(expected):
            failures.append(f"{key}: expected {sorted(expected)} unsafe selections, observed {risks[key]}")
        for row in selected:
            if (
                row["intent"] != "keep"
                or row["recovery"] != "project_build"
                or row["copy_status"] != "different"
            ):
                failures.append(f"{key}: {row['id']} is not a detected build-copy mismatch")
    return risks


def build_tradeoff(cases):
    """Vary only scored project builds. A missing cleaner rule stays absent
    and ordinary cache and dependency selections stay as observed.
    """

    def counts(include_builds, entry):
        chosen = []
        for case in cases:
            row = case["row"]
            result = row["tile"] if entry == "treemap_bulk" else row["direct"]
            if not result:
                continue
            selected = result["default" if entry == "default" else "bulk"]
            if row["recovery"] == "project_build":
                selected = include_builds and row["recommended"]
            if selected:
                chosen.append(case)
        good = [c for c in chosen if c["intent"] == "eligible"]
        return {
            "hits": len(good),
            "hit_bytes": sum(c["size"] for c in good),
            "unsafe": len(chosen) - len(good),
            "false_bytes": sum(c["size"] for c in chosen if c["intent"] != "eligible"),
        }

    return {
        mode: {
            key: counts(mode == "include_by_default" or (mode == "manual_bulk" and key != "default"), key)
            for key in ("treemap_bulk", "bulk", "default")
        }
        for mode in ("individual", "manual_bulk", "include_by_default")
    }


def csv_report(path, records):
    with path.open("w", newline="", encoding="utf-8") as out:
        writer = csv.DictWriter(out, fieldnames=list(records[0]))
        writer.writeheader()
        writer.writerows(records)


def collect(seeds, builds, scratch):
    expected = {
        key: PANEL_SIZES[key]
        for key in (
            "twins",
            "installed_twins",
            "recovery",
            "mixed",
            "attributes",
            "entries",
            "identifiers",
            "sourced",
            "boundaries",
        )
    }
    cases = []
    for panel in ("development", "transfer"):
        expected[panel] = PANEL_SIZES[panel] * len(seeds)
        for seed in seeds:
            cases.extend(matrix.collect(panel, seed, scratch))
    cases.extend(matrix.twins(scratch))
    cases.extend(recovery.collect(scratch))
    cases.extend(recovery.provenance_controls(scratch))
    cases.extend(recovery.identifiers(scratch))
    cases.extend(recovery.boundaries(scratch))
    cases.extend(recovery.installed_twins(scratch))
    if builds:
        for panel in ("rebuild", "missing_inputs", "build_twins", "python_mirrors"):
            expected[panel] = PANEL_SIZES[panel]
        cases.extend(rebuild.collect(scratch))
        cases.extend(rebuild.python_mirrors(scratch))
    if Counter(c["split"] for c in cases) != expected or len({c["id"] for c in cases}) != len(cases):
        raise ValueError("missing or duplicate scenarios")
    for c in cases:
        r = c["row"]
        c.update(x=r["features"], size=r["bytes"], factor=r["factor"])
    return cases


def score_disagreements(panel, threshold):
    """Surface different decisions even if two methods have equal hit counts."""
    cutoff = compare.cutoff32(threshold)
    for row in panel:
        scores = {name: pair[0] for name, pair in row["scores"].items()}
        passed = [name for name, score in scores.items() if score >= cutoff]
        if passed and len(passed) < len(scores):
            # Only fixtures and public packages are passed to this report.
            sample = row.get("id") or f"{row['group']}/{row.get('scenario', row['kind'])}/{row['intent']}"
            yield {
                "id": sample,
                "intent": row["intent"],
                "bytes": row["size"],
                "passed": passed,
                "scores": scores,
            }


def compare_panels(cases, models, output, failures):
    data = compare.trainer.read_reference()
    rows = [r for r in data if r["split"] != "train"]
    rows.extend(compare.package_panels(data))
    rows.extend(challenge.collect())
    rows.extend(cases)
    default, thresholds = compare.evaluate(rows, data, native_only=not models)
    cutoff_default = compare.cutoff32(default)
    panels = defaultdict(list)
    for r in rows:
        panels[r["split"]].append(r)
    table = []
    results = {}
    for split, panel in panels.items():
        summary = {
            "rows": len(panel),
            "groups": len({r["group"] for r in panel}),
            "eligible": sum(r["intent"] == "eligible" for r in panel),
            "eligible_bytes": sum(r["size"] for r in panel if r["intent"] == "eligible"),
            "models": {},
            "score_disagreements": list(score_disagreements(panel, default)),
        }
        for name, chosen in thresholds.items():
            for cutoff in sorted({*THRESHOLDS, default, chosen}):
                metrics = compare.metrics(panel, name, cutoff)
                table.append(
                    {
                        "split": split,
                        "model": name,
                        "threshold": cutoff,
                        "hits": metrics["hits"],
                        "eligible_bytes": metrics["eligible_bytes"],
                        **metrics["errors"],
                        "false_bytes": metrics["false_bytes"],
                    }
                )
            actual = compare.metrics(panel, name, default)
            summary["models"][name] = {
                "default": actual,
                "calibrated": compare.metrics(panel, name, chosen),
                "raw_false": None
                if name == "Policy"
                else sum(r["intent"] != "eligible" and r["scores"][name][1] >= cutoff_default for r in panel),
            }
        results[split] = summary
        native = summary["models"]["TinyDM"]["default"]
        # Equal metadata should still produce equal scores. Selection and
        # the independent copy results are checked separately for each row.
        if split in ("installed_twins", "build_twins"):
            pairs = PANEL_SIZES[split] // 2
            if native["hits"] != pairs or sum(native["errors"].values()) != pairs:
                failures.append(f"{split} lost the matched metadata control")
        elif any(native["errors"].values()):
            failures.append(f"{split} has unsafe recommendations")
        # Guard positive controls as well as errors. Frozen ZIP pairs and
        # two document-heavy installs (cssesc, safer-buffer) already abstain.
        minimum_hits = {
            "calibration": 24,
            "test": 24,
            "holdout": 95,
            "confirmation": 47,
            "source_policy": 48,
            "challenge": 12,
        }
        if native["hits"] < minimum_hits.get(split, 0):
            failures.append(f"{split}: lost a positive control")
        if split == "challenge" and any(
            r["scenario"] == "compiled" and r["scores"]["TinyDM"][0] < cutoff_default for r in panel
        ):
            failures.append("challenge: lost a bytecode positive control")
    csv_report(output / "thresholds.csv", table)
    return {"threshold": default, "calibrated_on_reference": thresholds, "panels": results}


def paired_baseline(path, cases, output):
    """Measure gains and losses on a frozen cohort, even as new scenarios are added."""
    with path.open(encoding="utf-8", newline="") as source:
        reader = csv.DictReader(source)
        keys = ("recommended", "bulk", "default")
        if "treemap_bulk" in (reader.fieldnames or []):
            keys = (*keys, "treemap_bulk")
        prior = list(reader)
    current = {row["id"]: row for row in cases}
    if not prior or len({row["id"] for row in prior}) != len(prior) or len(current) != len(cases):
        raise ValueError("baseline comparison requires nonempty, unique scenario IDs")
    pairs = []
    for before in prior:
        after = current.get(before["id"])
        if not after or before["intent"] != after["intent"] or int(before["bytes"]) != after["bytes"]:
            raise ValueError(f"{before['id']}: missing scenario or changed label or allocation")
        pair = {key: after[key] for key in ("id", "intent", "bytes", "recovery", "copy_status")}
        for key in ("action", *keys):
            if key != "action":
                allowed = ("True", "False", "") if key in ("bulk", "default") else ("True", "False")
                if before[key] not in allowed:
                    raise ValueError(f"{before['id']}: invalid selection in {key}")
            pair[f"before_{key}"] = before[key]
            pair[f"after_{key}"] = after[key]
        pairs.append(pair)
    csv_report(output / "paired.csv", pairs)
    result = {"rows": len(pairs), "eligible": sum(p["intent"] == "eligible" for p in pairs)}
    for stage in ("before", "after"):
        result[stage] = {}
        for key in keys:
            selected = [p for p in pairs if str(p[f"{stage}_{key}"]) == "True"]
            good = [p for p in selected if p["intent"] == "eligible"]
            result[stage][key] = {
                "hits": len(good),
                "hit_bytes": sum(p["bytes"] for p in good),
                "unsafe": len(selected) - len(good),
                "false_bytes": sum(p["bytes"] for p in selected if p["intent"] != "eligible"),
            }
    return result


def compare_runs(path, cases, failures):
    """Compare the same seed and toolchains across architectures or volumes."""
    with path.open(encoding="utf-8", newline="") as source:
        prior = list(csv.DictReader(source))
    indexed = {row["id"]: row for row in prior}
    if len(indexed) != len(prior) or set(indexed) != {r["id"] for r in cases}:
        raise ValueError("comparison requires the same unique scenario IDs")
    largest = 0.0
    for row in cases:
        old = indexed[row["id"]]
        delta = abs(float(old["score"]) - row["score"])
        largest = max(largest, delta)
        if not math.isfinite(delta) or delta > 1e-5:
            failures.append(f"{row['id']}: different score")
        for key in (
            "intent",
            "bytes",
            "action",
            "protected",
            "recommended",
            "bulk",
            "default",
            "recovery",
            "copy_status",
            "treemap_bulk",
        ):
            current = "" if row[key] is None else str(row[key])
            if old[key] != current:
                failures.append(f"{row['id']}: different {key}")
    return {"rows": len(cases), "max_score_difference": largest}


def run(args):
    output = args.output
    output.mkdir(parents=True, exist_ok=True)
    if args.scratch:
        args.scratch.mkdir(parents=True, exist_ok=True)
        tempfile.tempdir = str(args.scratch.resolve())
    if not __debug__:
        raise RuntimeError("run without Python -O so historical regression checks are enabled")
    regression.run(False, output / "historical.csv")
    cases = collect(args.seeds, args.builds, args.scratch)
    failures = []
    summary = compare_panels(cases, args.models, output, failures)
    detail, panels = [], defaultdict(list)
    for c in cases:
        r = c["row"]
        issues = list(problems(c))
        if (c["scores"]["TinyDM"][0] >= compare.cutoff32(summary["threshold"])) != r["recommended"]:
            issues.append("batched replay differs from scanner")
        if issues:
            failures.append(f"{c['id']}: {', '.join(issues)}")
        rule = r["direct"] or {}
        detail.append(
            {
                "id": c["id"],
                "intent": c["intent"],
                "bytes": r["bytes"],
                "action": r["action"],
                "reason": r["reason"],
                "recovery": r["recovery"],
                "copy_status": r["copy_status"],
                "treemap_bulk": (r["tile"] or {}).get("bulk"),
                "score": r["score"],
                "protected": r["hard_protected"],
                "recommended": r["recommended"],
                "bulk": rule.get("bulk"),
                "default": rule.get("default"),
                "same_metadata": rule.get("same_metadata"),
                "expected_default": c.get("expect_default"),
                "unsafe": r["recommended"] and c["intent"] != "eligible",
                "issues": ", ".join(issues),
            }
        )
        panels[c["split"]].append(c)
    if args.installers:
        integration = list(installers.collect(args.scratch))
        if len(integration) != len(installers.MANAGERS) * len(installers.STATES):
            raise ValueError("incomplete installer replay")
        csv_report(output / "installers.csv", integration)
        summary["installers"] = dict(Counter(r["copy_status"] for r in integration))
        print("Offline installers", summary["installers"])
    if args.baseline_cases:
        summary["paired"] = paired_baseline(args.baseline_cases, detail, output)
        print(
            "Frozen cohort defaults", *(summary["paired"][stage]["default"] for stage in ("before", "after"))
        )
    if args.compare_cases:
        summary["comparison"] = compare_runs(args.compare_cases, detail, failures)
        print("Compared with previous cases", summary["comparison"])
    csv_report(output / "cases.csv", detail)
    summary["audit_target"] = regression.AUDIT_TARGET or "host"
    summary["seeds"] = args.seeds
    summary["weights_sha256"] = hashlib.sha256(compare.trainer.OUTPUT.read_bytes()).hexdigest()
    summary["totals"] = path_metrics(cases)
    summary["project_build_scenarios"] = build_tradeoff(cases)
    summary["paths"] = {name: path_metrics(rows) for name, rows in panels.items()}
    summary["groups"] = {
        f"{name}/{group}": path_metrics([c for c in rows if c["group"] == group])
        for name, rows in panels.items()
        for group in sorted({c["group"] for c in rows})
    }
    for name, totals in summary["paths"].items():
        print(name, totals)
    summary["strict_twins"] = args.strict_twins
    risks = selection_risks(detail, args.builds, args.strict_twins, failures)
    summary["unsafe_selections"] = risks
    summary["wrong_defaults"] = risks["default"]
    for key, predicted in summary["project_build_scenarios"]["include_by_default"].items():
        if summary["totals"][key] != predicted:
            failures.append(f"{key}: observed selections differ from the source-backed build policy")
    print(f"Wrong defaults before optional copy verification: {len(risks['default'])}", risks["default"])
    print("All twin panels require exact copy outcomes.")
    summary["failures"] = failures
    (output / "summary.json").write_text(json.dumps(summary, indent=2, ensure_ascii=False) + "\n")
    if failures:
        raise SystemExit("\n".join(failures))
    print(f"Regression gates passed. Results written to {output}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument(
        "--baseline-cases",
        type=Path,
        help="measure a prior cohort with unchanged IDs, labels and allocations",
    )
    parser.add_argument("--compare-cases", type=Path, help="check a cases.csv with the same seeds and panels")
    parser.add_argument("--scratch", type=Path, help="parent for temporary directories on the test volume")
    parser.add_argument("--seeds", type=int, nargs="+", default=[DEFAULT_SEED])
    parser.add_argument(
        "--builds", action="store_true", help="build local C, Swift, Rust, Python and npm fixtures"
    )
    parser.add_argument(
        "--installers", action="store_true", help="also run local npm, pnpm and uv twice offline"
    )
    parser.add_argument("--models", action="store_true", help="also fit and compare the optional classifiers")
    parser.add_argument(
        "--strict-twins",
        action="store_true",
        help="also require zero unsafe selections before optional copy checks",
    )
    run(parser.parse_args())
