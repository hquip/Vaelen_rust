//! Port of `internal/netcfg` from hquip/Vaelen. See docs/PORTING.md for piece ownership.

pub mod automatic;
#[cfg(target_os = "macos")]
pub mod automatic_darwin;
#[cfg(not(any(windows, target_os = "macos")))]
pub mod automatic_other;
#[cfg(windows)]
pub mod automatic_windows;
pub mod logging;
pub mod proxy;

pub use automatic::{route_for_url, Route};
pub use proxy::{
    client, describe, direct_client, normalize, proxy_file, proxy_setting, system_proxy_env,
    transport, validate_url, Client, Method, Request, RequestBuilder, Response,
};

#[cfg(test)]
mod test_env {
    use std::{
        env,
        ffi::OsString,
        sync::{Mutex, MutexGuard},
    };
    use tempfile::TempDir;

    static ENV: Mutex<()> = Mutex::new(());
    const KEYS: &[&str] = &[
        "VSM_HOME",
        "VSM_LOG_LEVEL",
        "VSM_PROXY",
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
        "VSM_ALLOW_INSECURE_HTTP",
    ];

    pub(crate) struct TestEnv {
        _guard: MutexGuard<'static, ()>,
        pub(crate) home: TempDir,
        prior: Vec<Option<OsString>>,
    }

    impl TestEnv {
        pub(crate) fn new() -> Self {
            let guard = ENV.lock().unwrap_or_else(|error| error.into_inner());
            let home = tempfile::tempdir().unwrap();
            let prior = KEYS.iter().map(env::var_os).collect();
            for key in KEYS {
                env::remove_var(key);
            }
            env::set_var("VSM_HOME", home.path());
            env::set_var("VSM_LOG_LEVEL", "off");
            Self {
                _guard: guard,
                home,
                prior,
            }
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            for (key, value) in KEYS.iter().zip(&self.prior) {
                if let Some(value) = value {
                    env::set_var(key, value);
                } else {
                    env::remove_var(key);
                }
            }
        }
    }
}
