//! Hands layer: the MCP server struct and its tool-router impl block.
//!
//! All seven tools are bound here. Each tool method is a thin dispatcher
//! that validates inputs, calls the matching adapter in the submodules,
//! and wraps the result in a `CallToolResult`. Business logic lives in
//! the adapters (`basis_tools`, `idiom_tools`, `feedback_tools`), not here.
//!
//! Coalition holds no Feedback Governor state — the Governor lives on
//! disk under `~/.claude/feedback-state/<session>.json`, written by the
//! `feedback-hook` binary that fires automatically before every tool
//! call. The MCP feedback tools are pure readers over that state file.
//! See `feedback_tools.rs` for the anti-drift rationale.

use rmcp::{
    ErrorData as McpError, ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::*,
    tool, tool_handler, tool_router,
};

use crate::schema::{
    BasisCheckRequest, BasisSpecSummaryRequest, BasisViolationClustersRequest,
    FeedbackBlocksRequest, FeedbackEvaluateRequest, FeedbackStatusRequest, IdiomCheckRequest,
    IdiomContextRequest, IdiomInferRequest,
};

mod basis_tools;
mod feedback_tools;
mod idiom_tools;

/// The MCP server. Cloneable because rmcp requires `Clone` for handlers.
/// Coalition is now stateless — feedback state lives on disk, owned by
/// the harness-side hook binary, so there is nothing to share between
/// clones.
#[derive(Clone)]
pub struct Coalition {
    tool_router: ToolRouter<Coalition>,
}

#[tool_router]
impl Coalition {
    pub fn new() -> Self {
        Self {
            tool_router: Self::tool_router(),
        }
    }

    // ── Basis tools ────────────────────────────────────────────────

