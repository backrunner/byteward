use byteward_core::{
    model::{features, is_hard_protected_path, policy, DecisionVerdict, TinyDecisionModel},
    rules::cleaner::validate_cleanup_paths,
    scanner::{
        arena::{DiskNode, EXT_BUCKET_BUILD, EXT_BUCKET_CACHE_LOG, EXT_BUCKET_OTHER},
        evidence::{self, Project},
        scan_directory_parallel, LiveScanState,
    },
};
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc},
    time::{SystemTime, UNIX_EPOCH},
};

const NOW: i64 = 1_800_000_000;
const OLD: i64 = NOW - 120 * 86400;

fn artifact(name: &str, manifest: &str) -> DiskNode {
    let mut node = DiskNode {
        name: name.into(),
        path: format!("/sample/example/{name}"),
        is_dir: true,
        size_bytes: 16 << 20,
        file_count: 256,
        latest_mtime: OLD,
        ..Default::default()
    };
    node.comp.parent_project.observe(manifest, false, OLD);
    if manifest == "Cargo.toml" {
        node.comp.parent_project.observe("lib.rs", false, OLD);
    }
    node.comp.bucket_bytes[EXT_BUCKET_BUILD] = node.size_bytes;
    node
}

// Assume a perfectly confident *wrong* classifier. A safety veto must survive it.
fn verdict(node: &DiskNode) -> DecisionVerdict {
    policy::assess(node, &features::extract_at(node, NOW), NOW)
        .verdict([0., 1., 0., 0.], node.comp.change_token)
}

#[test]
fn matched_type_lock_and_age_are_independent() {
    let mut node = artifact("node_modules", "package.json");
    node.comp.parent_project.observe("Cargo.lock", false, OLD);
    assert!(!verdict(&node).recommended(0.0));
    node.comp.parent_project.observe("pnpm-lock.yaml", true, OLD);
    assert!(!verdict(&node).recommended(0.0));
    node.comp.parent_project.observe("pnpm-lock.yaml", false, OLD);
    assert_eq!(verdict(&node).recovery, policy::Recovery::Dependency);
    assert!(!verdict(&node).recommended(0.0));
    node.comp.installation.local_markers = evidence::project_marker(".modules.yaml", false);
    node.comp.installation.receipt_ns = (NOW - policy::PROJECT_WINDOW) as u64 * 1_000_000_000;
    assert!(!verdict(&node).recommended(0.0));
    node.comp.evidence |= evidence::PACKAGE_JSON;
    assert_eq!(verdict(&node).recovery, policy::Recovery::InstalledDependency);
    assert!(verdict(&node).recommended(0.65));
    node.comp.evidence |= evidence::LINKED;
    let linked = verdict(&node);
    assert_eq!(linked.recovery, policy::Recovery::InstalledWithLinks);
    assert!(linked.recommended(0.65));
    assert!(!linked.bulk_selectable(0.));
    assert!(!linked.recovery.supports_copy());
    node.comp.evidence |= evidence::LOCAL_EDIT;
    assert!(!verdict(&node).recommended(0.));
    node.comp.evidence &= !(evidence::LOCAL_EDIT | evidence::LINKED);
    node.size_bytes = 1 << 30;
    assert!(!verdict(&node).recommended(0.0));
    node.size_bytes = 16 << 20;
    node.comp
        .parent_project
        .observe("index.ts", false, NOW - policy::PROJECT_WINDOW);
    assert!(verdict(&node).recommended(0.65));
    node.comp
        .parent_project
        .observe("index.ts", false, NOW - policy::PROJECT_WINDOW + 1);
    assert!(!verdict(&node).recommended(0.0));
    node.comp.parent_project = Project::default();
    node.comp.parent_project.observe("package.json", true, OLD);
    node.comp.parent_project.observe("package-lock.json", false, OLD);
    assert!(!verdict(&node).recommended(0.0));

    let mut target = artifact("target", "Cargo.toml");
    target.comp.parent_project.observe("src", true, NOW);
    assert!(!verdict(&target).recommended(0.0));
    target.comp.parent_project = Project::default();
    target.comp.parent_project.observe("Cargo.toml", false, OLD);
    target.comp.parent_project.observe("Cargo.lock", false, NOW);
    assert!(!verdict(&target).recommended(0.0));
    for name in ["dist", "build", "out", ".venv", "node_modules", ".build"] {
        assert!(!verdict(&artifact(name, "Cargo.toml")).recommended(0.0), "{name}");
    }
}

