# Threads and the C API: design

**Status: in progress** (2026-12-13). Steps 0 to 3 are built (§14); the rest is not yet.
[ARCHITECTURE.md](ARCHITECTURE.md) describes the engine as it is today. This document describes
where it is going and the steps to get there. Each step lands as its own PR with a
[benchmark comparison](BENCHMARKS.md#measuring-a-change) in its description.

## 1. Why

The engine runs on one thread. Input, the fixed updates, physics, recording draws and encoding
them for the GPU all happen there, one after another (§3a of ARCHITECTURE.md). Only Metal's
completion handlers, the audio device and a recording's movie writer run elsewhere. An M3 Max has
16 cores, and the games this engine is for need them: open worlds with interiors you can enter,
animated characters, a local language model, and an upscaler and post effects at the end of every
frame.

The engine also needs to be usable from other languages. A game written in C, C++, Zig, Python or
anything else that can call C should get everything a Rust game gets, and it should not lose
measurable frame time to the language boundary.

These two goals depend on each other, so this one design covers both. The threads decide what
the API can promise: which calls are safe where, and what has to be asynchronous. The API decides
what has to cross between threads: batches, handles and events.

## 2. Goals and non-goals

**Goals**

1. **Use every core.** The simulation and the renderer run on threads of their own, at the same
   time. Inside each, the heavy loops (culling, encoding, physics islands, animation, big queries)
   split across a pool of worker threads.
2. **The host thread never waits on the engine.** Calls that could take time return straight away
   with a handle or a task. The few calls that do wait say so in their names (`_wait`, `_flush`).
3. **One core, two front ends.** The C API (prefix `ss_`) and the Rust `Game` trait are both thin
   layers over the same engine core. The Rust layer adds types and generics, never behaviour.
   Nothing is reachable only from Rust.
4. **A rich C API.** A C game reaches everything a Rust game reaches: the loop, input, the ECS
   world, queries, the scene (streaming, floating origin), physics, the camera, resources and
   models, the frame (draws, lights, sun, sky, particles, overlay), graphics settings and
   capabilities, audio, recording, settings persistence and performance counters. Each new engine
   feature ships with its C surface in the same PR.
5. **A negligible boundary.** A bench scenario driven through C runs within the comparison's
   "no change" verdict of the same scenario in Rust (§13).
6. **Async for anything slow.** Loading, GPU uploads, pipeline compilation, read-backs, saves,
   video encoding and language-model calls are tasks with a state, not calls that block.
7. **A deterministic simulation.** The same starting world and the same input, step for step,
   give the same world, whatever the number of worker threads.
8. **An inline mode.** Everything can run on the caller's thread with the same code paths: the
   browser (WebGPU is for demos and stays single-threaded), unit tests and headless tools.

**Non-goals**

- ABI stability before 1.0. As with the old C API, any release may change it, and the
  [CHANGELOG](../CHANGELOG.md) says how.
- More than one thread mutating the world at a time. The world has one owner (§4); parallelism
  happens inside a step, in jobs that step starts and finishes.
- Threads in the browser. The web build stays in inline mode (§15 has the open question).
- Networking.

## 3. Objects

| Object | What it owns | Created by |
|---|---|---|
| `ss_context_t` | The GPU device, the resource tables, the render thread, the worker pools and the event queue | `ss_context_create`, on a `CAMetalLayer`, offscreen, or with the null backend |
| `ss_engine_t` | The simulation: the ECS world, the scene, physics, the camera, input, audio, graphics settings and the game's hooks | `ss_engine_create`, on a context (at most one per context) |

A host with its own game loop and its own world can use a context alone: it creates resources
and submits frames itself, through the same frame calls the engine uses. Most games use an engine.
In Rust, the context is the renderer side of today's `Loop` and `Renderer`, and the engine is the
rest of `Loop`.

## 4. Threads

| Thread | Count | Owns | Runs | Priority (macOS QoS) |
|---|---|---|---|---|
| Host | 1, the app's own | The window, the display link, platform events | Any `ss_` call marked *any thread*; event delivery when it asks for it | The app's |
| Sim | 1 | The world, the scene, physics, the camera, input state, audio commands, the game's state | Fixed updates and every game hook; builds one frame packet per frame | User-interactive |
| Render | 1 | The backend renderer: command queue, live pipelines, per-frame GPU buffers | Takes frame packets; culls, encodes, submits and presents | User-interactive |
| Frame pool | performance cores − 2, at least 1 | Nothing between jobs | Jobs that must finish this frame: physics islands, culling, encoding chunks, animation, parallel queries | User-interactive |
| Background pool | 2 to 4 | Nothing between jobs | Work that may take several frames: file reads, decoding, mesh and texture uploads, pipeline compilation, saves, video encoding | Utility (macOS tends to run it on the efficiency cores) |
| System | Not ours | The audio device (cpal), Metal completion handlers, AVFoundation | As today | The system's |

The language model (step 10) gets one dedicated thread at utility priority when it arrives. It
shares the GPU with the render thread, and how the two share it is an open question (§15).

On an M3 Max (12 performance and 4 efficiency cores) that is one sim thread, one render thread,
ten frame-pool workers and a background pool. Threads are not pinned to cores; the QoS class
tells the scheduler what kind of work each thread does.

**Inline mode.** One thread does everything: a tick runs the steps, builds the packet, then
encodes and submits it before returning, and jobs run on that same thread. The browser always uses
inline mode, and so do the determinism tests' reference runs. The code is the same, only the
executor changes, so inline mode cannot drift from the threaded one.

## 5. The frame pipeline

```
host     events ─┐ tick ──────────┐ events ─┐ tick ──────────┐
sim              │ steps N │ pkt N │         │ steps N+1 │ pkt N+1 │
render                          └─ take N: cull │ encode │ submit ─┐   take N+1 ...
GPU                                                               └─ frame N
```

- The **sim thread** runs frame N's fixed steps (0 to N of them, `FIXED_DT` = 1/60 s, as today),
  then the game's render hook, which writes **frame packet** N instead of talking to the GPU.
  Publishing the packet takes a few nanoseconds and never waits.
- The **render thread** takes the newest published packet, culls it for each pass, encodes it
  (across the frame pool when it is big), submits it and presents. While it does, the sim thread
  is already running frame N+1.
- **A three-slot mailbox** sits between them: one slot the sim thread is writing, one published,
  one the render thread is reading. If the renderer falls behind, a newer packet replaces the
  unread one and the old one is counted as dropped. Neither thread ever waits for the other's
  slot.
- **Packets are recycled.** Each one keeps its arrays between frames and grows to the largest
  frame it has held, so a steady game allocates nothing per frame.
- **GPU frames in flight** stay capped at three. The render thread waits on that cap; the sim
  thread never waits on the GPU.
- **Latency.** When rendering takes longer than simulating, a packet waits at most one frame for
  the renderer. Input still reaches the simulation at the start of the next tick, as today. The
  packet carries the camera, so latching a newer camera on the render thread just before encoding
  stays possible (§15).
- **Interpolation** is unchanged: the packet carries the alpha between the last two fixed steps,
  and the game's render hook uses it or ignores it.

What a packet holds: the camera (view-projection and position), the sun and sky, the atmosphere,
the frame's lights, the draw batches (mesh, pipeline, texture and an array of instance
transforms), particle commands, overlay quads and text, render-setting changes, the frame index,
alpha, and the sim thread's timing marks.

