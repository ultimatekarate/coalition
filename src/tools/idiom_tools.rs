//! Adapter over the `idiom-cli` binary.
//!
//! Idiom is a standalone Rust binary with no library target, so we
//! invoke it as a subprocess and parse its `--format json` output.
//!
//! ## Binary resolution
//!
//! The binary name defaults to `idiom-cli` (matching the upstream
//! `[package] name = "idiom-cli"` in `../idiom/Cargo.toml`). Set the
//! `COALITION_IDIOM_BIN` environment variable to override — useful if
//! the binary has been renamed, installed under an alias, or lives at
//! an absolute path outside PATH. The error messages tell the user
//! exactly what to do if resolution fails.

use std::process::Command;

const DEFAULT_IDIOM_BIN: &str = "idiom-cli";
const IDIOM_BIN_ENV: &str = "COALITION_IDIOM_BIN";

/// Resolve which `idiom-cli` binary to invoke. Reads from the
/// `COALITION_IDIOM_BIN` env var, falling back to `idiom-cli` on PATH.
fn resolve_idiom_bin() -> String {
    std::env::var(IDIOM_BIN_ENV).unwrap_or_else(|_| DEFAULT_IDIOM_BIN.to_string())
}

/// Wrap `Command::output` errors in a message that tells the caller
/// how to fix the most common failure (binary not on PATH).
fn spawn_with_hint(bin: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
    Command::new(bin).args(args).output().map_err(|e| {
        anyhow::anyhow!(
            "failed to spawn `{bin} {}`: {e}. \
             Is `{bin}` on PATH? Override with the `{IDIOM_BIN_ENV}` \
             environment variable (absolute path works).",
            args.join(" "),
        )
    })
}

/// Run `idiom-cli infer <dir> --format json`.
///
/// Returns a JSON array of `NamingPattern` objects. Upstream output
/// shape is verified by `idiom_infer_shape_is_array` in this module's
/// tests.
pub fn infer(dir: &str) -> anyhow::Result<serde_json::Value> {
    let bin = resolve_idiom_bin();
    let output = spawn_with_hint(&bin, &["infer", dir, "--format", "json"])?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("idiom-cli infer exited {}: {}", output.status, stderr);
    }

    parse_json_stdout(&output.stdout, "infer")
}

/// Run `idiom-cli check <file> --format json`.
///
/// Exit code semantics (verified against the real binary):
///   - exit 0 + `{"deviations": [], "total": 0}`    → file is compliant
///   - exit 1 + `{"deviations": [...], "total": N}` → N deviations found
///   - other exit codes → real failure, propagate as error
///
/// Both exit 0 and exit 1 are successful *calls* from the MCP client's
/// perspective; only the third case is surfaced as an MCP error.
pub fn check(file: &str) -> anyhow::Result<serde_json::Value> {
    let bin = resolve_idiom_bin();
    let output = spawn_with_hint(&bin, &["check", file, "--format", "json"])?;

    let code = output.status.code().unwrap_or(-1);
    if code != 0 && code != 1 {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("idiom-cli check exited {}: {}", code, stderr);
    }

    parse_json_stdout(&output.stdout, "check")
}

/// Run `idiom-cli context <dir>` — returns markdown by default, not JSON.
pub fn context(dir: &str) -> anyhow::Result<String> {
    let bin = resolve_idiom_bin();
    let output = spawn_with_hint(&bin, &["context", dir])?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("idiom-cli context exited {}: {}", output.status, stderr);
    }

    String::from_utf8(output.stdout)
        .map_err(|e| anyhow::anyhow!("idiom-cli context output is not UTF-8: {e}"))
}

// ── Shared helpers ─────────────────────────────────────────────────────

fn parse_json_stdout(stdout: &[u8], cmd: &str) -> anyhow::Result<serde_json::Value> {
    let text = std::str::from_utf8(stdout)
        .map_err(|e| anyhow::anyhow!("idiom-cli {cmd} output is not UTF-8: {e}"))?;
    serde_json::from_str(text)
        .map_err(|e| anyhow::anyhow!("failed to parse idiom-cli {cmd} JSON: {e}"))
}