#[test]
fn matching_sources_are_required_even_at_the_lowest_threshold() {
    for (artifact_name, manifest, code, helper) in [
        ("target", "Cargo.toml", "lib.rs", "build.rs"),
        (".build", "Package.swift", "Main.swift", "Package.swift"),
        (".build", "Package.swift", "tables.c", "setup.py"),
        ("__pycache__", "pyproject.toml", "tables.py", "setup.py"),
        (".next", "package.json", "app.tsx", "next.config.js"),
        (".nuxt", "package.json", "App.vue", "nuxt.config.ts"),
        (".turbo", "package.json", "index.js", "next.config.js"),
        (".svelte-kit", "package.json", "App.svelte", "next.config.js"),
        (".parcel-cache", "package.json", "main.ts", "next.config.js"),
        (".pytest_cache", "pyproject.toml", "test_app.py", "setup.py"),
        (".mypy_cache", "pyproject.toml", "models.py", "setup.py"),
        (".ruff_cache", "pyproject.toml", "main.py", "setup.py"),
    ] {
        let mut node = artifact(artifact_name, manifest);
        let mut project = Project::default();
        for file in [manifest, helper, "readme.md", "other.go"] {
            project.observe(file, false, OLD);
        }
        node.comp.parent_project = project;
        let result = verdict(&node);
        assert_eq!(
            result.recovery,
            policy::Recovery::MissingSource,
            "{artifact_name}"
        );
        assert!(!result.bulk_selectable(0.0));
        assert!(result.recovery.supports_copy());
        node.comp.parent_project.observe(code, false, OLD);
        let built = verdict(&node);
        assert!(built.recommended(0.65), "{code}");
        assert_eq!(built.recovery, policy::Recovery::ProjectBuild);
        assert!(built.recovery.supports_copy());
        assert!(
            built.bulk_selectable(policy::DEFAULT_THRESHOLD),
            "{artifact_name}"
        );
        assert!(built.bulk_selectable(built.reclaim_score));
        assert!(!built.bulk_selectable(0.90));
    }
}

#[test]
fn source_builds_do_not_bypass_enclosing_or_nested_dependencies() {
    let mut node = artifact("target", "Cargo.toml");
    node.comp
        .parent_project
        .observe("main.rs", false, NOW - policy::PROJECT_WINDOW + 1);
    assert!(!verdict(&node).bulk_selectable(0.0));
    node.comp.parent_project.modified = NOW - policy::PROJECT_WINDOW;
    assert!(verdict(&node).bulk_selectable(policy::DEFAULT_THRESHOLD));
    for name in ["node_modules", "NODE_MODULES", "venv", "VENV", ".venv", ".Venv"] {
        node.path = format!("/sample/{name}/pkg/target");
        node.comp.evidence = 0;
        assert!(!verdict(&node).bulk_selectable(0.), "{name}");
        node.path = "/sample/example/target".into();
        node.comp.evidence = evidence::directory_signals(name);
        assert!(!verdict(&node).bulk_selectable(0.), "{name}");
    }
    for name in ["node_modules-old", "build", "out", "venv-backup-extra"] {
        node.comp.evidence = evidence::directory_signals(name);
        assert!(
            verdict(&node).bulk_selectable(policy::DEFAULT_THRESHOLD),
            "{name}"
        );
    }
}

#[test]
fn model_abstention_keeps_class_probabilities() {
    let node = artifact("target", "Cargo.toml");
    let assessment = policy::assess(&node, &features::extract_at(&node, NOW), NOW);
    for probs in [[0.10, 0.57, 0.32, 0.01], [0.03, 0.8, 0.01, 0.16]] {
        let decision = assessment.verdict(probs, 0);
        assert_eq!(decision.recommended_action, "review");
        assert_eq!(decision.reclaim_score, 0.0);
        assert_eq!(decision.class_probabilities, probs);
        assert!(!decision.recommended(0.0));
        assert!(!decision.bulk_selectable(0.0));
    }
    assert_eq!(policy::recommendation_score([f32::NAN, 1., 0., 0.], 1.), 0.);
}

