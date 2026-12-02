//! Port of `internal/updater/progress.go` (piece 10).

use crate::Client;
use serde::Serialize;
use std::sync::Arc;

fn zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Progress {
    pub stage: &'static str,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub asset: String,
    pub downloaded: u64,
    pub total: u64,
    pub overall_downloaded: u64,
    pub overall_total: u64,
    pub bytes_per_second: f64,
    #[serde(skip_serializing_if = "zero")]
    pub attempt: usize,
    #[serde(skip_serializing_if = "zero")]
    pub file_index: usize,
    #[serde(skip_serializing_if = "zero")]
    pub file_count: usize,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub source: &'static str,
    #[serde(skip_serializing_if = "zero")]
    pub connections: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub network: String,
}

#[derive(Clone, Default)]
pub(crate) struct Operation {
    pub asset: String,
    pub size: u64,
    pub file_index: usize,
    pub file_count: usize,
    pub total: u64,
    pub completed: u64,
    pub network: String,
}

impl Client {
    pub fn with_progress(mut self, callback: impl Fn(Progress) + Send + Sync + 'static) -> Self {
        self.progress = Some(Arc::new(callback));
        self
    }

    pub(crate) fn report(&self, op: &Operation, mut p: Progress) {
        if let Some(callback) = &self.progress {
            if p.asset.is_empty() {
                p.asset.clone_from(&op.asset);
            }
            if p.total == 0 {
                p.total = op.size;
            }
            p.file_index = op.file_index;
            p.file_count = op.file_count;
            p.network.clone_from(&op.network);
            p.overall_total = if op.total == 0 { p.total } else { op.total };
            p.overall_downloaded = if p.stage == "done" {
                p.overall_total
            } else {
                op.completed + p.downloaded
            };
            callback(p);
        }
    }

    pub(crate) fn stage(&self, op: &Operation, stage: &'static str) {
        self.report(
            op,
            Progress {
                stage,
                ..Progress::default()
            },
        );
    }
}