    #[tool(
        description = "Run all four Basis checks (placement, values, completeness, purity) against a codebase. Returns a CheckResult JSON with structured violations including code (B001-B004), file, line, and message."
    )]
    async fn basis_check(
        &self,
        Parameters(req): Parameters<BasisCheckRequest>,
    ) -> Result<CallToolResult, McpError> {
        let result = tokio::task::spawn_blocking(move || {
            basis_tools::run_all_checks(&req.spec_path, req.root.as_deref())
        })
        .await
        .map_err(|e| McpError::internal_error(format!("task join failed: {e}"), None))?
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        let json = serde_json::to_string_pretty(&result)
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        Ok(CallToolResult::success(vec![Content::text(json)]))
    }

    #[tool(
        description = "Load a basis.yaml spec and return its full contents as JSON — layers, depends_on graph, and axis configuration. Useful for understanding the architectural constraints of a codebase before writing code."
    )]
    async fn basis_spec_summary(
        &self,
        Parameters(req): Parameters<BasisSpecSummaryRequest>,
    ) -> Result<CallToolResult, McpError> {
        let value = tokio::task::spawn_blocking(move || basis_tools::load_spec_json(&req.spec_path))
            .await
            .map_err(|e| McpError::internal_error(format!("task join failed: {e}"), None))?
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        let json = serde_json::to_string_pretty(&value)
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        Ok(CallToolResult::success(vec![Content::text(json)]))
    }

    #[tool(
        description = "Group Basis violations by (code, file) and return clusters of ≥ min_cluster_size hits, sorted by count descending. A cluster is a pattern — usually worth fixing as a whole rather than line-by-line. Point violations (single hits in a file) are filtered out so the agent can focus on the biggest shapes first. Defaults: min_cluster_size=3."
    )]
    async fn basis_violation_clusters(
        &self,
        Parameters(req): Parameters<BasisViolationClustersRequest>,
    ) -> Result<CallToolResult, McpError> {
        let report = tokio::task::spawn_blocking(move || {
            basis_tools::find_clusters(
                &req.spec_path,
                req.root.as_deref(),
                req.min_cluster_size,
            )
        })
        .await
        .map_err(|e| McpError::internal_error(format!("task join failed: {e}"), None))?
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        let json = serde_json::to_string_pretty(&report)
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        Ok(CallToolResult::success(vec![Content::text(json)]))
    }

    // ── Idiom tools ────────────────────────────────────────────────

    #[tool(
        description = "Infer the local naming conventions of a directory by analysing sibling files. Returns an array of NamingPattern with role, kind (prefix/suffix/casing), confidence, and evidence."
    )]
    async fn idiom_infer(
        &self,
        Parameters(req): Parameters<IdiomInferRequest>,
    ) -> Result<CallToolResult, McpError> {
        let value = tokio::task::spawn_blocking(move || idiom_tools::infer(&req.dir))
            .await
            .map_err(|e| McpError::internal_error(format!("task join failed: {e}"), None))?
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        let json = serde_json::to_string_pretty(&value)
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        Ok(CallToolResult::success(vec![Content::text(json)]))
    }

    #[tool(
        description = "Check a source file against its siblings' inferred naming conventions. Returns an object `{deviations: [...], total: N}` — each deviation has an I-code (I001-I004), file, line, name, role, expected pattern, and a human message. `total: 0` means the file is compliant."
    )]
    async fn idiom_check(
        &self,
        Parameters(req): Parameters<IdiomCheckRequest>,
    ) -> Result<CallToolResult, McpError> {
        let value = tokio::task::spawn_blocking(move || idiom_tools::check(&req.file))
            .await
            .map_err(|e| McpError::internal_error(format!("task join failed: {e}"), None))?
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        let json = serde_json::to_string_pretty(&value)
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        Ok(CallToolResult::success(vec![Content::text(json)]))
    }

    #[tool(
        description = "Generate an AI-friendly markdown summary of a directory's naming conventions. Suitable for injection into an agent's system prompt before writing code in that directory."
    )]
    async fn idiom_context(
        &self,
        Parameters(req): Parameters<IdiomContextRequest>,
    ) -> Result<CallToolResult, McpError> {
        let markdown = tokio::task::spawn_blocking(move || idiom_tools::context(&req.dir))
            .await
            .map_err(|e| McpError::internal_error(format!("task join failed: {e}"), None))?
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        Ok(CallToolResult::success(vec![Content::text(markdown)]))
    }

    // ── Feedback tools (read-only over hook-owned state) ──────────
    //
    // Both feedback tools read from `~/.claude/feedback-state/<id>.json`,
    // the per-session snapshot the `feedback-hook` binary persists on
    // every PreToolUse. Coalition itself owns no Governor — the agent
    // observes pressure but cannot mutate it. See feedback_tools.rs.

    #[tool(
        description = "Evaluate the Feedback Governor's pressure state against a proposed tool call. Reads the per-session snapshot persisted by the feedback-hook binary on disk and returns a GovernorVerdict with decision (Allow/Deny/Modify), the PressureSnapshot, and the composite stress. Strictly read-only — pressure is recorded automatically by the PreToolUse hook, not by this tool."
    )]
    async fn feedback_evaluate(
        &self,
        Parameters(req): Parameters<FeedbackEvaluateRequest>,
    ) -> Result<CallToolResult, McpError> {
        // Disk read happens inside spawn_blocking so we never stall
        // the rmcp tokio runtime on a slow filesystem.
        let verdict =
            tokio::task::spawn_blocking(move || feedback_tools::evaluate(&req.tool_name))
                .await
                .map_err(|e| McpError::internal_error(format!("task join failed: {e}"), None))?;

        let json = serde_json::to_string_pretty(&verdict)
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        Ok(CallToolResult::success(vec![Content::text(json)]))
    }

    #[tool(
        description = "Report the current session's raw pressure snapshot: per-channel values [context, latency, error, progress, repetition], cumulative cost, and time of last tool call. Use this to answer 'where am I in pressure space' without simulating a specific tool. Also reports state_file_present:false on a fresh session that has not yet had its first PreToolUse."
    )]
    async fn feedback_status(
        &self,
        Parameters(_req): Parameters<FeedbackStatusRequest>,
    ) -> Result<CallToolResult, McpError> {
        let status = tokio::task::spawn_blocking(feedback_tools::status)
            .await
            .map_err(|e| McpError::internal_error(format!("task join failed: {e}"), None))?;

        let json = serde_json::to_string_pretty(&status)
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        Ok(CallToolResult::success(vec![Content::text(json)]))
    }

    #[tool(
        description = "List historical block events (Modify/Deny verdicts) from the feedback-hook's append-only telemetry log. Returns the most recent `limit` events (newest first), optionally filtered to events whose ts is ≥ `since` (Unix epoch seconds). Each event carries tool_name, decision, reason, the pressure channel values at the moment of the block, and cumulative cost — enough to review calibration after the fact. Read-only over the hook-owned log; if the log is missing (no blocks yet this install) the response has log_present:false and an empty list."
    )]
    async fn feedback_blocks(
        &self,
        Parameters(req): Parameters<FeedbackBlocksRequest>,
    ) -> Result<CallToolResult, McpError> {
        let report = tokio::task::spawn_blocking(move || {
            feedback_tools::list_blocks(req.limit, req.since)
        })
        .await
        .map_err(|e| McpError::internal_error(format!("task join failed: {e}"), None))?;

        let json = serde_json::to_string_pretty(&report)
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        Ok(CallToolResult::success(vec![Content::text(json)]))
    }
}

#[tool_handler]
impl ServerHandler for Coalition {
    fn get_info(&self) -> ServerInfo {
        // Both `ServerInfo` and `Implementation` are `#[non_exhaustive]`
        // in rmcp, so we build from `Default` and mutate the public fields.
        let mut info = ServerInfo::default();
        info.protocol_version = ProtocolVersion::V_2024_11_05;
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        info.server_info.name = "coalition".to_string();
        info.server_info.version = env!("CARGO_PKG_VERSION").to_string();
        info.instructions = Some(
            "Coalition exposes three governance tools at three scales: \
             Basis (architectural constraints), Idiom (local naming \
             conventions), and Feedback (session stability pressure). \
             Use basis_spec_summary and idiom_context before writing code \
             in a governed codebase. Use feedback_status to check current \
             pressure and feedback_evaluate before expensive operations. \
             Pressure is recorded automatically by the PreToolUse hook on \
             every tool call — you do not record it yourself, and the \
             feedback tools are strictly read-only."
                .to_string(),
        );
        info
    }
}