#[test]
fn signals_survive_extension_normalization() {
    for (name, signal) in [
        ("old.BAK", evidence::BACKUP),
        ("release.patch", evidence::LOCAL_EDIT),
        ("__editable__.package.pth", evidence::LOCAL_EDIT),
        ("direct_url.json", evidence::LOCAL_EDIT),
        ("output.LOG.gz", evidence::LOG),
        ("local.dat", evidence::OPAQUE),
        ("copy.dAt", evidence::UNKNOWN_DATA),
        ("stats.dump", evidence::UNKNOWN_DATA),
        ("log.diag", evidence::LOG),
        ("incomplete.crdownload", evidence::PARTIAL_DOWNLOAD),
        ("file.part", evidence::PARTIAL_DOWNLOAD),
        (".notes.swp", evidence::LOCAL_EDIT),
        ("mesh.oBj", evidence::OBJECT),
        ("records.SQLITE-wal", evidence::DATABASE),
        ("source.ldb", evidence::DATABASE),
        ("archive.parquet", evidence::DATABASE),
        ("local.safetensors", evidence::MODEL),
        ("test.GGUF", evidence::MODEL),
        (".env.local", evidence::PRIVATE),
        ("signing.p12", evidence::PRIVATE),
        ("final.pages", evidence::PERSONAL),
        ("wallet.KDBX", evidence::PRIVATE),
        ("login.keychain-db", evidence::PRIVATE),
        ("id_ed25519", evidence::PRIVATE),
        ("id_rsa", evidence::PRIVATE),
        (".netrc", evidence::PRIVATE),
        (".npmrc", evidence::PRIVATE),
        ("AuthKey_ABCD.p8", evidence::PRIVATE),
        ("profile.mobileprovision", evidence::PRIVATE),
        ("credentials.json", evidence::PRIVATE),
        ("experiment.ipynb", evidence::PERSONAL),
        ("capture.dng", evidence::PERSONAL),
        ("session.aiff", evidence::PERSONAL),
        ("data.pkl", evidence::MODEL),
        ("db.sqlitedb", evidence::DATABASE),
    ] {
        assert_ne!(evidence::classify(name).1 & signal, 0, "{name}");
    }
    assert_eq!(evidence::classify("old.bak").0, EXT_BUCKET_OTHER);
    assert_eq!(evidence::classify("old.tmp"), (EXT_BUCKET_CACHE_LOG, 0));
    assert_eq!(evidence::classify("geometry.obj").0, EXT_BUCKET_OTHER);
    assert_eq!(evidence::classify("geometry.o"), (EXT_BUCKET_BUILD, 0));
    assert_eq!(evidence::classify("x.swiftsourceinfo").0, EXT_BUCKET_BUILD);
}

#[test]
fn a_standalone_directory_retains_the_same_name_evidence_as_its_parent() {
    for (name, risk) in [
        ("work.bAk", evidence::BACKUP),
        ("表格.backup.0004", evidence::BACKUP),
        ("表格.sqlite", evidence::DATABASE),
        ("train.safetensors", evidence::MODEL),
        ("draft.orig", evidence::LOCAL_EDIT),
        ("trace.log.1", evidence::LOG),
        ("file.download", evidence::PARTIAL_DOWNLOAD),
        ("session.dump", evidence::UNKNOWN_DATA),
        ("draft.pages", evidence::PERSONAL),
        ("work.backup-extra", 0),
        ("symbols.dbg", 0),
    ] {
        let mut node = artifact(name, "Cargo.toml");
        node.path = format!("/sample/.cache/{name}");
        node.comp.bucket_bytes = [0; 8];
        node.comp.bucket_bytes[EXT_BUCKET_CACHE_LOG] = node.size_bytes;
        let signals = evidence::directory_signals(name);
        if risk != 0 {
            assert_ne!(signals & risk, 0, "{name}");
        } else {
            assert_eq!(signals, 0, "{name}");
        }
        let standalone = verdict(&node);
        assert_eq!(standalone.bulk_selectable(0.), risk == 0, "{name}");
        node.comp.evidence = signals;
        let with_parent = verdict(&node);
        assert_eq!(
            standalone.recommended_action, with_parent.recommended_action,
            "{name}"
        );
        assert_eq!(standalone.recovery, with_parent.recovery, "{name}");
    }
}

