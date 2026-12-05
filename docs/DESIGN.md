# Stick Shift Engine — Design & Diagrams

A visual walkthrough of the architecture: component structure, UML class diagrams of the
key contracts, and sequence diagrams of the runtime flows. The authoritative *constraints*
live in [ARCHITECTURE.md](ARCHITECTURE.md); this document shows how the pieces fit and move.
Diagrams are [Mermaid](https://mermaid.js.org/) (rendered inline by GitHub).

> Scope: reflects the engine as of v0.1.0-alpha.2, including `stickshift-assets`/`stickshift-render`
> texturing, the look stack and shadows.

---

## 1. System layers

The game only ever talks to the engine's public API. Everything Metal lives **below the render
seam**; nothing above it may import `metal`.

```mermaid
graph TD
    subgraph Game["Game (its own crate)"]
        CR["CarRunner : Game"]
    end
    WEBHOST["stickshift-web — a game in a page's canvas"]
    subgraph Core["stickshift-core — lifecycle & loop"]
        LOOP["driver::Loop + drive_frame<br/>(fixed timestep)"]
        CTX["EngineCtx"]
        GAME["Game trait"]
    end
    subgraph Sim["Simulation crates"]
        SCENE["stickshift-scene<br/>World + PhysicsWorld + streaming"]
        ECS["stickshift-ecs (hecs)"]
        PHYS["stickshift-physics (rapier3d)"]
        CAM["stickshift-camera"]
        ASSETS["stickshift-assets (glTF)"]
        AUDIO["stickshift-audio (kira)"]
        PERF["stickshift-perf"]
        MATH["stickshift-math (glam)"]
    end
    SEAM["stickshift-render-api — RenderDevice / FrameRecorder<br/>◄ the seam: no Metal above this line ►"]
    subgraph Backend["Below the seam"]
        REND["stickshift-render — MetalRenderer"]
        METAL["metal / Metal.framework"]
        WEB["stickshift-render-web — WebGpuRenderer"]
        WGPU["wgpu / WebGPU"]
    end

    CR -->|implements| GAME
    CR -->|drives| LOOP
    LOOP --> CTX
    CTX --> SCENE & CAM & PERF
    CTX -->|"dyn Renderer"| SEAM
    SCENE --> ECS & PHYS
    ASSETS -->|"MeshData / TextureData"| SEAM
    CR -.->|"builds the backend, injects it"| REND
    REND -->|implements| SEAM
    REND --> METAL
    WEB -->|implements| SEAM
    WEB --> WGPU
    WEBHOST -->|"drives the Session"| LOOP
    WEBHOST -.->|"builds for the canvas"| WEB
    ECS & PHYS & CAM & ASSETS & SCENE --> MATH

    classDef seam fill:#fde,stroke:#a05,stroke-width:2px;
    class SEAM seam;
```

A game's **binary** is the only thing that both implements `Game` *and* constructs the
Metal backend — it injects the backend into `stickshift-core` through a factory, so `stickshift-core` itself
never depends on `metal`.

---

## 2. Crate dependency graph

Acyclic, leaf-first (`stickshift-math` at the bottom). `metal` is reachable **only** through
`stickshift-render` and a game's binary — the CI firewall asserts it never enters `stickshift-core`
or `stickshift-render-api` — and `wgpu` only through `stickshift-render-web`.

```mermaid
graph LR
    math["stickshift-math"]
    perf["stickshift-perf"]
    ecs["stickshift-ecs"]
    camera["stickshift-camera"]
    physics["stickshift-physics"]
    renderapi["stickshift-render-api"]
    scene["stickshift-scene"]
    assets["stickshift-assets"]
    audio["stickshift-audio"]
    rendershared["stickshift-render-shared"]
    render["stickshift-render"]
    renderweb["stickshift-render-web"]
    core["stickshift-core"]
    web["stickshift-web"]
    game["a game crate"]
    metal(["metal (extern)"])
    wgpu(["wgpu (extern)"])

    ecs --> math
    camera --> math
    physics --> math
    renderapi --> math & camera
    scene --> math & ecs & physics
    assets --> math & ecs & renderapi
    rendershared --> math & renderapi
    render --> math & camera & renderapi & rendershared & metal
    renderweb --> math & renderapi & rendershared & wgpu
    core --> math & ecs & camera & scene & renderapi & perf & audio
    web --> core & renderweb
    game --> core & scene & ecs & camera & assets & math & renderapi & render

    classDef ext fill:#fee,stroke:#c33;
    class metal,wgpu ext;
    classDef below fill:#eef;
    class render,renderweb below;
```

---

## 3. The render seam (UML)

`stickshift-render-api` defines opaque handles, two traits, and plain-data descriptors — no Metal
types. `NullRenderer` (headless) and `MetalRenderer` (GPU) both implement the traits; `stickshift-core`
combines them into a `Renderer` marker via a blanket impl.

```mermaid
classDiagram
    class RenderDevice {
        <<trait>>
        +create_mesh(MeshData) MeshHandle
        +destroy_mesh(MeshHandle)
        +create_texture(TextureData) TextureHandle
        +create_pipeline(PipelineDescriptor) PipelineHandle
        +destroy_pipeline(PipelineHandle)
    }
    class FrameRecorder {
        <<trait>>
        +begin_frame()
        +set_view_projection(Mat4)
        +set_sun_sky(SunSky)
        +add_light(Light)
        +set_pipeline(PipelineHandle)
        +bind_texture(TextureHandle)
        +draw_mesh(MeshHandle, Transform, MaterialParams)
        +draw_mesh_matrix(MeshHandle, Mat4, MaterialParams)
        +submit()
    }
    class Renderer {
        <<trait>>
    }
    class NullRenderer {
        <<test double>>
    }
    class MetalRenderer {
        <<Metal backend>>
    }
    class MeshHandle {
        <<newtype>>
        +value u32
    }
    class MeshData {
        +vertices bytes
        +indices u32
        +layout VertexLayout
    }
    class VertexLayout {
        +stride u32
        +attributes Vec~VertexAttribute~
    }
    class MaterialParams {
        +base_color
        +emissive
        +clearcoat
    }
    class Light {
        +kind Point or Spot cone
        +position
        +color
        +intensity
        +range
    }
    class PipelineDescriptor {
        +kind PipelineKind
    }
    class PipelineKind {
        <<enumeration>>
        VertexColor
        Textured
    }

    Renderer --|> RenderDevice
    Renderer --|> FrameRecorder
    NullRenderer ..|> RenderDevice
    NullRenderer ..|> FrameRecorder
    MetalRenderer ..|> RenderDevice
    MetalRenderer ..|> FrameRecorder
    RenderDevice ..> MeshData : consumes
    RenderDevice ..> MeshHandle : returns
    MeshData *-- VertexLayout
    FrameRecorder ..> MaterialParams : uses
    FrameRecorder ..> Light : per frame
```

---

## 4. Engine/game boundary (UML)

The engine owns the loop and hands the game a narrow `EngineCtx` each frame. Accessors expose only
engine services — no Metal, no game types leak across.

```mermaid
classDiagram
    class Game {
        <<trait>>
        +init(EngineCtx)
        +update(EngineCtx, dt)
        +render(EngineCtx)
    }
    class EngineCtx {
        +world_mut() World
        +scene_mut() Scene
        +renderer() Renderer
        +camera_mut() Camera
        +input() InputState
        +perf() PerfSnapshot
        +alpha() f32
    }
    class Loop {
        +scene Scene
        +camera Camera
        +input InputState
        +accumulator Accumulator
    }
    class CarRunner {
        +lanes
        +obstacles
        +score
        +chase
    }
    CarRunner ..|> Game : implements
    Loop --> EngineCtx : builds each frame
    EngineCtx ..> Game : passed to hooks
```

---

## 5. The fixed-timestep frame (sequence)

`driver::drive_frame` banks real elapsed time, runs `update` + physics a whole number of fixed
steps, then renders once. Ordering inside a step is `update → step_physics`; the game calls
`maybe_rebase` at the top of its `update` (giving the documented `stream → step_physics →
maybe_rebase` cadence).

```mermaid
sequenceDiagram
    autonumber
    participant Clock as Clock (winit / synthetic)
    participant Loop as drive_frame
    participant Acc as Accumulator
    participant Game
    participant Scene
    participant Cam as Camera
    participant R as Renderer (seam)

    Clock->>Loop: elapsed dt
    Loop->>Acc: advance(elapsed) → n steps (clamped)
    loop n fixed steps (FIXED_DT)
        Loop->>Game: update(ctx, FIXED_DT)
        Game->>Scene: maybe_rebase(focus) / stream(focus, spawn)
        Loop->>Scene: step_physics()
    end
    Loop->>Cam: view_projection_matrix()
    Loop->>R: set_view_projection(vp)
    Loop->>Game: render(ctx)  [records draws via the seam]
    Note over Loop,R: exactly one render per displayed frame (alpha = remainder / FIXED_DT)
```

Headless (`--smoke`, tests) and the winit windowed path share this one `drive_frame`; only the
clock source differs (synthetic vs real monotonic).

---

## 6. Recording a frame through the seam (sequence)

Inside `Game::render`, the game records draws via `ctx.renderer()`. The Metal backend paces the CPU
with a triple-buffered semaphore signalled from the command-buffer completion handler.

```mermaid
sequenceDiagram
    autonumber
    participant Game
    participant R as MetalRenderer (FrameRecorder)
    participant Sem as FrameSemaphore (3 permits)
    participant GPU as Metal / GPU

    Game->>R: begin_frame()
    R->>Sem: acquire()  [blocks if 3 in flight]
    R->>R: pick ring region (frame_index mod 3)
    loop each visible entity
        Game->>R: set_pipeline(h) / bind_texture(t)
        Game->>R: draw_mesh(mesh, transform, material)
        R->>R: write MVP (+material) into uniform ring slot (256-aligned)
    end
    Game->>R: submit()
    R->>GPU: commit command buffer + present drawable
    GPU-->>Sem: completion handler → release()
    Note over R,GPU: no new_buffer* on the per-frame path; mesh & uniform storage persistent
```

---

## 7. Frames-in-flight (state)

The uniform ring is pre-partitioned into 3 disjoint regions; region `F` is reused only by frame
`F+3`, and the CPU can't start `F+3` until `F`'s completion handler releases a permit — so it never
overwrites a slot the GPU is still reading.

```mermaid
stateDiagram-v2
    [*] --> Region0
    Region0 --> Region1 : submit (frame_index++)
    Region1 --> Region2 : submit
    Region2 --> Region0 : submit
    note right of Region0
        acquire() on begin_frame blocks
        until an in-flight frame's GPU
        completion handler release()s
    end note
```

---

## 8. World streaming + atomic despawn + rebase (sequence)

`stickshift-scene` owns the ECS `World` and the `PhysicsWorld`. Streaming spawns ahead of a focus point
and despawns behind it; despawn removes the physics body **before** the ECS entity so no live
`PhysicsBodyComponent` ever holds a freed handle. A floating-origin rebase shifts everything back
toward the origin between physics steps: along the travel axis, and across it for a focus that
winds off it.

```mermaid
sequenceDiagram
    autonumber
    participant Game
    participant Scene
    participant World as hecs World
    participant Phys as PhysicsWorld (rapier)

    Game->>Scene: maybe_rebase(focus)
    alt focus past rebase_threshold
        Scene->>World: shift all TransformComponents by -offset
        Scene->>Phys: set_translation(body, pos - offset) for each body
    end
    Game->>Scene: stream(focus, spawn_cb)
    Scene->>Scene: despawn tracked entities > despawn_behind
    loop each despawn
        Scene->>Phys: remove_body(handle)  [cascades to colliders]
        Scene->>World: world.despawn(entity)  [atomic with body]
    end
    loop each empty slot up to focus + spawn_ahead
        Scene->>Game: spawn_cb(SpawnCtx{world, physics, position, slot})
        Game->>World: spawn entity (mesh/collider)
        Game->>Scene: cx.spawned(entity)  [track for despawn-behind]
    end
    Note over Scene,Phys: entity & body counts stay bounded as the focus advances forever
```

---

## 9. Asset load pipeline (sequence)

At load time (`Game::init`), the game imports a glTF file into a `SceneAsset` and uploads it once
through the seam. The `AssetCache` dedups by path so one file parses + uploads a single time.

```mermaid
sequenceDiagram
    autonumber
    participant Game
    participant Cache as AssetCache
    participant Import as stickshift-assets::import
    participant Dev as RenderDevice (seam)

    Game->>Cache: load(device, "cube.gltf")
    alt not cached
        Cache->>Import: import_gltf(path)
        Import-->>Cache: SceneAsset (meshes[pos,normal,uv], base-color RGBA8, node tree)
        Cache->>Dev: create_texture(TextureData) → TextureHandle
        Cache->>Dev: create_mesh(MeshData{layout}) → MeshHandle
    else cached
        Cache-->>Game: shared handles (parsed once)
    end
    Game->>Game: store handles; draw per frame via draw_mesh(handle, ...)
    Note over Import,Dev: textured mesh → [pos,normal,uv] layout; untextured → [pos,normal,color]
```

---

## 10. Render passes / look stack

All below the seam in `stickshift-render`. Lighting is computed in linear space, and each lit fragment
is ACES-tonemapped and sRGB-encoded in the shader (`present_color`) before the MSAA resolve. Each frame is **two render passes** on one command buffer: a
depth-only shadow pass from the sun, then the scene pass that samples it. Draws are recorded during
the frame and replayed into both passes at `submit`, so every caster is known before the scene
pass starts. The frame's point and spot lights are binned into clusters at `submit` too, so every
light is known before any fragment is shaded.

```mermaid
graph LR
    S["Shadow pass<br/>depth-only from the sun<br/>4096² Depth32Float · store: Store"] --> A
    A["Sky (fullscreen gradient + sun disc, depth off)"] --> B
    L["Light binning (CPU)<br/>16×9 tiles × 24 depth slices"] -.-> B
    B["Lit draws<br/>4x MSAA color+depth<br/>Blinn-Phong sun · shadow-map PCF<br/>cluster's point/spot lights · emission · fog<br/>ACES tonemap → sRGB in the fragment shader"] --> O
    O["2D overlay"] --> C
    C["MSAA resolve (in-tile)<br/>MultisampleResolve store"] --> D
    D["Present<br/>drawable / offscreen texture"]
    classDef msaa fill:#eef;
    class A,B,O,C msaa;
```

MSAA/depth storage is behind one `cfg` hook (`msaa_storage_mode()`), which makes the attachments
**memoryless** when built for iOS. The shadow map is deliberately *not* behind it: it is sampled by
the pass after the one that writes it, so it is `Private` with a `Store` store action on every
platform (both asserted). The light's orthographic projection is refitted each frame to the camera
frustum cut at the draw distance, where the fog goes opaque (165 units by default). A
renderer-level override (`MetalRenderer::set_shadow_distance`) can shorten it but never extend it
past the fog. The frustum slice is enclosed in a sphere and snapped to whole shadow texels (~6.9 cm at the
default fit on the 4096² map), so it
follows the camera without shimmering; its direction is the seam-driven sun's, and each frame's fit
carries the last one's orientation over, so a moving sun turns the map without rolling it. Receivers are biased by
their own triangle's plane plus a constant 2 cm (see `stickshift-render-shared/src/shadow.rs`). Bloom is
not implemented.

Point and spot lights use clustered forward shading: a lit fragment finds its cluster (screen tile
× exponential depth slice) from its pixel and view depth and shades only the lights the CPU listed
there. A frame with no lights skips the loop, and no lights plus no emission shades bit-for-bit as
before they existed (every pre-existing pixel hash is unchanged). See
[ARCHITECTURE §4c](ARCHITECTURE.md#4c-point-and-spot-lights) for the budget.

---

## 11. Cross-cutting invariants (and how they're enforced)

| Invariant | Where | Enforced by |
|---|---|---|
| No Metal above the seam | `stickshift-render-api` (and so everything that only depends on it), and `stickshift-render-shared` below it | CI `cargo tree -p stickshift-render-api \| grep metal` firewall, and the same for `stickshift-render-shared` |
| No game types in engine crates | `stickshift-core`, `-scene`, `-ecs`, `-assets`, `-audio` | self-scanning boundary tests in each |
| Rendered output unchanged across a refactor | `stickshift-render` | offscreen **pixel-hash** tests (re-bless w/ justification) |
| Both backends render a frame alike | `stickshift-render-web` against `stickshift-render` | parity tests: each scene through both backends on a Mac, compared pixel by pixel within a tolerance |
| A game runs in a page as in a window | `stickshift-web` | browser tests in headless Chrome: frames, keys and pointer, resizing, settings in `localStorage`, exiting, sound held until a real gesture, and a lit, shadowed, textured scene's pixels |
| Zero per-frame GPU allocations | `stickshift-render` | `allocation_count()` asserted `== 0` on the frame path |
| Audio never requires a device | `stickshift-audio` | `Loop` starts `Audio::silent()`; headless/`--smoke` never open one, and every audio test asserts against silent mode |
| Stale physics handle is safe | `stickshift-physics` | use-after-free tests (queries → `None`, never a bad deref) |
| Physics body removed atomically with its entity | `stickshift-scene` | despawn removes body **before** ECS entity + test |
| Rebase preserves relative positions; memory stays bounded | `stickshift-scene` | rebase and 2000-frame streaming tests |
| Light binning never misses a lit pixel | `stickshift-render` | CPU property test against the shader's cluster formula; GPU test comparing every pixel with `Light::radiance_at` |
| Lights are per frame, never sticky | `stickshift-render-api`, `stickshift-render` | `NullRenderer` and GPU tests: the frame after a lit one renders unlit |
| Simulation is framerate-independent | `stickshift-core` | fixed `FIXED_DT`; 60 vs 120 Hz step-count tests |
| No prototype identifiers ship | `crates/` | CI de-brand grep |

---

## See also

- [GETTING_STARTED.md](GETTING_STARTED.md) — build your own game on these seams.
- [ARCHITECTURE.md](ARCHITECTURE.md) — authoritative constraints (the *why*).
- [INTEGRATION.md](INTEGRATION.md) — test/migration discipline. · [CHANGELOG.md](../CHANGELOG.md) — what each release contains.
- Inline API docs: `cargo doc --workspace --no-deps --open`.
