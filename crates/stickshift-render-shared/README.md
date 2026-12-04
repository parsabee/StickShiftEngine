# stickshift-render-shared

The platform-free CPU side of Stick Shift Engine's renderers.

## Responsibility

Everything a render backend decides on the CPU, with no GPU API: which lights reach which
screen cluster, where the sun's shadow frustum sits, how many particles each emitter spawns
this frame, and the exact byte layout of every vertex and uniform the shaders read. A backend
crate below the render seam (`stickshift-render`, on Metal) depends on this crate and adds its
own GPU API. Every backend therefore makes the same decisions, and the decisions are tested
without a GPU.

| Module | What it decides |
|---|---|
| `lights` | Bins a frame's point and spot lights into 16 × 9 × 24 screen clusters, and lays them out for the shaders |
| `shadow` | Fits the sun's shadow frustum to the camera; the shadow distance and map size the settings pick |
| `particles` | Schedules emission (rates, bursts, trails along an emitter's path) and lays out emitters and spawn batches |
| `vertex` | The vertex and uniform structs, byte for byte as the shaders read them, and the uniform ring's stride |
| `deindex` | Expands an indexed mesh into the flat vertex list the backends draw |
| `registry` | Generational handle tables, so a stale handle is a defined no-op, never a wrong resource |

`stickshift-render` re-exports each module under its own name, so `stickshift_render::lights`
and the rest resolve as they did before this crate existed.

## Dependencies

`stickshift-math` and `stickshift-render-api` only. CI fails if `metal` ever enters this
crate's dependency tree, and the crate builds for wasm32.