#[test]
fn caches_must_respect_ancestor_names_even_when_scanned_separately() {
    let mut node = artifact("payload", "Cargo.toml");
    node.comp.bucket_bytes = [0; 8];
    node.comp.bucket_bytes[EXT_BUCKET_CACHE_LOG] = node.size_bytes;
    for (name, flag) in [
        ("NODE_MODULES", evidence::OUTPUT_TREE | evidence::DEPENDENCY_TREE),
        ("Target", evidence::OUTPUT_TREE),
        ("BuIlD", evidence::OUTPUT_TREE),
        ("Données.OLD.2", evidence::BACKUP),
        ("wallet.sqlite-wal", evidence::DATABASE),
        ("archive.download", evidence::PARTIAL_DOWNLOAD),
        ("settings.env", 0),
        (".env.profile", evidence::PRIVATE),
        ("pkg.aPp", evidence::APP_BUNDLE),
        (".TRASHES", evidence::TRASH),
        ("cache.new", 0),
        ("TARGET_OLD", 0),
    ] {
        node.path = format!("/sample/{name}/nested/.cache/payload");
        assert_eq!(evidence::ancestor_signals(Path::new(&node.path)), flag, "{name}");
        let outcome = verdict(&node);
        assert_eq!(outcome.bulk_selectable(0.), flag == 0, "{name}");
        assert_eq!(outcome.hard_protected, flag == evidence::PRIVATE, "{name}");
        assert_eq!(
            is_hard_protected_path(&node.path, &node.name),
            outcome.hard_protected
        );
    }
    // Case variants prevent accidental auto-selection without establishing
    // a positive family match on a case-sensitive volume.
    assert_eq!(evidence::family("TARGET"), 0);
    assert_eq!(evidence::family("target"), 1);
    let fixture = Fixture::new();
    let nested = fixture.0.join(".env.test/generated");
    fs::create_dir_all(&nested).unwrap();
    let preflight = validate_cleanup_paths(&[nested.to_str().unwrap().into()], None);
    assert_eq!(preflight.blocked_paths.len(), 1);
    assert!(preflight.valid_paths.is_empty());
}

#[test]
fn directory_warnings_never_make_a_protected_item_manually_selectable() {
    use byteward_core::scanner::arena::{EXT_BUCKET_DOCUMENT, EXT_BUCKET_SOURCE};

    // Each boundary could turn a cache recommendation into manual review.
    // Adding it to a keep must not have that effect, even if the classifier
    // is certain it sees a cache. Test both descendants and enclosing trees.
    for boundary in [
        "target",
        "venv",
        "node_modules",
        "Example.app",
        ".Trash",
        ".Trashes",
        "only.backup",
        "main.sqlite",
        "snapshot.gguf",
        "task.download",
        "old.log.1",
        "Draft.pages",
    ] {
        for (bucket, signals) in [
            (EXT_BUCKET_CACHE_LOG, evidence::CODE),
            (EXT_BUCKET_DOCUMENT, evidence::DOCUMENT_OR_IMAGE),
            (EXT_BUCKET_SOURCE, 0),
            (EXT_BUCKET_CACHE_LOG, evidence::FILE_PROTECTED),
        ] {
            let mut node = artifact("content", "Cargo.toml");
            node.comp.bucket_bytes = [0; 8];
            node.comp.bucket_bytes[bucket] = node.size_bytes;
            node.comp.evidence = signals;
            node.path = "/sample/.cache/content".into();
            let keep = |node: &DiskNode| {
                let v = verdict(node);
                assert_eq!(v.recommended_action, "keep", "{boundary}, {bucket}");
                assert_eq!(v.safety_tier, "protected", "{boundary}, {bucket}");
            };
            keep(&node);
            node.path = format!("/sample/.cache/{boundary}/content");
            keep(&node);
            node.path = "/sample/.cache/content".into();
            node.comp.evidence |= evidence::directory_signals(boundary);
            keep(&node);
        }
    }
    for path in [
        "/sample/Example.app/Contents",
        "/sample/target/release",
        "/sample/data.bak/output",
    ] {
        let mut node = artifact("output", "Cargo.toml");
        node.path = path.into();
        node.name = Path::new(path).file_name().unwrap().to_str().unwrap().into();
        assert_eq!(verdict(&node).recommended_action, "keep", "{path}");
    }
}

