//! Claude Code adapter: runs the developer's own `claude` CLI headlessly, so Subvisor
//! works on their existing login with no API key. See ADR-0002.

pub mod locate;
pub mod mapper;
mod process;

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;

use crate::{Adapter, AdapterError, RunContext};

#[derive(Debug, Clone)]
pub struct ClaudeCodeConfig {
    /// Explicit binary path; otherwise located via [`locate::find_claude`].
    pub binary: Option<PathBuf>,
    /// How long to wait after SIGINT before SIGKILL on cancel.
    pub kill_grace: Duration,
}

impl Default for ClaudeCodeConfig {
    fn default() -> Self {
        Self {
            binary: None,
            kill_grace: Duration::from_secs(3),
        }
    }
}

pub struct ClaudeCodeAdapter {
    cfg: ClaudeCodeConfig,
}

impl ClaudeCodeAdapter {
    pub fn new(cfg: ClaudeCodeConfig) -> Self {
        Self { cfg }
    }
}

#[async_trait]
impl Adapter for ClaudeCodeAdapter {
    fn provider(&self) -> &'static str {
        "claude-code"
    }

    async fn run(&self, ctx: RunContext) -> Result<(), AdapterError> {
        process::run(&self.cfg, ctx).await
    }
}
