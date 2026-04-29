//! Coalition — one MCP server exposing Basis, Idiom, and Feedback tools.
//!
//! Hands layer (IO shell): owns the stdio transport and the lifetime
//! of the MCP session. Coalition itself is stateless — Feedback's
//! per-session pressure state lives on disk under
//! `~/.claude/feedback-state/<session>.json`, written by the
//! `feedback-hook` PreToolUse hook binary on every tool call. The MCP
//! feedback tools read that file but never write to it.

use rmcp::{ServiceExt, transport::stdio};

mod schema;
mod tools;

use tools::Coalition;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // MCP uses stdout for protocol messages — all logs MUST go to stderr.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    tracing::info!("coalition MCP server starting on stdio");

    let coalition = Coalition::new();

    let service = coalition.serve(stdio()).await.inspect_err(|e| {
        tracing::error!("failed to start MCP service: {e}");
    })?;

    service.waiting().await?;
    Ok(())
}