#[test]
fn cache_locations_and_recency_are_mandatory() {
    let mut node = artifact(".cache", "Cargo.toml");
    node.comp.bucket_bytes = [0; 8];
    node.comp.bucket_bytes[EXT_BUCKET_CACHE_LOG] = node.size_bytes;
    node.latest_mtime = NOW - policy::CACHE_WINDOW;
    assert!(verdict(&node).recommended(0.65));
    node.latest_mtime += 1;
    assert!(!verdict(&node).recommended(0.0));
    node.latest_mtime = OLD;
    for path in [
        "/home/sample/Cache",
        "/home/sample/Documents/.cache",
        "/home/sample/Downloads/.cache",
        "/home/sample/cache-archive",
        "/home/project/Library/Caches/Fake",
    ] {
        node.path = path.into();
        node.name = Path::new(path).file_name().unwrap().to_str().unwrap().into();
        assert!(!verdict(&node).recommended(0.0), "{path}");
    }
    for name in [".git", ".ssh", ".gnupg", "keychains", "com~apple~CloudDocs"] {
        assert!(is_hard_protected_path(&format!("/sample/{name}/child"), "child"));
    }
    assert!(!is_hard_protected_path("/sample/.github/workflows", "workflows"));
    assert!(!is_hard_protected_path("/usr-data/test", "test"));
}