## 6. Ownership and what crosses threads

1. **The world has one owner, the sim thread.** Other threads never touch it, except jobs the sim
   thread starts inside a step and joins before the step ends (scoped jobs: they borrow, so they
   cannot outlive it).
2. **Everything else crosses as a message.**
   - Sim → render: frame packets.
   - Host → sim: platform events, resizes and settings, in a queue applied at the start of the
     next step, in order.
   - Any thread → resource service: create and destroy requests.
   - Workers and render → host: completion events (§7).
3. **A published packet never changes.** The render thread reads it without locks.
4. **Resource tables are shared.** A handle names a slot, and the slot has an atomic state. Any
   thread may allocate a handle. The render thread looks handles up while encoding by checking a
   generation, without locking.
5. **Destroying a resource** invalidates its handle at once. Its GPU memory is freed once every
   frame that used it has finished on the GPU.

**The render seam survives.** Today a game records through `FrameRecorder` (`begin_frame`,
`set_pipeline`, `draw_mesh`, `submit`) straight into `MetalRenderer`, which already records first
and encodes at `submit`. The design splits that in two at the seam it already has: a packet
recorder implements the recording half on the sim thread, and the render thread replays packets
into `MetalRenderer` or `WebGpuRenderer`. In inline mode the replay happens at once. Resource
creation (`RenderDevice::create_*`) moves to the resource service, because `MTLDevice` creation
calls are thread-safe and can run on the background pool.

