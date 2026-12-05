# stickshift-web

Run a Stick Shift Engine game in a web page: a `<canvas>`, WebGPU and the browser's frame loop.

## Responsibility

`start(canvas, game, WebConfig)` runs a `Game` in a canvas. It needs WebGPU in the browser.

- **Rendering:** `stickshift-render-web`'s `WebGpuRenderer`, drawing into the canvas.
- **The loop:** the platform-free `Session` every host drives, once per `requestAnimationFrame`, on
  the page's clock.
- **The view:** the canvas's size in device pixels, scaled by the render scale. It follows the page
  as the canvas's size or the device pixel ratio changes.
- **Keys:** the canvas is made focusable and takes the keyboard when clicked. Keys are mapped by
  position (`KeyboardEvent.code`), so WASD stays put on any layout. The game's keys do not scroll
  the page.
- **The pointer:** a mouse or a pen is the mouse. The right button opens no context menu.
- **Touch:** every finger is a touch (`InputState::touches`), by its `pointerId`, from down to up
  (or cancel). The first finger is the mouse as well, so a tap clicks.
- **Focus:** a blur or a hidden tab releases held input. A hidden tab also restarts the clock.
- **Sound:** the device opens at the player's first real key, click or tap (`navigator.userActivation`),
  the earliest a page may start sound. Loops the game started before then begin with it.
- **Graphics settings:** saved in `localStorage`, under the keys every host uses.
- **Exiting:** `EngineCtx::request_exit` stops the loop. `Running::stop` does too, and frees the game.

A page has no filesystem: fetch a game's files with `fetch_bytes` before `start`. Then load them
from bytes in its init (`Audio::load_bytes`, `stickshift_assets::import_slice`).

## Use

Built for `wasm32-unknown-unknown`, with `wasm-bindgen` for the page's glue:

```rust,ignore
use stickshift_web::{start, WebConfig};
use wasm_bindgen::prelude::*;

#[wasm_bindgen(start)]
async fn main() -> Result<(), JsValue> {
    let canvas = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.get_element_by_id("game"))
        .and_then(|element| element.dyn_into().ok())
        .ok_or("no <canvas id=\"game\">")?;
    start(canvas, MyGame::default(), WebConfig::default())
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}
```

Give the canvas its size in CSS. The host sizes its drawing buffer.

## Tests

The key, button and view mapping are platform-free, so their tests run anywhere:

```text
cargo test -p stickshift-web
```

The host's own tests (`tests/browser.rs`) run in headless Chrome through ChromeDriver. Use the
`wasm-bindgen-test-runner` that matches `Cargo.lock`'s `wasm-bindgen`:

```text
CHROMEDRIVER=/path/to/chromedriver \
CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER=wasm-bindgen-test-runner \
    cargo test -p stickshift-web --target wasm32-unknown-unknown --test browser
```

They cover:

- frames, and the drawable's size;
- the keys, the pointer and blur;
- resizing;
- settings applied and kept in `localStorage`;
- exiting, and stopping, which frees the game;
- sound held until a real gesture;
- `fetch_bytes`;
- a lit, shadowed, textured scene's pixels.

`webdriver.json` turns WebGPU on in headless Chrome. Without WebGPU the rendering tests skip. Set
`STICKSHIFT_REQUIRE_GPU=1` at build time to make that a failure, as CI does: it runs them on macOS,
where Chrome's WebGPU has the runner's Metal device. Chrome's software adapter (SwiftShader) hands
out adapters too unreliably to test against.

## Dependencies

`stickshift-core` (without `windowed`) and, on wasm32, `stickshift-render-web`, `wasm-bindgen`,
`wasm-bindgen-futures`, `js-sys` and `web-sys`. No `wgpu` of its own, and no winit.
