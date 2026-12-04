// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! Fetching a game's files: a page has no filesystem.

use std::fmt;

use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::Response;

/// Why [`fetch_bytes`] got no file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchError {
    /// The URL asked for.
    pub url: String,
    /// What went wrong: a network error, or the HTTP status.
    pub reason: String,
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "could not fetch {}: {}", self.url, self.reason)
    }
}

impl std::error::Error for FetchError {}

/// The bytes of the file at `url`, relative to the page.
///
/// A page has no filesystem, so a game fetches its files before it
/// [`start`](crate::start)s, keeps the bytes, and hands them to the loaders
/// that take bytes from its init: a sound to
/// [`Audio::load_bytes`](stickshift_core::Audio::load_bytes), a glTF scene to
/// `stickshift_assets::import_slice`.
///
/// # Errors
///
/// [`FetchError`] on a network error or an HTTP status other than 2xx.
pub async fn fetch_bytes(url: &str) -> Result<Vec<u8>, FetchError> {
    let fail = |reason: String| FetchError {
        url: url.to_owned(),
        reason,
    };
    let window = web_sys::window().ok_or_else(|| fail("there is no window".to_owned()))?;
    let response = JsFuture::from(window.fetch_with_str(url))
        .await
        .map_err(|error| fail(describe(&error)))?;
    let response: Response = response
        .dyn_into()
        .map_err(|_| fail("the answer was not a response".to_owned()))?;
    if !response.ok() {
        return Err(fail(format!(
            "HTTP {} {}",
            response.status(),
            response.status_text()
        )));
    }
    let body = response
        .array_buffer()
        .map_err(|error| fail(describe(&error)))?;
    let body = JsFuture::from(body)
        .await
        .map_err(|error| fail(describe(&error)))?;
    Ok(js_sys::Uint8Array::new(&body).to_vec())
}

/// A JavaScript error's message.
fn describe(error: &JsValue) -> String {
    error
        .dyn_ref::<js_sys::Error>()
        .map(|error| String::from(error.message()))
        .or_else(|| error.as_string())
        .unwrap_or_else(|| format!("{error:?}"))
}