## 7. Handles, states and async work

**Handles** keep the old C API's design. A handle is a `uint64_t` holding its kind (6 bits), the
issuing context's tag (10 bits), a generation (24 bits) and a slot (24 bits). 0 is the null
handle. A handle is never reissued: a slot whose generation would wrap is retired. Using another context's
handle, or a destroyed one, returns `SS_ERROR_INVALID_HANDLE`. The same table type backs Rust's
`MeshHandle` and the others, so both front ends share one implementation.

**States.** Every resource and task is in one of four:

| State | Meaning |
|---|---|
| `SS_STATE_INVALID` | Not a live handle: never issued, destroyed, or another context's |
| `SS_STATE_PENDING` | Accepted; the work has not finished |
| `SS_STATE_READY` | Usable |
| `SS_STATE_FAILED` | The work failed. The handle stays valid so you can read why and destroy it |

`create` and `load` calls return a handle immediately, with an error only for what they can tell at
once: a bad argument, a full table. A draw that uses a pending or failed resource is skipped and
counted (`draws_pending`), never an error, so a game can start drawing a model before it has loaded.

**Tasks** are async work whose result is a value, not a resource: a pixel read-back, a save, a
file listing, a language-model reply. A task is a handle of kind `TASK`:

| Function | |
|---|---|
| `ss_task_state(task)` | Its state |
| `ss_task_take(task, out, size)` | The result once ready; `SS_NOT_READY` before |
| `ss_task_cancel(task)` | Best effort; a cancelled task ends `FAILED` with `SS_ERROR_CANCELLED` |
| `ss_task_release(task)` | Free it; cancels it first if it is still pending |

In Rust a task is `Pending<T>`, with `state()`, `try_take()` and `on_ready(f)`. It also implements
`Future`, so async Rust code can `.await` it.

**Completion delivery.** Every completed resource or task produces an `ss_event_t`. A host picks
how it hears about them, per call or per context:

1. **Poll.** `ss_events_poll(ctx, events, capacity, stride, &count)` from any thread, typically the
   host thread once a frame.
2. **Callback.** A call's descriptor may carry `{callback, user}`. By default the callback runs
   inside the next `ss_events_dispatch` on whichever thread calls it, which keeps it on a thread
   the host chose. `SS_DELIVER_SIM` runs it on the sim thread at the start of the next step,
   where it may touch the world. `SS_DELIVER_IMMEDIATE` runs it on the thread that finished the
   work; it must be thread-safe and may only call *any thread* functions.
3. **Wake-up descriptor.** `ss_context_wakeup_fd(ctx)` returns a file descriptor that becomes
   readable whenever events are queued (a pipe on macOS, an `eventfd` on Linux, an event handle
   on Windows). Event loops wait on it: CFRunLoop, libuv, Python's
   `asyncio.loop.add_reader(fd, dispatch)`. This is how a Python game awaits a load without
   polling.

Platform requests from the engine (exit, toggle full screen, sync the menu) are events too, so a
host running the engine on its own thread hears about them the same way.

## 8. The game model

A C game is a table of hooks, as before, with the `ss_` names:

```c
typedef struct ss_game_t {
    uint32_t size;      /* sizeof(ss_game_t): the table can grow */
    uint32_t flags;
    void *user;
    ss_result_t (*init)(void *user, ss_engine_t *engine);
    void (*update)(void *user, ss_engine_t *engine, float dt);               /* 0..N per frame */
    void (*render)(void *user, const ss_engine_t *engine, ss_frame_t *frame); /* builds the packet */
    void (*settings_changed)(void *user, ss_engine_t *engine, const ss_graphics_settings_t *s);
    void (*release)(void *user);
} ss_game_t;
```

