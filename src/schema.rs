//! Dictionary layer: tool input/output schema types.
//!
//! These are inert nouns — DTOs that cross the MCP wire. They carry no
//! behavior. The `schemars::JsonSchema` derive drives rmcp's automatic
//! tool parameter schema generation so clients see typed tool signatures.

use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;

// ── Basis ──────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize, JsonSchema)]
pub struct BasisCheckRequest {
    /// Absolute path to the basis.yaml spec file.
    pub spec_path: String,
    /// Absolute path to the codebase root to check. Defaults to the
    /// directory containing the spec file if omitted.
    #[serde(default)]
    pub root: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct BasisSpecSummaryRequest {
    /// Absolute path to the basis.yaml spec file.
    pub spec_path: String,
}

// ── Idiom ──────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize, JsonSchema)]
pub struct IdiomInferRequest {
    /// Absolute path to the directory whose naming conventions to infer.
    pub dir: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct IdiomCheckRequest {
    /// Absolute path to the source file to validate against its
    /// sibling conventions.
    pub file: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct IdiomContextRequest {
    /// Absolute path to the directory whose conventions should be
    /// rendered as an AI-friendly markdown summary.
    pub dir: String,
}

// ── Feedback ───────────────────────────────────────────────────────────
//
// The Feedback tool surface is intentionally read-only. The on-disk
// per-session pressure state is owned by the `feedback-hook` binary,
// which fires automatically before every tool call. Coalition's MCP
// tools observe that state but cannot mutate it — removing the
// agent's ability to inject pressure data closes the drift vector
// where the agent could lie to the governor about what just happened.

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FeedbackEvaluateRequest {
    /// The tool name to evaluate against the current pressure snapshot.
    /// This is the name the agent is about to call (e.g., "Read", "Bash").
    pub tool_name: String,
}

/// `feedback_status` takes no arguments — it always reports the
/// current session's snapshot. The empty struct exists so rmcp's
/// tool_router macro can derive a JsonSchema for the parameter slot.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct FeedbackStatusRequest {}

fn default_blocks_limit() -> usize {
    50
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FeedbackBlocksRequest {
    /// Maximum number of recent block events to return. Most recent
    /// first. Defaults to 50.
    #[serde(default = "default_blocks_limit")]
    pub limit: usize,
    /// Optional Unix-epoch-seconds floor: only return events whose
    /// `ts` field is greater than or equal to this value. Useful for
    /// "blocks since I last looked." Omit to return all events.
    #[serde(default)]
    pub since: Option<f64>,
}

// ── Basis violation clusters ──────────────────────────────────────────

fn default_min_cluster_size() -> usize {
    3
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct BasisViolationClustersRequest {
    /// Absolute path to the basis.yaml spec file.
    pub spec_path: String,
    /// Absolute path to the codebase root to check. Defaults to the
    /// directory containing the spec file if omitted.
    #[serde(default)]
    pub root: Option<String>,
    /// Minimum number of violations of the same B-code in the same
    /// file before they count as a cluster. Defaults to 3 — small
    /// enough to surface real patterns, large enough to ignore
    /// noise from a single off-pattern statement.
    #[serde(default = "default_min_cluster_size")]
    pub min_cluster_size: usize,
}

// ── Tests ──────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    //! Roundtrip tests for every MCP tool DTO.
    //!
    //! These use the exact JSON a real MCP client would send in a
    //! `tools/call` `arguments` field. If rmcp ever changes how it
    //! invokes `serde_json::from_value` or `schemars` ever drifts,
    //! these tests catch the break before it reaches production.

    use super::*;

    #[test]
    fn basis_check_request_minimal() {
        let json = serde_json::json!({ "spec_path": "/tmp/basis.yaml" });
        let req: BasisCheckRequest = serde_json::from_value(json).unwrap();
        assert_eq!(req.spec_path, "/tmp/basis.yaml");
        assert_eq!(req.root, None);
    }

    #[test]
    fn basis_check_request_with_root() {
        let json = serde_json::json!({
            "spec_path": "/tmp/basis.yaml",
            "root": "/tmp/project"
        });
        let req: BasisCheckRequest = serde_json::from_value(json).unwrap();
        assert_eq!(req.root.as_deref(), Some("/tmp/project"));
    }

    #[test]
    fn basis_check_request_rejects_missing_spec_path() {
        let json = serde_json::json!({ "root": "/tmp/project" });
        assert!(serde_json::from_value::<BasisCheckRequest>(json).is_err());
    }

    #[test]
    fn basis_spec_summary_request_roundtrip() {
        let json = serde_json::json!({ "spec_path": "/some/basis.yaml" });
        let req: BasisSpecSummaryRequest = serde_json::from_value(json).unwrap();
        assert_eq!(req.spec_path, "/some/basis.yaml");
    }

    #[test]
    fn idiom_infer_request_roundtrip() {
        let json = serde_json::json!({ "dir": "/src" });
        let req: IdiomInferRequest = serde_json::from_value(json).unwrap();
        assert_eq!(req.dir, "/src");
    }

    #[test]
    fn idiom_check_request_roundtrip() {
        let json = serde_json::json!({ "file": "/src/main.rs" });
        let req: IdiomCheckRequest = serde_json::from_value(json).unwrap();
        assert_eq!(req.file, "/src/main.rs");
    }

    #[test]
    fn idiom_context_request_roundtrip() {
        let json = serde_json::json!({ "dir": "/src" });
        let req: IdiomContextRequest = serde_json::from_value(json).unwrap();
        assert_eq!(req.dir, "/src");
    }

    #[test]
    fn feedback_evaluate_request_roundtrip() {
        let json = serde_json::json!({ "tool_name": "Bash" });
        let req: FeedbackEvaluateRequest = serde_json::from_value(json).unwrap();
        assert_eq!(req.tool_name, "Bash");
    }

    #[test]
    fn feedback_status_request_accepts_empty_object() {
        // The status tool takes no arguments — clients send {}.
        let json = serde_json::json!({});
        let _req: FeedbackStatusRequest = serde_json::from_value(json).unwrap();
    }

    #[test]
    fn feedback_blocks_request_defaults_when_empty() {
        let req: FeedbackBlocksRequest = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(req.limit, 50);
        assert_eq!(req.since, None);
    }

    #[test]
    fn feedback_blocks_request_accepts_filters() {
        let req: FeedbackBlocksRequest = serde_json::from_value(serde_json::json!({
            "limit": 10,
            "since": 1700000000.0,
        }))
        .unwrap();
        assert_eq!(req.limit, 10);
        assert_eq!(req.since, Some(1700000000.0));
    }

    #[test]
    fn basis_violation_clusters_request_defaults_min_size() {
        let req: BasisViolationClustersRequest = serde_json::from_value(serde_json::json!({
            "spec_path": "/tmp/basis.yaml",
        }))
        .unwrap();
        assert_eq!(req.min_cluster_size, 3);
        assert_eq!(req.root, None);
    }

    #[test]
    fn basis_violation_clusters_request_accepts_overrides() {
        let req: BasisViolationClustersRequest = serde_json::from_value(serde_json::json!({
            "spec_path": "/tmp/basis.yaml",
            "root": "/tmp/proj",
            "min_cluster_size": 5,
        }))
        .unwrap();
        assert_eq!(req.min_cluster_size, 5);
        assert_eq!(req.root.as_deref(), Some("/tmp/proj"));
    }

    #[test]
    fn schemars_generates_schema_for_basis_check_request() {
        // rmcp uses schemars to derive tool inputSchemas. If the derive
        // ever breaks, rmcp's tool_router macro silently omits the tool.
        // This test verifies the schema generation path still works.
        let schema = rmcp::schemars::schema_for!(BasisCheckRequest);
        let json = serde_json::to_value(&schema).unwrap();
        assert_eq!(json["title"], "BasisCheckRequest");
        assert!(json["properties"]["spec_path"].is_object());
    }

    #[test]
    fn schemars_generates_schema_for_feedback_evaluate_request() {
        let schema = rmcp::schemars::schema_for!(FeedbackEvaluateRequest);
        let json = serde_json::to_value(&schema).unwrap();
        assert_eq!(json["title"], "FeedbackEvaluateRequest");
        assert!(json["required"]
            .as_array()
            .unwrap()
            .contains(&serde_json::Value::String("tool_name".to_string())));
    }
}
