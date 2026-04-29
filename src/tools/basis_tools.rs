//! Adapter over basis-cli's check engine.
//!
//! This module calls directly into `basis_cli::check::*` — the same
//! entry points used by `basis check` and the LSP at
//! `basis-cli/src/lsp/mod.rs:415-448`.

use std::path::{Path, PathBuf};

use basis_cli::check;
use basis_cli::check::output::{CheckResult, UnifiedViolation};
use basis_cli::language::LangRegistry;
use basis_cli::loader;
use basis_cli::spec::BasisSpec;

/// Load a spec and run all four axes. Mirrors `lsp::run_check`.
pub fn run_all_checks(spec_path: &str, root_override: Option<&str>) -> anyhow::Result<CheckResult> {
    let spec_pathbuf = PathBuf::from(spec_path);
    let spec: BasisSpec = loader::load_spec(&spec_pathbuf)
        .map_err(|e| anyhow::anyhow!("failed to load spec {spec_path}: {e}"))?;

    let root: PathBuf = match root_override {
        Some(r) => PathBuf::from(r),
        None => spec_pathbuf
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(".")),
    };

    let registry = LangRegistry::new();
    let mut violations: Vec<UnifiedViolation> = Vec::new();
    let mut axes_checked: Vec<String> = Vec::new();

    axes_checked.push("placement".to_string());
    for v in check::placement::check_placement(&spec, &root, &registry).iter() {
        violations.push(UnifiedViolation::from(v));
    }

    axes_checked.push("values".to_string());
    for v in check::values::check_values(&spec, &root, &registry).iter() {
        violations.push(UnifiedViolation::from(v));
    }

    axes_checked.push("completeness".to_string());
    let cresult = check::completeness::check_completeness(&spec, &root, &registry);
    for v in cresult.violations.iter() {
        violations.push(UnifiedViolation::from(v));
    }

    axes_checked.push("purity".to_string());
    for v in check::purity::check_purity(&spec, &root, &registry).iter() {
        violations.push(UnifiedViolation::from(v));
    }

    Ok(CheckResult::new(
        spec_path,
        root.to_string_lossy().as_ref(),
        axes_checked,
        violations,
    ))
}

/// Load the spec and return it as a JSON value — clients get the
/// layer graph, depends_on edges, and all governance knobs in one shot.
pub fn load_spec_json(spec_path: &str) -> anyhow::Result<serde_json::Value> {
    let spec_pathbuf = PathBuf::from(spec_path);
    let spec = loader::load_spec(&spec_pathbuf)
        .map_err(|e| anyhow::anyhow!("failed to load spec {spec_path}: {e}"))?;
    Ok(serde_json::to_value(&spec)?)
}

// ── Violation clustering ──────────────────────────────────────────────
//
// A single off-pattern line is usually a typo. Three or more of the
// same code in the same file is a pattern — and patterns deserve
// different treatment than point violations. `find_clusters` surfaces
// those patterns so the agent can reason about them structurally (fix
// the whole file at once, or update the spec) rather than mechanically
// fixing each line in isolation and missing the shape.

/// One cluster: a (code, file) pair with ≥ min_cluster_size hits.
/// Lines are listed in ascending order so the agent can jump to the
/// top of the cluster first.
#[derive(Debug, serde::Serialize)]
pub struct ViolationCluster {
    pub code: String,
    pub file: String,
    pub count: usize,
    pub lines: Vec<usize>,
}

/// Aggregated report returned by `find_clusters`. Clusters are sorted
/// by count descending so the biggest patterns come first; ties break
/// by (code, file) lexicographic order for determinism.
#[derive(Debug, serde::Serialize)]
pub struct ViolationClustersReport {
    pub clusters: Vec<ViolationCluster>,
    pub total_clusters: usize,
    pub total_violations_in_clusters: usize,
    pub min_cluster_size: usize,
}

/// Group a list of violations by `(code, file)` and return the
/// clusters that meet `min_cluster_size`. Kept as a free function
/// (not called through `run_all_checks`) so tests can seed synthetic
/// violation lists without spinning the full check engine.
fn cluster_violations(
    violations: &[UnifiedViolation],
    min_cluster_size: usize,
) -> ViolationClustersReport {
    // BTreeMap gives deterministic iteration order so ties in
    // `count` still sort stably for snapshot-friendly output.
    use std::collections::BTreeMap;
    let mut groups: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
    for v in violations.iter() {
        let key = (v.code.clone(), v.file.clone());
        groups.entry(key).or_default().push(v.line);
    }

    let mut clusters: Vec<ViolationCluster> = groups
        .into_iter()
        .filter(|(_, lines)| lines.len() >= min_cluster_size)
        .map(|((code, file), mut lines)| {
            lines.sort_unstable();
            ViolationCluster {
                count: lines.len(),
                code,
                file,
                lines,
            }
        })
        .collect();

    // Biggest clusters first; the BTreeMap seed gave us a stable
    // secondary order already, so a plain sort_by is enough.
    clusters.sort_by(|a, b| b.count.cmp(&a.count));

    let total_violations_in_clusters: usize = clusters.iter().map(|c| c.count).sum();
    let total_clusters = clusters.len();

    ViolationClustersReport {
        clusters,
        total_clusters,
        total_violations_in_clusters,
        min_cluster_size,
    }
}