**Every hook runs on the sim thread.** In `render` the world is read-only: the engine passes a
`const` engine, and world writes return `SS_ERROR_WRONG_SCOPE`. A packet that is never drawn must
not change the simulation, or the simulation would depend on how fast the GPU is.

**Two ways to drive it.**

| Driver | Call | Where the sim runs | For |
|---|---|---|---|
| Host-driven | `ss_engine_tick(engine, &tick, &result)` once per display refresh | On the thread that calls tick | Hosts that own their loop: editors, other engines, languages with a global interpreter lock |
| Engine-run | `ss_engine_start(engine, &run)` … `ss_engine_stop(engine)` | On a sim thread the engine owns, paced by the display (`CAMetalDisplayLink`) | Games that want the host thread free |

Either way the render thread encodes in parallel, so even a host-driven game gets the pipeline of
§5. `ss_engine_push_events` may be called from any thread in both modes. Inline mode is a flag on
the engine (`SS_ENGINE_INLINE`).

**The Rust layer.** The `Game` trait stays, with the same three hooks:

- `EngineCtx`'s methods call the same core functions the `ss_` exports wrap. The core is plain Rust
  with no C types; `stickshift-capi` is the only crate with `extern "C"`.
- `render` gets a read-only context plus `ctx.frame()`, the packet recorder, so writing the world
  there stops compiling instead of failing at run time.
- Components are Rust types. The registry gives each one an id the first time it is used (§10),
  so Rust code never sees an id.
- The windowed runner (`stickshift_core::run`) uses the engine-run driver, which needs
  `Game: Send + 'static`. The web host uses the host-driven driver in inline mode, which does not.

**Where each call may be made.** Every `ss_` function documents one of these scopes. A call made
outside its scope returns `SS_ERROR_WRONG_THREAD` or `SS_ERROR_WRONG_SCOPE` and changes nothing:

| Scope | Where | Examples |
|---|---|---|
| Any thread | Anywhere, any time | Resource create and destroy, handle and task state, events, push events, resize, capabilities, log, versions |
| Sim | The sim thread, in any hook or `SS_DELIVER_SIM` callback | Reading the world, the scene, physics queries, the camera, input, audio, graphics settings |
| Update | `init`, `update` and sim callbacks | Writing the world, spawning, streaming, physics bodies |
| Frame | `render`, through the `ss_frame_t` | Draw batches, lights, sun, overlay, particles |
| Job | Inside a parallel query callback | Reading and writing the chunk it was given, pushing to a command buffer |

## 9. Batching: the price of crossing

A call through the C ABI is an ordinary function call, a nanosecond or two. What costs time is a
call per entity, per draw or per value. The rules:

1. **Per-frame work crosses in batches.** One call draws many instances of a mesh
   (`ss_frame_draw_instances(frame, &batch)`, with transforms as a strided array), adds many lights,
   or writes many components.
2. **Reads come as spans,** pointers into engine-owned memory with a count and a stride, valid for
   a stated time (the callback, the hook, or until the next call). Large reads are not copied
   value by value.
3. **Writes go in as strided arrays** and are copied once.
4. **Plain data on the hot path.** Structs of numbers and handles. Strings only at setup (names,
   paths).
5. **The old conventions stay:** sized structs that begin with a `size` field so they can grow;
   strides on arrays of structs; append-only enum values; `ss_data_t` (pointer, length, release
   callback) for bulk data the engine borrows or copies.
6. **The hot path never allocates or locks.** Packets and command buffers reuse their memory.

Batching is also what the open world needs on the GPU side: a batch is one instanced draw, which
the renderer does not have today.

## 10. The ECS across languages

**A runtime component registry.** Each component has an id, a name, a size and an alignment. The
engine's own components keep fixed ids under 256 (transform, render, static, dynamic, and later
rigid body, collider, light, animator), so streaming, rebasing and physics read what C wrote. A
game's components get ids from 256. C registers them with a descriptor. Rust registers each type the
first time it is used, by its `TypeId`. Both kinds of component live in the same archetype storage,
so a Rust system and a C system can share entities and components.

**Storage.** hecs stores components by Rust type. The old C API made that work by giving each C
component one of 128 generated Rust types. A rich API needs more than that, plus direct access to
chunks from C. Step 7 chooses between keeping hecs with generated types, or an archetype store of
our own keyed by component id with typed Rust views on top. The recommendation is our own store
(§15).