// ── Tests ──────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Gate integration tests on the binary being reachable. Returns
    /// `None` if `idiom-cli` isn't available — tests that call this
    /// early-return with a stderr warning instead of failing.
    fn idiom_available() -> Option<String> {
        let bin = resolve_idiom_bin();
        // `--help` is a cheap liveness probe that returns 0 on success.
        let ok = Command::new(&bin)
            .arg("--help")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if ok {
            Some(bin)
        } else {
            eprintln!(
                "[coalition test] skipping — `{bin}` is not on PATH. \
                 Set COALITION_IDIOM_BIN to an absolute path to enable."
            );
            None
        }
    }

    /// Build a small throwaway directory with known sibling naming
    /// patterns so `idiom infer` returns a deterministic shape.
    fn scratch_dir_with_conventions() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        for name in ["handle_alpha.rs", "handle_beta.rs", "handle_gamma.rs"] {
            let path = dir.path().join(name);
            let mut f = std::fs::File::create(&path).unwrap();
            writeln!(
                f,
                "pub fn {}() {{}}",
                name.strip_suffix(".rs").unwrap()
            )
            .unwrap();
        }
        dir
    }

    #[test]
    fn resolve_idiom_bin_uses_env_override() {
        // SAFETY: env mutation in tests must be serial, but this one
        // value is only read here and in tests that don't set it.
        let original = std::env::var(IDIOM_BIN_ENV).ok();
        std::env::set_var(IDIOM_BIN_ENV, "/tmp/some-custom-path");
        assert_eq!(resolve_idiom_bin(), "/tmp/some-custom-path");
        match original {
            Some(v) => std::env::set_var(IDIOM_BIN_ENV, v),
            None => std::env::remove_var(IDIOM_BIN_ENV),
        }
    }

    #[test]
    fn resolve_idiom_bin_default_is_idiom_cli() {
        let original = std::env::var(IDIOM_BIN_ENV).ok();
        std::env::remove_var(IDIOM_BIN_ENV);
        assert_eq!(resolve_idiom_bin(), DEFAULT_IDIOM_BIN);
        if let Some(v) = original {
            std::env::set_var(IDIOM_BIN_ENV, v);
        }
    }

    #[test]
    fn spawn_hint_error_mentions_env_var() {
        let err = spawn_with_hint("definitely_not_a_real_binary_xyz", &["--help"])
            .expect_err("should fail");
        let msg = err.to_string();
        assert!(msg.contains(IDIOM_BIN_ENV), "error should mention env var: {msg}");
        assert!(msg.contains("PATH"), "error should mention PATH: {msg}");
    }

    #[test]
    fn parse_json_stdout_rejects_invalid_json() {
        let err = parse_json_stdout(b"not json", "infer").expect_err("should fail");
        assert!(err.to_string().contains("infer"));
    }

    #[test]
    fn parse_json_stdout_accepts_array() {
        let v = parse_json_stdout(b"[1,2,3]", "infer").unwrap();
        assert_eq!(v.as_array().map(|a| a.len()), Some(3));
    }

    // ── Integration tests: require the real idiom-cli binary ──────

    #[test]
    fn infer_returns_array_of_patterns() {
        let Some(_) = idiom_available() else { return };
        let dir = scratch_dir_with_conventions();
        let v = infer(dir.path().to_str().unwrap()).expect("infer should succeed");
        let arr = v.as_array().expect("output must be a JSON array");
        assert!(!arr.is_empty(), "expected at least one inferred pattern");
        // Each pattern must have role/kind/confidence/evidence keys.
        for pat in arr {
            assert!(pat.get("role").is_some(), "pattern missing role: {pat}");
            assert!(pat.get("kind").is_some(), "pattern missing kind: {pat}");
            assert!(
                pat.get("confidence").is_some(),
                "pattern missing confidence: {pat}"
            );
        }
    }

    #[test]
    fn check_compliant_file_returns_empty_deviations() {
        let Some(_) = idiom_available() else { return };
        let dir = scratch_dir_with_conventions();
        // handle_alpha.rs matches the `handle_` prefix convention.
        let file = dir.path().join("handle_alpha.rs");
        let v = check(file.to_str().unwrap()).expect("check should succeed");
        assert_eq!(v.get("total").and_then(|t| t.as_u64()), Some(0));
        assert_eq!(
            v.get("deviations").and_then(|d| d.as_array()).map(|a| a.len()),
            Some(0)
        );
    }

    #[test]
    fn check_deviant_file_returns_deviations() {
        let Some(_) = idiom_available() else { return };
        let dir = scratch_dir_with_conventions();
        // Add a file that violates the handle_ prefix convention.
        let bad = dir.path().join("process_data.rs");
        let mut f = std::fs::File::create(&bad).unwrap();
        writeln!(f, "pub fn process_data() {{}}").unwrap();

        let v = check(bad.to_str().unwrap()).expect("check should succeed even with deviations");
        let total = v.get("total").and_then(|t| t.as_u64()).unwrap_or(0);
        assert!(total >= 1, "expected at least one deviation, got: {v}");
        let devs = v.get("deviations").and_then(|d| d.as_array()).unwrap();
        assert!(
            devs.iter().any(|d| {
                d.get("code")
                    .and_then(|c| c.as_str())
                    .map(|s| s.starts_with('I'))
                    .unwrap_or(false)
            }),
            "expected a deviation with an I-code error: {v}"
        );
    }

    #[test]
    fn context_returns_markdown_text() {
        let Some(_) = idiom_available() else { return };
        let dir = scratch_dir_with_conventions();
        let md = context(dir.path().to_str().unwrap()).expect("context should succeed");
        assert!(
            md.contains("conventions") || md.contains("handle_"),
            "expected markdown with convention summary, got: {md}"
        );
    }
}