/// Run `run_all_checks` and group the violations by (code, file),
/// keeping only groups that meet `min_cluster_size`. Read-only; the
/// underlying check engine owns all the domain logic.
pub fn find_clusters(
    spec_path: &str,
    root_override: Option<&str>,
    min_cluster_size: usize,
) -> anyhow::Result<ViolationClustersReport> {
    let result = run_all_checks(spec_path, root_override)?;
    Ok(cluster_violations(&result.violations, min_cluster_size))
}

// ── Tests ──────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// Write a minimal spec to a tempdir and return (spec_path, dir_handle).
    /// The dir_handle must outlive the spec_path — `tempfile::TempDir`
    /// removes the directory on drop.
    fn write_minimal_spec() -> (String, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let spec_path = dir.path().join("basis.yaml");
        std::fs::write(
            &spec_path,
            r#"governance:
  version: "1.0"
  model: linguistic
  check_tests: false

layers:
  rust-internal:
    external: true
    role: "Rust std"
    packages: [crate, super, self, std]
  core:
    role: "Core logic"
    packages: ["src"]
    depends_on: [rust-internal]
"#,
        )
        .unwrap();
        (spec_path.to_string_lossy().into_owned(), dir)
    }

    #[test]
    fn load_spec_json_returns_structured_value() {
        let (spec_path, _dir) = write_minimal_spec();
        let v = load_spec_json(&spec_path).expect("load_spec_json should succeed");
        // The exact key layout comes from basis_cli::spec::BasisSpec's
        // Serialize impl — we just verify the top-level structure.
        assert!(v.get("governance").is_some(), "missing governance: {v}");
        assert!(v.get("layers").is_some(), "missing layers: {v}");
        let layers = v.get("layers").unwrap();
        assert!(layers.get("core").is_some(), "missing 'core' layer: {v}");
    }

    #[test]
    fn load_spec_json_reports_missing_file() {
        let err = load_spec_json("/definitely/not/a/real/path.yaml")
            .expect_err("should fail on missing file");
        let msg = err.to_string();
        assert!(
            msg.contains("failed to load spec"),
            "error should name the failure mode: {msg}"
        );
    }

    #[test]
    fn load_spec_json_reports_malformed_yaml() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("basis.yaml");
        std::fs::write(&path, "this: is: not: valid: yaml: at: all\n  ][").unwrap();
        assert!(load_spec_json(path.to_str().unwrap()).is_err());
    }

    #[test]
    fn run_all_checks_on_clean_tree_returns_empty_violations() {
        let (spec_path, dir) = write_minimal_spec();
        // Put an empty `src` dir next to the spec so the layer's package
        // path resolves to something. No source files = no violations.
        std::fs::create_dir_all(dir.path().join("src")).unwrap();

        let result =
            run_all_checks(&spec_path, Some(dir.path().to_str().unwrap())).expect("checks run");
        assert_eq!(result.summary.total, 0, "violations: {:?}", result.violations);
        assert_eq!(
            result.axes_checked,
            vec![
                "placement".to_string(),
                "values".to_string(),
                "completeness".to_string(),
                "purity".to_string(),
            ],
            "all four axes must run"
        );
    }

    #[test]
    fn run_all_checks_against_coalition_itself_is_clean() {
        // Self-check: run the full pipeline against Coalition's own
        // source tree, which is governed by its own basis.yaml. If
        // this test ever fails, Coalition has regressed from being
        // self-governing — that's a hard stop.
        let manifest_dir = env!("CARGO_MANIFEST_DIR");
        let spec = format!("{manifest_dir}/basis.yaml");
        let result = run_all_checks(&spec, Some(manifest_dir)).expect("self-check should run");
        assert_eq!(
            result.summary.total, 0,
            "Coalition is no longer self-governing! Violations: {:#?}",
            result.violations
        );
    }

    #[test]
    fn run_all_checks_infers_root_from_spec_path() {
        let (spec_path, dir) = write_minimal_spec();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        // root=None → should default to the spec file's parent dir
        let result = run_all_checks(&spec_path, None).expect("checks run");
        assert_eq!(result.target_path, dir.path().to_string_lossy());
    }

    // ── find_clusters ──────────────────────────────────────────────

    use basis_cli::check::output::ViolationDetails;

    /// Fabricate a `UnifiedViolation` from just the fields the
    /// clustering logic cares about. `details` is filled with a
    /// Placement stub so the enum is valid, but clustering ignores it.
    fn stub_violation(code: &str, file: &str, line: usize) -> UnifiedViolation {
        UnifiedViolation {
            code: code.to_string(),
            axis: "placement".to_string(),
            file: file.to_string(),
            line,
            message: "stub".to_string(),
            identity: format!("{code}:{file}:{line}"),
            details: ViolationDetails::Placement {
                from_layer: "a".into(),
                to_layer: "b".into(),
                module: "m".into(),
            },
        }
    }

    #[test]
    fn cluster_violations_drops_groups_below_threshold() {
        let violations = vec![
            stub_violation("B001", "/src/a.rs", 10),
            stub_violation("B001", "/src/a.rs", 20),
            // only 2 hits in (B001, /src/a.rs) — below default of 3
            stub_violation("B002", "/src/b.rs", 5),
        ];
        let report = cluster_violations(&violations, 3);
        assert_eq!(report.clusters.len(), 0);
        assert_eq!(report.total_clusters, 0);
        assert_eq!(report.total_violations_in_clusters, 0);
        assert_eq!(report.min_cluster_size, 3);
    }

    #[test]
    fn cluster_violations_groups_by_code_and_file() {
        // Two clusters: (B001, a.rs) x3 and (B004, b.rs) x4,
        // plus one loose point violation that should not cluster.
        let violations = vec![
            stub_violation("B001", "/src/a.rs", 10),
            stub_violation("B001", "/src/a.rs", 20),
            stub_violation("B001", "/src/a.rs", 30),
            stub_violation("B004", "/src/b.rs", 1),
            stub_violation("B004", "/src/b.rs", 2),
            stub_violation("B004", "/src/b.rs", 3),
            stub_violation("B004", "/src/b.rs", 4),
            stub_violation("B002", "/src/c.rs", 7),
        ];
        let report = cluster_violations(&violations, 3);
        assert_eq!(report.total_clusters, 2);
        assert_eq!(report.total_violations_in_clusters, 7);
        // Biggest cluster first — B004/b.rs has 4 hits.
        assert_eq!(report.clusters[0].code, "B004");
        assert_eq!(report.clusters[0].file, "/src/b.rs");
        assert_eq!(report.clusters[0].count, 4);
        assert_eq!(report.clusters[0].lines, vec![1, 2, 3, 4]);
        // Second cluster: B001/a.rs with 3 hits.
        assert_eq!(report.clusters[1].code, "B001");
        assert_eq!(report.clusters[1].file, "/src/a.rs");
        assert_eq!(report.clusters[1].count, 3);
        assert_eq!(report.clusters[1].lines, vec![10, 20, 30]);
    }

    #[test]
    fn cluster_violations_lines_are_sorted_ascending() {
        // Feed lines in arbitrary order — output must be sorted so
        // the agent always sees the top of the cluster first.
        let violations = vec![
            stub_violation("B001", "/x.rs", 30),
            stub_violation("B001", "/x.rs", 10),
            stub_violation("B001", "/x.rs", 20),
        ];
        let report = cluster_violations(&violations, 3);
        assert_eq!(report.clusters[0].lines, vec![10, 20, 30]);
    }

    #[test]
    fn cluster_violations_same_code_different_files_do_not_merge() {
        // Five B001 hits, but split 3/2 across two files. Only the
        // 3-hit file should cluster at min_cluster_size=3.
        let violations = vec![
            stub_violation("B001", "/src/a.rs", 1),
            stub_violation("B001", "/src/a.rs", 2),
            stub_violation("B001", "/src/a.rs", 3),
            stub_violation("B001", "/src/b.rs", 1),
            stub_violation("B001", "/src/b.rs", 2),
        ];
        let report = cluster_violations(&violations, 3);
        assert_eq!(report.total_clusters, 1);
        assert_eq!(report.clusters[0].file, "/src/a.rs");
        assert_eq!(report.clusters[0].count, 3);
    }

    #[test]
    fn find_clusters_on_clean_tree_returns_empty_report() {
        let (spec_path, dir) = write_minimal_spec();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        let report =
            find_clusters(&spec_path, Some(dir.path().to_str().unwrap()), 3).expect("ok");
        assert_eq!(report.total_clusters, 0);
        assert_eq!(report.min_cluster_size, 3);
    }
}