**Queries.**

- `ss_query_create(engine, terms, count, &query)` builds a query once from terms (read, write,
  with, without, optional) and caches its matching archetypes.
- `ss_query_each_chunk(engine, query, callback, user)` calls back once per chunk with
  `ss_chunk_t { count, entities, columns[], strides[] }`. The columns point straight into storage
  and may be written where the term says write.
- `ss_query_par_each_chunk` runs the same callback on the frame pool, chunks in parallel. The
  callback must be thread-safe and is in the job scope.
- Snapshot queries (copies into engine-owned rows, as in the old API) stay, for convenience.
- **No structural changes while iterating.** Spawns, despawns, inserts and removes go into an
  `ss_commands_t` command buffer, one per job. The buffers are applied after the loop, in job
  order and then call order, so the result does not depend on which thread ran which job.

## 11. Determinism

The promise: the same starting world and the same input events at the same steps give the same
world after every step, with 1 worker thread or 15.

- **Fixed partitioning.** Work splits by chunk and by index, never by which thread got there
  first. Reductions combine partial results in index order.
- **Command buffers** apply in job order (§10).
- **No wall clock in the simulation.** Time is the step index times `FIXED_DT`. Random numbers
  come from seeds derived from the step and the entity or job.
- **Input is stamped with its step.** An input log of (step, event) pairs replays a session
  exactly. The engine-run driver records which step each event landed in.
- **Physics.** Rapier can solve islands in parallel. Whether its parallel solver matches its serial
  one bit for bit is checked when physics goes parallel (step 10). If it does not, the promise for
  physics is per thread count, and the docs say so.

