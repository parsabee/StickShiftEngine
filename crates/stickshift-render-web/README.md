# stickshift-render-web

The WebGPU implementation of Stick Shift Engine's render seam, over [`wgpu`](https://wgpu.rs).

## Responsibility

`WebGpuRenderer` implements `RenderDevice`, `FrameRecorder` and `ParticleSystem` from
`stickshift-render-api`, so a game renders in a browser canvas through the same seam it renders
through on Metal. Built for `wasm32-unknown-unknown` it drives the browser's WebGPU; built natively
it runs on wgpu's Metal backend, which is how its tests render offscreen.

It draws what the Metal backend (`stickshift-render`) draws:

- the gradient sky with its sun disc, rainbow and lightning;
- Blinn-Phong lighting with clear coat and emission, height fog, and the ACES tonemap;
- the sun's shadow map, with receiver-plane-biased 4×4 PCF;
- clustered point and spot lights;
- textured and vertex-coloured meshes, with mip chains built on upload;
- the 2D overlay, including SDF text;
- particles, spawned, moved and drawn on the GPU by two compute kernels and an instanced draw:
  additive and alpha, camera-facing, streaked or lying flat, bouncing off a floor (a browser
  whose WebGPU rejects their pipelines draws without them, and `particle_error` says why);
- all of it at 4× MSAA.

The frame's CPU decisions come from `stickshift-render-shared`, the same code the Metal backend
uses. The shaders in `shaders/` are a function-by-function port of
`stickshift-render/shaders/rasterization.metal`, so a change to the look changes both.

Not supported: `capture_frame` (it returns `false`), and GPU frame times.

## Use

```rust,no_run
# async fn demo() -> Result<(), stickshift_render_web::WebGpuError> {
use stickshift_render_web::WebGpuRenderer;

// In a browser: the canvas, as `wgpu::SurfaceTarget::Canvas(canvas)`.
// let renderer = WebGpuRenderer::new(wgpu::SurfaceTarget::Canvas(canvas), width, height).await?;

// Offscreen (native): read frames back with `read_pixels`.
let renderer = WebGpuRenderer::new_offscreen(640, 360).await?;
# let _ = renderer;
# Ok(())
# }
```

The constructors are `async` because WebGPU hands out its adapter and device asynchronously.

## Tests

```text
cargo test -p stickshift-render-web
```

- `tests/offscreen.rs`: the seam's contract (what is drawn, ignored, counted; growing past the
  starting buffers; settings; particles), on any GPU wgpu finds.
- `tests/parity.rs` (macOS): ten scenes (the last thirty frames of sparks, smoke and marks)
  rendered through both this backend and the Metal one, compared pixel by pixel. Set
  `STICKSHIFT_PARITY_DUMP=<dir>` to write both frames and their difference as PNGs.

Without a GPU the tests skip; `STICKSHIFT_REQUIRE_GPU=1` (set in CI) makes that a failure.

## Dependencies

`stickshift-math`, `stickshift-render-api`, `stickshift-render-shared` and `wgpu` (WebGPU, WGSL
and Metal only: no Vulkan, DX12 or GL). Built for wasm32 it has no `wgpu-core` and no Metal in its
tree, which CI checks.
