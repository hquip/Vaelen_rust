//! Cancellation and deadlines for database operations (Go `context.Context`).

use anyhow::{anyhow, Error};
use std::time::{Duration, Instant};
use vsm_mcpserver::server::CancellationToken;

#[derive(Clone, Default)]
pub struct Context {
    tokens: Vec<CancellationToken>,
    deadline: Option<Instant>,
}

impl Context {
    pub fn background() -> Self {
        Self::default()
    }

    /// Observes an existing cancellation token (e.g. an MCP request's).
    pub fn with_token(&self, token: CancellationToken) -> Self {
        let mut child = self.clone();
        child.tokens.push(token);
        child
    }

    pub fn with_cancel(&self) -> (Self, CancellationToken) {
        let token = CancellationToken::new();
        (self.with_token(token.clone()), token)
    }

    pub fn with_timeout(&self, timeout: Duration) -> Self {
        let mut child = self.clone();
        let deadline = Instant::now() + timeout;
        child.deadline = Some(child.deadline.map_or(deadline, |d| d.min(deadline)));
        child
    }

    pub fn err(&self) -> Option<Error> {
        if self.tokens.iter().any(CancellationToken::is_cancelled) {
            return Some(anyhow!("context canceled"));
        }
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            return Some(anyhow!("context deadline exceeded"));
        }
        None
    }

    /// Sleeps up to `duration`, returning early once the context is done.
    pub fn sleep(&self, duration: Duration) {
        let end = Instant::now() + duration;
        while self.err().is_none() {
            let now = Instant::now();
            if now >= end {
                return;
            }
            std::thread::sleep((end - now).min(Duration::from_millis(20)));
        }
    }
}