**The test.** Each bench scenario runs 600 steps inline and again with a full pool, and the world
hash (every component's bytes, in entity order) must match every 60 steps. It runs in CI.

## 12. Errors and safety

- **Results** follow the old API: `SS_OK` (0); non-errors above it (`SS_FRAME_SKIPPED`,
  `SS_NOT_READY`, `SS_ABSENT`); errors below it (`INVALID_ARGUMENT`, `INVALID_HANDLE`,
  `WRONG_STATE`, `WRONG_THREAD`, `WRONG_SCOPE`, `BUSY`, `LIMIT_EXCEEDED`, `UNSUPPORTED`,
  `OUT_OF_MEMORY`, `IO`, `CANCELLED`, `INTERNAL`). `WRONG_SCOPE` and `CANCELLED` are new.
- **The last error's message** is kept per thread (`ss_last_error_message`).
- **No panic crosses the boundary.** Every export catches unwinding. A panic returns
  `SS_ERROR_INTERNAL` and poisons the engine: after that, every call but destroy returns
  `WRONG_STATE`. Hooks written in C++ must not throw through the engine.
- **Thread and scope checks** are one comparison against a thread-local value and stay on in
  release builds.
- **Capabilities.** `ss_context_capabilities(ctx, &caps)` says which features the backend has.
  The browser (WebGPU) does the cheap basics, enough for one area, and answers `UNSUPPORTED` for
  the expensive native features. Rust gets the same capability set and an `Unsupported` error.
  Each feature added on the native backends adds its bit and a test that the browser refuses it.

## 13. Measuring

Every step's PR carries a `stickshift-bench` comparison against main. Threads add what the tool
needs to see:

- **Per-thread spans in a Perfetto trace** (`stickshift-bench run --trace FILE`). Sim: steps,
  update, physics, render hook, publish. Render: take, cull, encode, submit. Pool jobs and
  background tasks too. A trace shows where a frame's time went when several threads share it.
- **New metrics:**
  - `sim`: the sim thread's busy time per frame.
  - `render`: the render thread's busy time per frame.
  - `interval`: the time between presents, which replaces frame time as the headline once the
    work overlaps.
  - `latency`: input at the start of a tick to the GPU finishing that frame.
- **New counters:** `packets_dropped`, `draws_pending`.
- **New scenarios:**
  - `capi-*`: existing scenes driven by a C game.
  - `loads-200`: async loading throughput.
  - `query-par-100k`: parallel queries.

Success, step by step:

| Steps | Success |
|---|---|
| 2 to 5 | No slower on any scenario |
| 6 (render thread) | Lower `interval` where the sim and the renderer both take real time (physics-1000, cubes-5000, streaming) |
| 9 | The `capi-*` scenarios show "no change" against their Rust twins |

## 14. Steps

| Step | What | Done when |
|---|---|---|
| 0 | `stickshift-bench`, the performance tool | Merged (#138) |
| 1 | This document | Merged (#137) |
| 2 | **Foundations.** A `stickshift-tasks` crate: the frame pool, the background pool and the inline executor. `Pending<T>`. Thread-safe generational handle tables. `stickshift-perf` writes per-thread spans to a Perfetto trace. | Merged (#139): nothing behaves differently; the bench says no change; a trace opens in Perfetto |
| 3 | **`Session` becomes `Send`.** The video writer moves to a thread of its own, and frames reach it through a channel that recycles pixel buffers. | Recording tests pass; `Session: Send` is a compile-time check; recording costs the game's thread less (the `recording_cost` example) |
| 4 | **Async resources.** Create calls return a handle at once; uploads and pipeline compiles run on the background pool. States, events, the wake-up descriptor. Draws of pending resources are skipped and counted. Model loading becomes a task. | Every resource test passes in both modes; `loads-200` is added |
| 5 | **Frame packets.** The render hook records into a packet; the packet is replayed into the renderer, still on the same thread. Batched instance draws. | No slower (recording moves, submit includes the replay) |
| 6 | **The render thread and the two drivers.** The replay moves to the render thread behind the mailbox. `tick`, `start` and inline mode. | Lower `interval` as §13 says; `latency` within one frame of main |
| 7 | **The component registry.** Runtime components, chunk queries, parallel queries, command buffers, typed Rust views. The determinism test. | `ecs-20k` no slower; `query-par-100k` faster with the pool than inline; world hashes match |
| 8 | **The C API.** `crates/stickshift-capi` comes back with the `ss_` prefix, a cbindgen header, the hooks and every subsystem; `docs/C_API.md`; a C example; tests in C and an asyncio test in Python. | The C and Python tests pass in CI |
| 9 | **Proof.** The bench drives its scenarios through C. | "No change" against Rust (§13) |
| 10 | **Then, each with its C surface and tests:** parallel culling and encoding, parallel physics, animation, upscaling (MetalFX, FSR) and optional post effects such as grain and grading, the language-model layer, Vulkan. | Per feature |

Steps 2 to 7 do not export C yet, but each writes its functions as core functions the `ss_`
exports will wrap, with no Rust-only shortcuts.

**What changes for a Rust game** (Offramp follows a release tag, and the CHANGELOG lists each
change):

- The windowed runner needs `Game: Send + 'static`.
- Resources can be pending: a mesh handle is usable at once, but its draws are skipped until it is
  ready. Load failures arrive as a failed state and an event, not as an error from the create call.
- `EngineCtx::renderer()` splits into `resources()` (any hook) and `frame()` (render only).
  `renderer()` stays for a release as a deprecated facade.
- `render` gets a read-only world.
- `frame_stats` and the GPU time describe the newest frame the GPU has finished, up to three frames
  back.

## 15. Open questions

1. **Our own ECS storage or hecs with generated types?** Recommended: our own (§10). It is
   needed for chunk spans in C, an unlimited number of components, and an iteration order under our
   control. The cost is writing and testing an archetype store. Decided in step 7.
2. **A late camera latch.** Should the render thread apply the newest camera just before
   encoding? It cuts a frame of look latency when the renderer is the bottleneck, but the camera
   would then disagree with the simulation for that frame. Measure the latency in step 6 first.
3. **The language-model runtime.** llama.cpp (C, with a Metal backend) or a Rust runtime (candle,
   mistral.rs). Either way it shares the GPU with the render thread, so it needs a budget per frame
   or idle-time scheduling.
4. **Threads in the browser** (wasm threads need cross-origin isolation). Not planned, because the
   web build is for demos.
5. **Hot reload.** A game in another language is a hook table in a shared library, so reloading
   one without restarting the engine is within reach. Later.
6. **Interiors as separate worlds?** Entering a building could switch to a world of its own, or
   stay in one world with streaming. That affects whether an engine owns one world or several. To
   be decided with the open-world work, not here.