#[test]
fn batch_and_scalar_agree_for_long_multibyte_names() {
    let model = TinyDecisionModel::load_embedded();
    let mut input = Vec::new();
    for i in 0..130 {
        let name = format!("a{}-test.BAK", "文".repeat(i));
        let mut node = artifact(&name, "Cargo.toml");
        node.comp.evidence = evidence::BACKUP;
        let x = features::extract_at(&node, NOW);
        assert_eq!(x[24], 1.);
        let norm: f32 = x[features::DENSE_DIM..].iter().map(|v| v * v).sum();
        assert!((norm - 1.).abs() < 1e-5);
        input.push(x);
    }
    let mut batch = vec![[0.; 4]; input.len()];
    model.infer_probabilities_batch(&input, &mut batch);
    for (x, probs) in input.iter().zip(batch) {
        let scalar = model.infer_probabilities(x);
        for (a, b) in scalar.iter().zip(probs) {
            assert!((a - b).abs() < 1e-5);
        }
    }
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("byteward-{}-{nonce}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn full_scan_propagates_small_and_zero_byte_evidence() {
    let fixture = Fixture::new();
    let root = &fixture.0;
    fs::write(root.join("Cargo.toml"), b"[package]").unwrap();
    let signals = [
        ("a.bak", evidence::BACKUP),
        ("a.obj", evidence::OBJECT),
        ("x.sqlite", evidence::DATABASE),
        ("x.ckpt", evidence::MODEL),
        (".env.test", evidence::PRIVATE),
        ("package.json", evidence::NESTED_MANIFEST),
        ("photo.psd", evidence::PERSONAL),
        ("id_ed25519", evidence::PRIVATE),
        ("signing.p8", evidence::PRIVATE),
        ("photo.dng", evidence::PERSONAL),
        ("table.csv", evidence::PERSONAL),
        (".git", 0),
    ];
    for (index, (name, _)) in signals.iter().enumerate() {
        let dir = root.join(format!("target/sub-{index}/nested"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("artifact.o"), vec![7; 131072]).unwrap();
        fs::write(dir.join(name), []).unwrap();
    }
    let arena = scan_directory_parallel(root, 3, &Arc::new(LiveScanState::default())).unwrap();
    for (index, (name, flag)) in signals.iter().enumerate() {
        let path = root.join(format!("target/sub-{index}"));
        let id = arena.find_by_path(path.to_str().unwrap()).unwrap();
        let node = arena.snapshot_disk_node(id).unwrap();
        if *name == ".git" {
            assert!(node.comp.has_git_repo);
        } else {
            assert_ne!(node.comp.evidence & flag, 0, "{name}");
        }
        assert!(!verdict(&node).recommended(0.0));
    }
    let target = root.join("target");
    let id = arena.find_by_path(target.to_str().unwrap()).unwrap();
    let live = arena.get(id).unwrap();
    let comp = arena.composition(live);
    assert!(comp.parent_project.matches("target"));
    assert!(!comp.has_project_manifest);
    assert!(comp.has_git_repo);
    assert_eq!(comp.evidence & evidence::INCOMPLETE, 0);
    live.pending_work.store(1, Ordering::Release);
    assert_ne!(arena.composition(live).evidence & evidence::INCOMPLETE, 0);
    live.pending_work.store(0, Ordering::Release);
    arena.prune_paths(&[target.join("sub-0").to_string_lossy().into_owned()]);
    assert_ne!(arena.composition(live).evidence & evidence::INCOMPLETE, 0);
}

#[test]
fn path_preflight_preserves_whitespace_and_rejects_aliases() {
    let fixture = Fixture::new();
    let dir = &fixture.0;
    let exact = dir.join("name ");
    fs::write(&exact, b"anything").unwrap();
    fs::create_dir(dir.join(".ssh")).unwrap();
    fs::write(dir.join(".ssh/content"), []).unwrap();
    symlink(dir.join(".ssh"), dir.join("link")).unwrap();
    let args: Vec<_> = ["name ", "link/content", "link", ".ssh/content", "dir/../name "]
        .iter()
        .map(|rel| dir.join(rel).to_string_lossy().into_owned())
        .collect();
    let checked = validate_cleanup_paths(&args, None);
    assert_eq!(checked.valid_paths, [exact.to_string_lossy()]);
    assert_eq!(checked.blocked_paths.len(), 4);
}

#[test]
fn exact_time_size_and_build_ratio_boundaries() {
    let mut build = artifact("target", "Cargo.toml");
    let mut cache = artifact(".cache", "Cargo.toml");
    cache.comp.bucket_bytes = [0; 8];
    cache.comp.bucket_bytes[EXT_BUCKET_CACHE_LOG] = cache.size_bytes;
    for (node, window) in [
        (&mut build, policy::PROJECT_WINDOW),
        (&mut cache, policy::CACHE_WINDOW),
    ] {
        for (mtime, expected) in [
            (NOW - window - 1, true),
            (NOW - window, true),
            (NOW - window + 1, false),
            (NOW, false),
            (NOW + 1, false),
            (i64::MAX, false),
            (0, false),
            (-1, false),
        ] {
            node.latest_mtime = mtime;
            assert_eq!(verdict(node).recommended(0.65), expected, "{} {mtime}", node.name);
        }
        node.latest_mtime = OLD;
        node.file_count = 0;
        assert!(!verdict(node).recommended(0.0));
        node.file_count = 256;
    }
    let mut deps = artifact("node_modules", "package.json");
    deps.comp.parent_project.observe("yarn.lock", false, OLD);
    deps.comp.installation.local_markers = evidence::project_marker(".yarn-integrity", false);
    deps.comp.installation.receipt_ns = OLD as u64 * 1_000_000_000;
    deps.comp.evidence |= evidence::PACKAGE_JSON;
    for size in [(1 << 30) - 1, 1 << 30, (1 << 30) + 1] {
        for node in [&mut deps, &mut cache] {
            node.size_bytes = size;
            assert_eq!(verdict(node).recommended(0.65), size < 1 << 30);
        }
    }
    for bytes in [999, 1000, 1001] {
        build.size_bytes = 10_000;
        build.comp.bucket_bytes[EXT_BUCKET_BUILD] = bytes;
        build.comp.bucket_bytes[EXT_BUCKET_OTHER] = build.size_bytes - bytes;
        assert_eq!(verdict(&build).recommended(0.65), bytes >= 1000);
    }
}

#[test]
fn score_boundaries_and_invalid_probabilities_fail_closed() {
    let node = artifact("target", "Cargo.toml");
    let assessment = policy::assess(&node, &features::extract_at(&node, NOW), NOW);
    let edge = assessment.verdict([0.7, 0., 0.15, 0.15], 0);
    assert_eq!(edge.reclaim_score, 0.7 * 0.88);
    assert!(edge.recommended(edge.reclaim_score));
    assert!(!edge.recommended(edge.reclaim_score + f32::EPSILON));
    assert!(!edge.recommended(policy::DEFAULT_THRESHOLD));
    for invalid in [-1., f32::NAN, f32::INFINITY, 1.1] {
        assert_eq!(policy::recommendation_score([1., 0., 0., 0.], invalid), 0.);
    }
    for probs in [
        [0.69999, 0., 0.15001, 0.15],
        [0.7, 0., 0.14999, 0.15001],
        [1., 1., 0., 0.],
        [0.8, 0., 0., 0.],
        [0.8, -0.01, 0.11, 0.1],
        [0.8, 0., f32::INFINITY, 0.1],
        [f32::NAN, 1., 0., 0.],
    ] {
        assert_eq!(policy::recommendation_score(probs, 1.), 0., "{probs:?}");
        assert!(!assessment.verdict(probs, 0).recommended(0.0));
    }
}

#[test]
fn mixed_risks_cannot_be_overridden_by_confident_predictions_or_a_low_threshold() {
    let mut node = artifact("target", "Cargo.toml");
    assert!(verdict(&node).recommended(0.65));
    // PACKAGE_JSON and OPAQUE supply context, not standalone vetoes
    // inside a Rust build. Cover all other nonempty combinations.
    for mask in 1..(evidence::SPECIAL_FILE << 1) {
        if mask & !(evidence::PACKAGE_JSON | evidence::OPAQUE) == 0 {
            continue;
        }
        node.comp.evidence = mask;
        let x = features::extract_at(&node, NOW);
        let assessment = policy::assess(&node, &x, NOW);
        assert_eq!(assessment.multiplier(), 0., "mask {mask}");
        for probs in [[1., 0., 0., 0.], [0., 1., 0., 0.]] {
            let result = assessment.verdict(probs, 0);
            assert!(!result.recommended(0.));
            assert_eq!(result.hard_protected, mask & evidence::PRIVATE != 0);
        }
    }
}

#[test]
fn rotated_backups_journals_packages_and_near_misses() {
    for stem in ["a", "文档", &"x".repeat(210)] {
        for extension in ["BAK.1", "old.0003", "backup", "BaCKup.20261228"] {
            assert_eq!(
                evidence::classify(&format!("{stem}.{extension}")).1,
                evidence::BACKUP
            );
        }
        for extension in ["db", "Db3", "SQLite", "sqlite3", "sqlitedb"] {
            for tail in ["-ShM", "-WAL", "-journal"] {
                assert_eq!(
                    evidence::classify(&format!("{stem}.{extension}{tail}")).1,
                    evidence::DATABASE
                );
            }
        }
        for extension in ["lmdb", "MDB", "duckdb", "DUCKDB.wal"] {
            assert_eq!(
                evidence::classify(&format!("{stem}.{extension}")).1,
                evidence::DATABASE
            );
        }
        for extension in ["USD", "usDa", "usdc", "usdz", "glb", "GLTF", "stl", "3mf", "fbx"] {
            assert_eq!(
                evidence::classify(&format!("{stem}.{extension}")).1,
                evidence::PERSONAL
            );
        }
    }
    for near_miss in [
        "x.downloaded",
        "mydata",
        "foo.dat.tmp",
        "logistics.tmp",
        "passwo",
        "local.partial.o",
        "repair.patched",
        "build_part",
    ] {
        assert_eq!(
            evidence::classify(near_miss).1 & !evidence::OPAQUE,
            0,
            "{near_miss}"
        );
    }
    assert_eq!(evidence::classify("build.log.1").1, evidence::LOG);
    for name in [
        "10000000",
        "x.bak.",
        "a.bak.tmp",
        "b.old.1x",
        "a.oldest.1",
        "x.db3-walking",
        "z.sqlitedb-journal2",
        "x.duckdb.wal.tmp",
    ] {
        assert_eq!(evidence::classify(name).1 & !evidence::OPAQUE, 0, "{name}");
    }
    let mut node = artifact("target", "Cargo.toml");
    for ext in [
        "PHOTOSLIBRARY",
        "logicx",
        "Key",
        "pages",
        "numbers",
        "band",
        "rtfd",
        "fcpbundle",
    ] {
        node.path = format!("/sample/creation.{ext}/data/target");
        assert!(!verdict(&node).recommended(0.0));
        node.path = format!("/sample/creation.{ext}-tmp/data/target");
        assert!(verdict(&node).recommended(0.65));
    }
}

#[test]
fn accelerated_batches_match_scalar_at_dispatch_and_tail_boundaries() {
    let model = TinyDecisionModel::load_embedded();
    let mut state = 0x904711ad_u32;
    let rows: Vec<[f32; features::INPUT_DIM]> = (0..257)
        .map(|_| {
            std::array::from_fn(|_| {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                (state >> 8) as f32 / (1 << 24) as f32
            })
        })
        .collect();
    let expected: Vec<_> = rows.iter().map(|row| model.infer_probabilities(row)).collect();
    for n in [
        0, 1, 2, 3, 4, 5, 15, 16, 17, 63, 64, 65, 127, 128, 129, 255, 256, 257,
    ] {
        let mut results = vec![[-1.; 4]; n + 1];
        model.infer_probabilities_batch(&rows[..n], &mut results);
        assert_eq!(results[n], [-1.; 4]);
        for (actual, expected) in results.iter().take(n).zip(&expected) {
            assert!((actual.iter().sum::<f32>() - 1.).abs() < 1e-5);
            for (a, b) in actual.iter().zip(expected) {
                assert!((0.0..=1.0).contains(a) && (a - b).abs() < 1e-5);
            }
        }
    }
}

fn scan_fixture(root: &Path, workers: usize) -> DiskNode {
    let arena = scan_directory_parallel(root, workers, &Arc::new(LiveScanState::default())).unwrap();
    arena.snapshot_disk_node(0).unwrap()
}

#[test]
fn link_and_clone_dedup_retain_the_second_names_evidence() {
    use std::{ffi::CString, os::unix::fs::MetadataExt};
    for clone in [false, true] {
        let fixture = Fixture::new();
        let original = fixture.0.join("a.o");
        let alias = fixture.0.join("z.bak.2");
        fs::write(&original, vec![7; 128 * 1024]).unwrap();
        let single = scan_fixture(&fixture.0, 1);
        assert_eq!(single.comp.evidence, 0);
        if clone {
            let src = CString::new(original.as_os_str().as_encoded_bytes()).unwrap();
            let dst = CString::new(alias.as_os_str().as_encoded_bytes()).unwrap();
            if unsafe { libc::clonefile(src.as_ptr(), dst.as_ptr(), 0) } != 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::ENOTSUP) {
                    eprintln!("clonefile not supported on the temporary volume");
                    continue;
                }
                panic!("{error}");
            }
        } else {
            fs::hard_link(&original, &alias).unwrap();
        }
        assert_eq!(
            fs::metadata(&original).unwrap().ino() != fs::metadata(&alias).unwrap().ino(),
            clone
        );
        let paired = scan_fixture(&fixture.0, 4);
        assert_eq!(paired.comp.evidence, evidence::BACKUP);
        assert_ne!(paired.comp.change_token, single.comp.change_token);
        assert_eq!(paired.file_count, 1, "clone={clone}");
        assert_eq!(paired.size_bytes, single.size_bytes, "clone={clone}");
    }
}

