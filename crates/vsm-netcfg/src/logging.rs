//! Port of `internal/netcfg/logging.go` (piece 1).

use reqwest::{Method, StatusCode};
use serde_json::json;
use std::{fmt, time::Instant};
use url::Url;
use vsm_logging::{record, Fields};

pub(crate) fn round_trip<T, E: fmt::Display>(
    method: &Method,
    url: &Url,
    execute: impl FnOnce() -> Result<T, E>,
    status: impl FnOnce(&T) -> StatusCode,
) -> Result<T, E> {
    let start = Instant::now();
    let response = execute();
    let mut fields = Fields::from([
        ("method".into(), json!(method.as_str())),
        ("url".into(), json!(url.as_str())),
        (
            "duration_ms".into(),
            json!(start.elapsed().as_millis() as u64),
        ),
    ]);
    let level = match response.as_ref().map(status) {
        Ok(status) => {
            fields.insert("status".into(), json!(status.as_u16()));
            if status.as_u16() >= 400 {
                "warn"
            } else {
                "debug"
            }
        }
        Err(error) => {
            fields.insert("error".into(), json!(error.to_string()));
            "warn"
        }
    };
    record(level, "network", "http.request", fields);
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_env::TestEnv;
    use reqwest::blocking::Request;

    #[test]
    fn network_diagnostics_exclude_credentials_headers_and_body() {
        let _env = TestEnv::new();
        std::env::set_var("VSM_LOG_LEVEL", "debug");
        let url =
            Url::parse("https://private-user:private-password@example.org/api?token=private-query")
                .unwrap();
        let mut request = Request::new(Method::POST, url.clone());
        request.headers_mut().insert(
            reqwest::header::AUTHORIZATION,
            reqwest::header::HeaderValue::from_static("Bearer private-header"),
        );
        *request.body_mut() = Some("private-body".into());
        let response = round_trip(
            request.method(),
            &url,
            || {
                assert_eq!(request.headers()["Authorization"], "Bearer private-header");
                assert_eq!(
                    request.body().unwrap().as_bytes(),
                    Some(b"private-body".as_slice())
                );
                Ok::<_, std::io::Error>(StatusCode::FORBIDDEN)
            },
            |status| *status,
        )
        .unwrap();
        assert_eq!(response, StatusCode::FORBIDDEN);
        let snapshot = vsm_logging::default().unwrap().read(100, "").unwrap();
        assert_eq!(snapshot.entries.len(), 1);
        assert_eq!(snapshot.entries[0].level, "warn");
        assert_eq!(snapshot.entries[0].fields["status"], 403);
        assert!(!serde_json::to_string(&snapshot)
            .unwrap()
            .contains("private-"));
    }
}
