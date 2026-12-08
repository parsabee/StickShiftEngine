// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! Run a Stick Shift Engine game in a web page.
//!
//! `start` takes a `<canvas>` and a [`Game`](stickshift_core::Game) and runs
//! it there. The pieces:
//!
//! - **Rendering** is `stickshift-render-web`'s WebGPU backend, drawing into
//!   the canvas.
//! - **The loop** is the same platform-free
//!   [`Session`](stickshift_core::Session) every host drives, once per
//!   `requestAnimationFrame` on the page's clock.
//! - **The view** is the canvas's size in device pixels, followed as the page
//!   lays it out again or moves to a display of another density.
//! - **Input**: the canvas takes the keyboard when clicked, and keys are mapped
//!   by position ([`key_from_code`]). A mouse or a pen is the mouse
//!   ([`button_from_index`]); every finger is a touch
//!   ([`InputState::touches`](stickshift_core::InputState::touches)), and the
//!   first is the mouse as well, so a tap clicks.
//! - **Sound** starts at the player's first key, click or tap, the earliest a page
//!   may start it; what the game asked for before then starts with it.
//! - **Graphics settings** persist in `localStorage`, under the keys every
//!   host uses.
//!
//! A page has no filesystem: a game fetches its files (`fetch_bytes`) before
//! it starts and loads them from bytes.
//!
//! # Example
//!
//! Built for `wasm32-unknown-unknown` (with `wasm-bindgen` for the page's
//! glue), in the page's entry point:
//!
//! ```rust,ignore
//! use stickshift_web::{start, WebConfig};
//! use wasm_bindgen::prelude::*;
//!
//! #[wasm_bindgen(start)]
//! async fn main() -> Result<(), JsValue> {
//!     let canvas = web_sys::window()
//!         .and_then(|window| window.document())
//!         .and_then(|document| document.get_element_by_id("game"))
//!         .and_then(|element| element.dyn_into().ok())
//!         .ok_or("no <canvas id=\"game\">")?;
//!     let music = stickshift_web::fetch_bytes("music.wav").await?;
//!     start(canvas, MyGame::new(music), WebConfig::default())
//!         .await
//!         .map_err(|error| error.to_string())?;
//!     Ok(())
//! }
//! ```
//!
//! # Where it builds
//!
//! The host (`start`, `Running`, `WebConfig`, `fetch_bytes`) exists on wasm32
//! only. Built natively, this crate is its
//! platform-free part, the key, button and view mapping, so its tests run on
//! any machine; the host's own tests run in a browser (`tests/browser.rs`).

#![deny(missing_docs)]

mod input;
mod view;

#[cfg(target_arch = "wasm32")]
mod fetch;
#[cfg(target_arch = "wasm32")]
mod host;

pub use input::{button_from_index, key_from_code};
pub use view::{capped_ratio, timestamp_ns, view_for};

#[cfg(target_arch = "wasm32")]
pub use fetch::{fetch_bytes, FetchError};
#[cfg(target_arch = "wasm32")]
pub use host::{start, Running, StartError, WebConfig};