#[test]
fn wide_scans_keep_evidence_and_metadata_across_worker_counts() {
    let fixture = Fixture::new();
    let root = &fixture.0;
    let mut total = 0;
    for index in 0..257 {
        let sub = root.join(format!("part-{index}"));
        fs::create_dir(&sub).unwrap();
        let count = [1, 47, 48, 49, 63, 64, 65].get(index).copied().unwrap_or(1);
        for i in 0..count {
            fs::write(sub.join(format!("{i}.tmp")), [7; 17]).unwrap();
            total += 1;
        }
    }
    fs::create_dir(root.join("part-256/Draft.PAGES")).unwrap();
    fs::write(root.join("part-255/silent.duckdb.wal"), []).unwrap();
    fs::write(root.join("part-254/.env.local"), []).unwrap();
    let serial = scan_fixture(root, 1);
    assert_eq!(
        serial.comp.evidence,
        evidence::PERSONAL | evidence::DATABASE | evidence::PRIVATE
    );
    assert_eq!(serial.file_count, total + 2);
    assert_ne!(serial.comp.change_token, 0);
    for threads in [2, 4, 8] {
        let parallel = scan_fixture(root, threads);
        assert_eq!(parallel.comp.change_token, serial.comp.change_token);
        assert_eq!(parallel.comp.evidence, serial.comp.evidence);
        assert_eq!(parallel.comp.bucket_counts, serial.comp.bucket_counts);
        assert_eq!(parallel.comp.bucket_bytes, serial.comp.bucket_bytes);
        assert_eq!(parallel.file_count, serial.file_count);
        assert_eq!(parallel.size_bytes, serial.size_bytes);
        assert!(verdict(&parallel).hard_protected);
    }
}
