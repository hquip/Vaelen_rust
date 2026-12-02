use reqwest::{StatusCode, Url};
use std::{cell::RefCell, collections::BTreeMap, io::Cursor, path::Path};
use tempfile::TempDir;

use crate::util::MetadataResponse;

type Handler = Box<dyn FnMut(&Url, bool) -> (u16, Vec<u8>)>;
thread_local! {
    static ENV: RefCell<BTreeMap<String, String>> = const { RefCell::new(BTreeMap::new()) };
    static HTTP: RefCell<Option<Handler>> = const { RefCell::new(None) };
}

pub(crate) fn test_env(key: &str) -> Option<String> {
    ENV.with_borrow(|env| env.get(key).cloned())
}

pub(crate) fn set_env(key: &str, value: &str) {
    ENV.with_borrow_mut(|env| env.insert(key.into(), value.into()));
}

pub(crate) fn environment() -> TempDir {
    let home = TempDir::new().unwrap();
    set_env("VSM_HOME", home.path().to_str().unwrap());
    set_env("VSM_MIRROR", "off");
    set_env("VSM_PROXY", "off");
    set_env("VSM_ALLOW_INSECURE_HTTP", "");
    home
}

pub(crate) fn fixture<T: Into<Vec<u8>>>(mut handler: impl FnMut(&Url, bool) -> (u16, T) + 'static) {
    HTTP.with_borrow_mut(|slot| {
        *slot = Some(Box::new(move |url, direct| {
            let (status, body) = handler(url, direct);
            (status, body.into())
        }))
    });
}

pub(crate) fn respond(url: &Url, direct: bool) -> Option<MetadataResponse> {
    HTTP.with_borrow_mut(|slot| {
        slot.as_mut().map(|handler| {
            let (status, body) = handler(url, direct);
            MetadataResponse {
                status: StatusCode::from_u16(status).unwrap(),
                body: Box::new(Cursor::new(body)),
            }
        })
    })
}

pub(crate) fn path_text(path: &Path) -> &str {
    path.to_str().unwrap()
}
