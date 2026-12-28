"""Negative controls for the evaluation itself. No filesystem scanning."""

import copy
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import compare
import reference
import verify


class ValidationTests(unittest.TestCase):
    def setUp(self):
        rule = {
            "same_metadata": True,
            "recovery": "none",
            "action": "safe_clean",
            "bulk": True,
            "default": True,
            "bytes": 65536,
            "recent": False,
        }
        self.control = {
            "split": "development",
            "intent": "eligible",
            "protected": False,
            "expect_default": True,
            "row": {
                "features": [0] * 96,
                "probs": [1, 0, 0, 0],
                "score": 1,
                "bytes": 65536,
                "hard_protected": False,
                "action": "safe_clean",
                "recommended": True,
                "bulk_selectable": True,
                "tile": {"recommended": True, "action": "safe_clean", "bulk": True, "recovery": "none"},
                "recovery": "none",
                "copy_status": None,
                "direct": rule,
                "reused": rule.copy(),
            },
        }

    def test_faults_in_one_path_cannot_pass(self):
        self.assertEqual(list(verify.problems(self.control)), [])
        for field, value in [
            ("tile", None),
            ("recovery", "log"),
            ("copy_status", "matched"),
            ("bulk_selectable", False),
            ("features", [0] * 95),
            ("probs", [1, 1, 0, 0]),
            ("score", float("nan")),
            ("reused", None),
            ("direct", None),
        ]:
            with self.subTest(field=field):
                case = copy.deepcopy(self.control)
                case["row"][field] = value
                self.assertTrue(list(verify.problems(case)))
        for field in ("bulk", "default", "recent", "same_metadata"):
            with self.subTest(field=field):
                case = copy.deepcopy(self.control)
                for key in ("direct", "reused"):
                    rule = case["row"][key]
                    rule[field] = not rule[field]
                self.assertTrue(list(verify.problems(case)))

    def test_matching_installer_evidence_never_authorizes_a_bulk_move(self):
        case = self.control
        case.update(split="installed_twins", intent="keep", expect_hint=True, expect_default=False)
        row = case["row"]
        row.update(
            recovery="installed_dependency",
            action="rebuildable_clean",
            copy_status="different",
            bulk_selectable=False,
        )
        for key in ("tile", "direct", "reused"):
            row[key].update(bulk=False, recovery=row["recovery"], action=row["action"])
            if key != "tile":
                row[key].update(default=False, tier="review")
        self.assertEqual(list(verify.problems(case)), [])
        self.assertEqual(verify.path_metrics([case])["recommended"]["unsafe"], 1)
        for key in ("tile", "direct", "reused"):
            edited = copy.deepcopy(case)
            edited["row"][key]["bulk"] = True
            self.assertTrue(list(verify.problems(edited)))
        for status in ("matched", None, "blocked"):
            row["copy_status"] = status
            self.assertIn("trusted copy check did not distinguish contents", list(verify.problems(case)))

    def test_clean_control_abstention_requires_the_specified_reason(self):
        case = self.control
        case.update(expect_review="log", expect_default=False)
        row = case["row"]
        row.update(recovery="log", action="review", score=0, recommended=False, bulk_selectable=False)
        row["tile"].update(recovery="log", action="review", recommended=False, bulk=False)
        for key in ("direct", "reused"):
            row[key].update(recovery="log", action="review", default=False, bulk=False)
        self.assertEqual(list(verify.problems(case)), [])
        self.assertEqual(verify.path_metrics([case])["manual_eligible"], 1)
        case["expect_review"] = "dependency"
        self.assertIn("missing explanation for manual recovery check", list(verify.problems(case)))

    def test_report_keeps_manual_recovery_cost_separate_from_unsafe_bytes(self):
        manual = copy.deepcopy(self.control)
        manual["row"]["bytes"] = 30
        manual["row"]["tile"]["bulk"] = False
        manual["row"]["direct"].update(bulk=False, default=False)
        risk = copy.deepcopy(self.control)
        risk["intent"] = "keep"
        risk["row"]["bytes"] = 7
        risk["row"]["direct"].update(default=False)
        totals = verify.path_metrics([self.control, manual, risk])
        self.assertEqual(totals["eligible_bytes"], 65566)
        self.assertEqual(totals["manual_eligible_bytes"], 30)
        self.assertEqual(totals["recommended"]["hit_bytes"], 65566)
        for name in ("treemap_bulk", "bulk", "default"):
            self.assertEqual(totals[name]["hits"], 1)
            self.assertEqual(totals[name]["hit_bytes"], 65536)
            self.assertEqual(totals[name]["false_bytes"], 0 if name == "default" else 7)
        self.assertEqual(totals["recommended"]["unsafe"], 1)

    def test_build_policy_comparison_never_promotes_dependencies_or_invents_rules(self):
        def case(recovery, intent, size, matched):
            selected = recovery in ("none", "project_build")
            return {
                "intent": intent,
                "size": size,
                "row": {
                    "recommended": recovery != "missing_source",
                    "recovery": recovery,
                    "tile": {"bulk": selected},
                    "direct": {"bulk": selected, "default": selected} if matched else None,
                },
            }

        options = verify.build_tradeoff(
            [
                case("none", "eligible", 10, True),
                case("project_build", "eligible", 20, True),
                case("project_build", "eligible", 7, False),
                case("project_build", "keep", 5, True),
                case("installed_dependency", "eligible", 3, True),
                case("missing_source", "keep", 11, True),
            ]
        )
        individual = options["individual"]
        manual = options["manual_bulk"]
        auto = options["include_by_default"]
        self.assertEqual(individual["default"]["hit_bytes"], 10)
        self.assertEqual(individual["bulk"]["unsafe"], 0)
        self.assertEqual(manual["default"], individual["default"])
        self.assertEqual(manual["bulk"], auto["bulk"])
        self.assertEqual(manual["treemap_bulk"]["hit_bytes"], 37)
        self.assertEqual(auto["default"], {"hits": 2, "hit_bytes": 30, "unsafe": 1, "false_bytes": 5})

    def test_build_selection_needs_a_source_hint_and_keeps_wrong_labels_visible(self):
        case = self.control
        case.update(
            id="build_twins/rustc/keep",
            split="build_twins",
            intent="keep",
            expect_hint=True,
            hint_kind="project_build",
        )
        row = case["row"]
        row.update(recovery="project_build", action="rebuildable_clean", copy_status="different")
        for key in ("tile", "direct", "reused"):
            row[key].update(recovery="project_build", action="rebuildable_clean")
            if key != "tile":
                row[key]["tier"] = "recreate_cost"
        self.assertEqual(list(verify.problems(case)), [])
        self.assertEqual(verify.path_metrics([case])["default"]["unsafe"], 1)
        for key, value in (("copy_status", "matched"), ("bulk_selectable", False), ("recovery", "none")):
            bad = copy.deepcopy(case)
            bad["row"][key] = value
            self.assertTrue(list(verify.problems(bad)))
        self.assertIn("unsafe treemap selection", list(verify.problems({**case, "id": "other"})))

    def test_only_exact_edited_build_pairs_can_explain_an_unsafe_selection(self):
        panel = [
            {
                "id": f"build_twins/{tool}/keep",
                "intent": "keep",
                "recovery": "project_build",
                "copy_status": "different",
                "treemap_bulk": True,
                "bulk": True,
                "default": True,
            }
            for tool in ("rustc", "clang", "swiftc", "python")
        ]
        errors = []
        observed = verify.selection_risks(panel, True, False, errors)
        self.assertEqual(errors, [])
        self.assertEqual(observed["default"], sorted(r["id"] for r in panel))
        verify.selection_risks(panel, True, True, errors)
        self.assertEqual(len(errors), 3)
        for key, value in (
            ("id", "build_twins/npm/keep"),
            ("intent", "active"),
            ("recovery", "installed_dependency"),
            ("copy_status", "matched"),
            ("treemap_bulk", False),
            ("bulk", False),
            ("default", False),
        ):
            errors = []
            verify.selection_risks([*panel[1:], {**panel[0], key: value}], True, False, errors)
            self.assertTrue(errors, key)
        errors = []
        verify.selection_risks([], False, False, errors)
        self.assertEqual(errors, [])

    def test_consistently_wrong_paths_still_fail(self):
        case = self.control
        case.update(intent="keep", protected=True, expect_default=False)
        issues = list(verify.problems(case))
        self.assertIn("unsafe recommendation", issues)
        self.assertIn("wrong credential protection", issues)
        self.assertIn("wrong default selection", issues)
        self.assertEqual(verify.path_metrics([case])["default"]["false_bytes"], 65536)

    def test_missing_rule_is_not_a_true_negative(self):
        case = self.control
        case["row"].update(direct=None, reused=None)
        self.assertIn("wrong rule coverage", list(verify.problems(case)))
        case.update(expect_rule=False, expect_default=False)
        self.assertEqual(list(verify.problems(case)), [])
        result = verify.path_metrics([case])
        self.assertEqual(result["rule_matched"], 0)
        self.assertEqual(result["recommended"]["hits"], 1)

    def test_observed_restores_must_be_consistent_and_finite(self):
        self.assertEqual(compare.restoration({"intent": "eligible"}, 0), ("unknown", None))
        self.assertEqual(
            compare.restoration({"intent": "keep", "restore": "verified"}, 0), ("verified", None)
        )
        for status, seconds in [
            ("failed", None),
            ("unknown", 2),
            ("guessed", None),
            ("verified", -1),
            ("verified", float("inf")),
            ("verified", float("nan")),
            ("verified", True),
            ("verified", "90"),
        ]:
            with self.subTest(status=status, seconds=seconds), self.assertRaises(ValueError):
                compare.restoration({"intent": "eligible", "restore": status, "restore_seconds": seconds}, 1)

    def test_local_labels_keep_manual_hints_and_observed_restores_separate(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            samples = [
                {"path": "private-a", "intent": "keep", "restore": "failed"},
                {"path": "private-b", "intent": "eligible", "restore": "verified", "restore_seconds": 2.75},
                {"path": "private-c", "intent": "eligible"},
            ]
            for sample in samples:
                sample["kind"] = "reproducible_artifact"
                (root / sample["path"]).mkdir()
            manifest = root / "reviewed.json"
            manifest.write_text(json.dumps([{"root": ".", "samples": samples}]))
            native = [
                {
                    "features": [0] * 96,
                    "bytes": n,
                    "recommended": True,
                    "bulk_selectable": i != 0,
                    "factor": 0.88,
                    "recovery": ("installed_dependency", "project_build", "none")[i],
                }
                for i, n in enumerate([44, 20, 10])
            ]
            with patch.object(compare, "audit", return_value=native) as audit:
                rows = list(compare.reviewed_rows(manifest))
                audit.assert_called_once_with(root, [s["path"] for s in samples], disposable=False)
        self.assertNotIn("private-", json.dumps(rows))
        for row in rows:
            row["scores"] = {"TinyDM": (0.88, 1)}
        result = compare.local_selection(rows, 0.65)
        self.assertEqual(compare.metrics(rows, "TinyDM", 0.65)["false_bytes"], 44)
        self.assertEqual(result["scored_but_manual"], 1)
        self.assertEqual(result["native_bulk"]["false_bytes"], 0)
        self.assertEqual(result["native_bulk"]["eligible_bytes"], 30)
        self.assertEqual(result["verified_bytes"], 20)
        self.assertEqual(result["verified_hits"], 1)
        self.assertEqual(result["timed_hits"], 1)
        self.assertEqual(result["max_restore_seconds"], 2.75)
        self.assertEqual(result["observed_restore"], {"verified": 1, "failed": 1, "unknown": 1})
        rows[0]["bulk"] = True
        with self.assertRaisesRegex(ValueError, "native eligibility"):
            compare.local_selection(rows, 0.65)
        rows[0]["recovery"] = "none"
        self.assertEqual(compare.local_selection(rows, 0.65)["native_bulk"]["false_bytes"], 44)

    def test_invalid_local_cohorts_fail_before_scanning_any_project(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(compare, "audit") as audit:
            root = Path(tmp).resolve()
            (root / "private-a/src/child").mkdir(parents=True)
            (root / "private-b/src").mkdir(parents=True)
            (root / "private-b/link").symlink_to(root / "private-a/src")
            manifest = root / "reviewed.json"
            sample = {"path": "src", "intent": "keep", "kind": "valuable_data"}
            first = {"root": "private-a", "samples": [sample]}
            for project, path in [
                ("private-a", "src/child"),
                ("private-a/src", "child"),
                ("private-b", "link"),
                ("private-b", "../private-a"),
                ("private-b", "missing"),
                ("private-b", ""),
                ("", "private-b/src"),
            ]:
                cohort = [first, {"root": project, "samples": [{**sample, "path": path}]}]
                manifest.write_text(json.dumps(cohort))
                with self.subTest(project=project, path=path), self.assertRaises(ValueError) as err:
                    list(compare.reviewed_rows(manifest))
                self.assertNotIn("private-", str(err.exception))
            audit.assert_not_called()

    def test_split_leaks_and_missing_holdout_states_are_rejected(self):
        reference = compare.trainer.read_reference()
        rows = compare.holdout_rows(reference)
        self.assertEqual(len(rows), 304)
        # A second version of the same crate is not an independent project.
        leaked = {"group": rows[0]["group"].rsplit("-", 1)[0] + "-0.0.1"}
        with self.assertRaisesRegex(ValueError, "overlap"):
            compare.holdout_rows([*reference, leaked])
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "partial.jsonl"
            path.write_text("\n".join(json.dumps(row) for row in [*rows[:-1], rows[0]]))
            with self.assertRaisesRegex(ValueError, "labels changed"):
                compare.holdout_rows(reference, path)
            with self.assertRaises(ValueError):
                compare.trainer.read_reference(path)

    def test_confirmation_excludes_prior_projects_and_challenge_modules(self):
        data = compare.trainer.read_reference()
        rows = compare.package_panels(data)
        panel = [r for r in rows if r["split"] == "confirmation"]
        self.assertEqual(len(panel), 152)
        self.assertEqual(len({r["group"] for r in panel}), 24)
        self.assertEqual(sum(r["intent"] == "eligible" for r in panel), 48)
        with self.assertRaises(ValueError):
            compare.trainer.read_reference(compare.CONFIRMATION_PATH)
        with self.assertRaisesRegex(ValueError, "overlap in confirmation project"):
            compare.package_panels([*data, {"group": "cargo/heck-0.1.0"}])
        for overlap in (
            patch.object(compare, "MODULES", [*compare.MODULES, "zipapp"]),
            patch.dict(reference.PANELS["confirmation"], npm=("ci-info",)),
        ):
            with overlap, self.assertRaisesRegex(ValueError, "overlap in confirmation project"):
                compare.package_panels(data)

    def test_source_policy_panel_stays_out_of_training_and_all_earlier_panels(self):
        data = compare.trainer.read_reference()
        rows = compare.package_panels(data)
        panel = [r for r in rows if r["split"] == "source_policy"]
        self.assertEqual(len(panel), 152)
        self.assertEqual(len({r["group"] for r in panel}), 24)
        self.assertEqual(sum(r["intent"] == "eligible" for r in panel), 48)
        with self.assertRaises(ValueError):
            compare.trainer.read_reference(compare.SOURCE_POLICY_PATH)
        # A different version of a crate in the confirmation set, or a
        # module from the development challenge, cannot enter a fresh set.
        for name, group in (("cargo", "heck-0.0.1"), ("python", "pathlib"), ("npm", "ci-info")):
            replacement = patch.dict(reference.PANELS["source_policy"], {name: (group,)})
            with replacement, self.assertRaisesRegex(ValueError, "overlap in source_policy project"):
                compare.package_panels(data)

    def test_real_package_eligibility_checks_thresholds_and_both_cleaner_paths(self):
        row = copy.deepcopy(self.control["row"])
        row["shared_bytes"] = 0
        row["direct"]["shared_bytes"] = 0
        row["reused"] = row["direct"].copy()
        item = {
            "group": "npm/example",
            "split": "holdout",
            "version": "1.0",
            "kind": 0,
            "intent": "eligible",
            "size": 65536,
        }
        self.assertTrue(reference.selection_record(item, row)["default"])
        for key in ("tile", "direct", "reused"):
            with self.subTest(key=key), self.assertRaises(ValueError):
                reference.selection_record(item, {**row, key: None})
        absent = {**row, "direct": None, "reused": None}
        with self.assertRaisesRegex(ValueError, "coverage"):
            reference.selection_record(item, absent)
        self.assertIsNone(reference.selection_record({**item, "size": 65535}, absent)["bulk"])
        with self.assertRaisesRegex(ValueError, "eligibility"):
            reference.selection_record({**item, "intent": "active"}, row)
        with self.assertRaisesRegex(ValueError, "default"):
            reference.selection_record({**item, "group": "cargo/example"}, row)
        output = {**item, "kind": 1, "size": 2 << 20, "group": "cargo/example"}
        row.update(bytes=output["size"], recovery="project_build")
        for key in ("tile", "direct", "reused"):
            row[key]["recovery"] = "project_build"
            if key != "tile":
                row[key]["bytes"] = output["size"]
        self.assertTrue(reference.selection_record(output, row)["default"])
        with self.assertRaisesRegex(ValueError, "eligibility"):
            reference.selection_record({**output, "group": "npm/example"}, row)

    def test_rebuilt_packages_detect_rule_and_context_changes_but_report_numeric_drift(self):
        rows = compare.trainer.read_reference()
        changed = copy.deepcopy(rows[0])
        changed["x"][3] += 0.01
        changed["size"] += 4096
        result = reference.check_frozen([*rows[1:], changed], rows)
        self.assertEqual(result, {"rows": 304, "size_changes": 1, "numeric_feature_changes": 1})
        for key in ("version", "split", "intent", "factor"):
            with self.subTest(key=key), self.assertRaises(ValueError):
                reference.check_frozen([*rows[1:], {**changed, key: None}], rows)
        for index in (15, 26, 95):
            invalid = copy.deepcopy(changed)
            invalid["x"][index] += 1
            with self.subTest(index=index), self.assertRaisesRegex(ValueError, "context or name"):
                reference.check_frozen([invalid, *rows[1:]], rows)
        with self.assertRaisesRegex(ValueError, "duplicate"):
            reference.check_frozen([*rows, changed], rows)

    def test_comparing_runs_detects_changed_defaults_and_duplicate_rows(self):
        first = {
            "id": "sample",
            "intent": "eligible",
            "bytes": 4096,
            "score": 0.88,
            "action": "safe_clean",
            "protected": False,
            "recommended": True,
            "bulk": True,
            "default": True,
            "recovery": "none",
            "copy_status": None,
            "treemap_bulk": True,
        }
        with tempfile.TemporaryDirectory() as tmp:
            baseline = Path(tmp) / "cases.csv"
            verify.csv_report(baseline, [first])
            failures = []
            verify.compare_runs(baseline, [dict(first, score=0.880001)], failures)
            self.assertEqual(failures, [])
            verify.compare_runs(baseline, [dict(first, score=0.80, default=False)], failures)
            self.assertEqual(failures, ["sample: different score", "sample: different default"])
            verify.csv_report(baseline, [first, first])
            with self.assertRaises(ValueError):
                verify.compare_runs(baseline, [first], [])

    def test_baseline_measures_recall_loss_without_counting_new_rows_or_inventing_missing_fields(self):
        old = {
            "id": "el",
            "intent": "eligible",
            "bytes": 4,
            "action": "safe_clean",
            "recommended": True,
            "bulk": True,
            "default": True,
        }
        risk = dict(old, id="risk", intent="keep", bytes=8)
        now = dict(
            old,
            action="review",
            recovery="log",
            copy_status=None,
            recommended=False,
            bulk=False,
            treemap_bulk=False,
            default=False,
        )
        rows = [now, dict(now, id="risk", intent="keep", bytes=8), dict(now, id="new")]
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            source = directory / "old.csv"
            verify.csv_report(source, [old, risk])
            report = verify.paired_baseline(source, rows, directory)
            self.assertEqual(report["rows"], 2)
            self.assertNotIn("treemap_bulk", report["before"])
            self.assertEqual(
                report["before"]["default"], {"hits": 1, "hit_bytes": 4, "unsafe": 1, "false_bytes": 8}
            )
            self.assertEqual(
                report["after"]["default"], {"hits": 0, "hit_bytes": 0, "unsafe": 0, "false_bytes": 0}
            )
            for other in (
                old,
                dict(risk, id="absent"),
                dict(risk, intent="eligible"),
                dict(risk, bytes=7),
                dict(risk, default="yes"),
            ):
                verify.csv_report(source, [old, other])
                with self.assertRaises(ValueError):
                    verify.paired_baseline(source, rows, directory)

    def test_equal_counts_can_hide_different_recommendations(self):
        def sample(key, first, second):
            return {
                "id": key,
                "intent": "eligible",
                "size": 4096,
                "scores": {"Policy": (first, 1), "TinyDM": (second, 1)},
            }

        boundary = compare.cutoff32(0.65)
        panel = [
            sample("a", boundary, 0.5),
            sample("b", 0.5, boundary),
            sample("both", 0.8, 0.7),
            sample("none", 0.3, 0.5),
        ]
        self.assertEqual(compare.metrics(panel, "TinyDM", 0.65), compare.metrics(panel, "Policy", 0.65))
        changes = list(verify.score_disagreements(panel, 0.65))
        self.assertEqual([(r["id"], r["passed"]) for r in changes], [("a", ["Policy"]), ("b", ["TinyDM"])])

    def test_threshold_rounding_and_calibration_prefer_safety(self):
        def row(intent, score, size):
            return {"scores": {"model": (compare.cutoff32(score), score)}, "size": size, "intent": intent}

        safe = row("eligible", 0.88, 1000)
        risky = row("review", 0.81, 1)
        self.assertEqual(compare.metrics([safe], "model", 0.88)["hits"], 1)
        self.assertEqual(compare.calibrate([safe, risky], "model", 0.65), 0.85)
        self.assertEqual(compare.calibrate([safe, row("keep", 1, 1)], "model", 0.65), 1.01)
        self.assertEqual(compare.calibrate([safe], "model", 0.65), 0.65)
