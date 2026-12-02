//! Shared fixtures for the ported Go tests (`manager_test.go`).

use anyhow::{bail, Result};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use vsm_core::paths::Paths;
use vsm_mcpserver::server::CancellationToken;

use crate::context::Context;
use crate::manager::Manager;
use crate::model::{Driver, Instance, Request};

#[derive(Default)]
pub(crate) struct FakeDriver {
    pub active: Mutex<String>,
    pub events: Mutex<Vec<String>>,
    pub fail: Mutex<String>,
    pub cancel: Mutex<Option<CancellationToken>>,
    /// Cancels the request while stopping, as if the client died mid-shutdown.
    pub cancel_on_stop: Mutex<bool>,
    /// Time a cancelled stop takes to finish shutting down.
    pub slow_stop: Mutex<std::time::Duration>,
}

impl Driver for FakeDriver {
    fn running(&self, _: &Manager, _: &Context, i: &Instance) -> Result<bool> {
        Ok(*self.active.lock().unwrap() == i.version)
    }
    fn start(&self, m: &Manager, ctx: &Context, i: &mut Instance) -> Result<()> {
        if let Some(err) = ctx.err() {
            return Err(err);
        }
        self.events
            .lock()
            .unwrap()
            .push(format!("start {}", i.version));
        m.credentials(i)?;
        let version = i.version.clone();
        let v = i.current_mut();
        v.allocated = true;
        v.image_id = format!(
            "sha256:{}",
            hex::encode(<sha2::Sha256 as sha2::Digest>::digest(version.as_bytes()))
        );
        v.actual_version = format!("{version}.1");
        m.save_version(i)?;
        *self.active.lock().unwrap() = version.clone();
        if *self.fail.lock().unwrap() == version {
            if let Some(cancel) = self.cancel.lock().unwrap().as_ref() {
                cancel.cancel();
                return Err(ctx.err().unwrap());
            }
            bail!("simulated startup failure");
        }
        i.current_mut().initialized = true;
        m.save_version(i)
    }
    fn stop(&self, _: &Manager, ctx: &Context, i: &Instance) -> Result<()> {
        self.events
            .lock()
            .unwrap()
            .push(format!("stop {}", i.version));
        {
            let mut active = self.active.lock().unwrap();
            if *active == i.version {
                active.clear();
            }
        }
        if std::mem::take(&mut *self.cancel_on_stop.lock().unwrap()) {
            if let Some(cancel) = self.cancel.lock().unwrap().as_ref() {
                cancel.cancel();
            }
            std::thread::sleep(*self.slow_stop.lock().unwrap());
            if let Some(err) = ctx.err() {
                return Err(err);
            }
        }
        Ok(())
    }
    fn logs(&self, _: &Manager, _: &Context, _: &Instance) -> Result<String> {
        Ok("sample log".into())
    }
    fn exec(&self, _: &Manager, _: &Context, _: &Instance, _: &[String]) -> Result<String> {
        Ok("1".into())
    }
}

pub(crate) fn plain_manager() -> (TempDir, Manager) {
    let dir = tempfile::tempdir().unwrap();
    let m = Manager::new(Paths {
        root: dir.path().to_path_buf(),
        ..Paths::default()
    });
    (dir, m)
}

pub(crate) fn fake_manager() -> (TempDir, Manager, Arc<FakeDriver>) {
    let (dir, mut m) = plain_manager();
    let f = Arc::new(FakeDriver::default());
    let driver = f.clone();
    m.driver_factory = Some(Arc::new(move |_| driver.clone()));
    (dir, m, f)
}

pub(crate) fn configure_test(m: &Manager) {
    m.use_(
        &Context::background(),
        Request {
            name: "dev".into(),
            engine: "postgres".into(),
            backend: "docker".into(),
            version: "17".into(),
            port: 15432,
        },
    )
    .unwrap();
}

pub(crate) fn request(name: &str, engine: &str, version: &str) -> Request {
    Request {
        name: name.into(),
        engine: engine.into(),
        version: version.into(),
        ..Request::default()
    }
}

pub(crate) fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}
