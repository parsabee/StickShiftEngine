# Benchmarks

How fast the engine is on real hardware, and how to tell whether a change makes it faster or
slower. Both come from the performance tool, [`stickshift-bench`](../crates/stickshift-bench).

## Measuring a change

```sh
scripts/bench-ab.sh                                  # main against the working tree
scripts/bench-ab.sh --base v0.4.1                    # against another commit
scripts/bench-ab.sh --base HEAD                      # an A/A run on a clean tree: the noise floor
scripts/bench-ab.sh -- --only physics-1000,streaming # some scenarios only
```

The script builds `stickshift-bench` in release mode twice, at the base commit (in a git worktree
under `target/bench`) and in the working tree, then runs them alternately: base then head, then
head then base (ABBA), four pairs by default, so drift over the session falls on both sides alike.
Each run is a fresh process doing five rounds of every scenario. The Markdown report goes to the
terminal and to `target/bench/ab-<time>/report.md`, ready to paste into the pull request.

Plug the Mac in and quit what you can first. The report warns about a debug build, battery power,
Low Power Mode, thermal pressure, a busy machine, and runs from different machines, but it cannot
undo them.

### Reading the report

- **Frame time:** one row per scenario. The median frame (base → head), the change and its 95%
  interval, the verdict, the 99th percentile, and the GPU time's change.
- **Every metric:** the same for each part of the frame (see [the tool](#the-tool)).
- **Verdicts:** *faster* or *SLOWER* when the interval leaves out no change and the change is more
  than the threshold (2% by default, `--threshold`) and more than 2 µs; *no change* otherwise;
  *noisy* when the interval is more than 20 points wide (run again on a quieter machine); *too
  small* when both medians are under 5 µs. When only the base is under 5 µs (an empty update that
  gained work, say), the change and its interval are in milliseconds, and the verdict is *SLOWER*
  when that interval leaves out 0 and the change is more than 2 µs.
- **Workload changes** lists counters (draws, lights, entities…) that differ between the sides:
  part of any change is then different work, not the same work done faster or slower.
- **Not compared** lists scenarios only one side ran, or whose version changed.

A scenario bound by the GPU hides changes on the CPU: the CPU already waits for a frame slot
(`begin`), so CPU time saved or added moves the wait, not the frame. Read `begin` and `gpu` next to
`frame`.

## The tool

```sh
cargo run --release -p stickshift-bench -- list
cargo run --release -p stickshift-bench -- run [--rounds N] [--frames N] [--warmup N] [--only A,B] [--out FILE] [--trace FILE]
cargo run --release -p stickshift-bench -- compare --base FILE... --head FILE... [--threshold PERCENT]
cargo run --release -p stickshift-bench -- summary FILE...
```

`summary` pools runs into the table under [Results](#results).

`run` drives each scenario through the engine loop (`drive_frame`) the way a windowed game runs,
minus the window: a fresh `Loop`, the scenario's `init`, then frames on a fixed clock, exactly one
fixed update per frame so every round does the same work. Each frame is submitted without waiting
to a **1920 × 1080 offscreen target with 4× MSAA**, up to three frames in flight and no vsync. Five
rounds of 60 warm-up and 300 measured frames by default, interleaved: round 1 of every scenario,
then round 2, and so on. Every measured frame goes to a JSON results file (by default
`target/bench/<commit>-<time>.json`) with the machine, its power and thermal state, and the commit.

Each frame is timed in parts:

| Metric | What it covers |
|---|---|
| `frame` | The whole frame on the CPU: the engine loop and the submit |
| `update` | The game's fixed updates |
| `physics` | The physics steps after them |
| `begin` | Opening the frame: waiting for a free frame slot, which is the GPU holding the CPU back |
| `record` | The game's render: recording its draws, lights and overlay |
| `submit` | Culling, light binning, encoding the passes and committing them |
| `gpu` | The GPU executing the frame's command buffer, start to end |

and counted: `steps`, `draws`, `scene_draws`, `shadow_draws`, `lights`, `dropped_lights`, and the
scenario's own (`triangles`, `bodies`, `entities`, `streamed`, `rebases`).

GPU time is how long the frame's command buffer took from start to end on the GPU. Consecutive
frames overlap there, so it can shrink when the CPU submits more slowly, and it can vary with the
GPU's clock when a scenario leaves the GPU mostly idle.

### Traces

`run --trace FILE` also records a timeline: every span on every thread (each round, and in each
frame `frame`, `update`, `physics`, `render`, `begin` and `submit`), as a Chrome trace file that
[Perfetto](https://ui.perfetto.dev) opens. Drag the file onto the page. Spans come from
`stickshift_perf::trace`; engine code adds one with `let _span = trace::span("name");`, and it
costs one atomic load while no trace is recording. A traced run spends a little time recording
each span, so `compare` warns about traced files; measure and trace in separate runs.

### Scenarios

| Scenario | What it exercises |
|---|---|
| `cubes-100` | 100 cubes, half textured, under the sun with shadows |
| `cubes-1000` | 1,000 cubes with shadows |
| `cubes-1000-no-shadows` | 1,000 cubes, shadows off |
| `cubes-1000-lights-256` | 1,000 cubes and 256 point lights, binned every frame |
| `cubes-1000-particles-60k` | 1,000 cubes and 60,000 live particles |
| `cubes-5000` | 5,000 cubes with shadows: bound by draw calls |
| `spheres-16-dense` | 16 spheres of 65,536 triangles each: a million triangles, bound by the GPU |
| `physics-1000` | 1,000 boxes falling onto the ground and piling up, drawn |
| `ecs-20k` | 20,000 entities moved and turned every update by a query; nothing drawn |
| `streaming` | A road streamed past at 40 m/s: spawning and despawning slots, a floating-origin rebase every kilometre, crates falling onto the road, 64 lamps lit |

Scenarios are deterministic: the same frames do the same work in every round and every run, and a
test checks that each one's counters match between rounds. Changing what a scenario does changes
its numbers, so a change to one bumps its `version` and lands in a pull request of its own;
`compare` will not set two versions side by side.

### How compare decides

Frame times are skewed (a tail of slow frames) and drift a little from round to round, so
`compare` works on **medians** of every frame of every round. The 95% interval on the ratio of two
medians comes from a **hierarchical bootstrap** of 2,000 resamples: rounds are resampled first,
so round-to-round drift widens the interval, then frames within each round in blocks of 16, so a
stretch of slow frames stays together as it happened. The same resamples give an interval on the
difference of the medians, which is what decides when the base is too small for a ratio (4 µs →
53 µs is a clear 49 µs, but a ratio of 13 whose interval is as wide as the noise in 4 µs). The
random numbers have fixed seeds, so the same files always give the same report.

### How we know it works

Two checks, on the M3 Max below, plugged in but with other work running (a load average of 7 to
11), at the commit whose engine is `v0.4.1`:

- **No change finds no change.** `scripts/bench-ab.sh --base HEAD` set the same build against
  itself, four pairs, 20 rounds a side: 0 slower, 0 faster, 45 no change, 4 noisy, 21 too small.
  The noisy four are `begin` waits of about 12 µs, and physics-1000's GPU time, which settles at
  either about 0.35 or about 0.60 ms for a whole run. Every scenario's frame-time interval stayed
  within ±2.6%.
- **A planted slowdown is found, at its size.** `run --spin-us 50` makes every update busy-wait
  50 µs. Alternated with plain runs, four pairs: `update` was *SLOWER* by 0.050 ms in all ten
  scenarios, and frame time was *SLOWER* in nine, by close to what 50 µs is of each frame:

  | Scenario | Frame median (plain) | 50 µs of it | Measured |
  |---|---:|---:|---:|
  | `cubes-100` | 0.101 ms | +49% | +2.4% |
  | `cubes-1000` | 0.294 ms | +17.0% | +17.2% |
  | `cubes-1000-no-shadows` | 0.212 ms | +23.6% | +23.5% |
  | `cubes-1000-lights-256` | 0.315 ms | +15.9% | +15.5% |
  | `cubes-1000-particles-60k` | 0.297 ms | +16.8% | +17.7% |
  | `cubes-5000` | 1.27 ms | +3.9% | +4.4% |
  | `spheres-16-dense` | 0.751 ms | +6.7% | no change |
  | `physics-1000` | 3.12 ms | +1.6% | +2.3% |
  | `ecs-20k` | 0.227 ms | +22.0% | +21.4% |
  | `streaming` | 0.147 ms | +34.0% | +29.4% |

  Where the GPU sets the pace, the spin mostly replaces the CPU's wait for a free frame slot
  instead of adding to the frame: `begin` in `cubes-100` fell from 0.052 to 0.002 ms, and
  `spheres-16-dense` did not change. The report's *faster* rows in this check are that wait and
  GPU times, which shrink when the CPU submits more slowly (see [the tool](#the-tool)).

Run both again after changing how `run` or `compare` works.

## Results

Medians, in milliseconds, of every measured frame: 1920 × 1080 with 4× MSAA, as `run` sets up.
– is under 5 µs.

### Apple M3 Max (40-core GPU, 48 GB), macOS 26.6.2

`v0.4.1`, December 2026, on AC power, from the eight runs of the no-change check above (12,000
frames per scenario):

| Scenario | Frame (median / p99) | Update | Physics | Begin | Record | Submit | GPU | Draws (scene / shadow) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `cubes-100` | 0.100 / 0.246 | – | – | 0.052 | 0.006 | 0.041 | 0.137 | 100 / 100 |
| `cubes-1000` | 0.292 / 0.348 | – | – | 0.012 | 0.043 | 0.235 | 0.159 | 1,000 / 1,000 |
| `cubes-1000-no-shadows` | 0.206 / 0.304 | – | – | 0.012 | 0.040 | 0.152 | 0.080 | 1,000 / 0 |
| `cubes-1000-lights-256` | 0.310 / 0.374 | – | – | 0.012 | 0.045 | 0.253 | 0.271 | 1,000 / 1,000 |
| `cubes-1000-particles-60k` | 0.296 / 0.493 | – | – | 0.012 | 0.043 | 0.239 | 0.407 | 1,000 / 1,000 |
| `cubes-5000` | 1.32 / 1.54 | – | – | 0.050 | 0.213 | 1.06 | 0.477 | 4,969 / 5,000 |
| `spheres-16-dense` | 0.741 / 0.897 | – | – | 0.714 | – | 0.024 | 0.934 | 16 / 16 |
| `physics-1000` | 3.23 / 4.09 | – | 2.88 | 0.013 | 0.050 | 0.289 | 0.561 | 1,001 / 1,001 |
| `ecs-20k` | 0.214 / 0.247 | 0.196 | – | – | – | 0.016 | 0.057 | 0 / 0 |
| `streaming` | 0.144 / 0.266 | – | 0.037 | – | 0.017 | 0.072 | 0.175 | 237 / 253 |

What it says:

- **Physics is the heaviest work on the CPU.** 1,000 boxes in a pile take 2.88 ms of a 3.23 ms
  frame, on one thread: the first thing parallel physics should win back.
- **Draw calls are the next.** 5,000 cubes spend 1.06 ms in `submit` (culling, encoding two
  passes) and 0.21 ms recording, about 0.25 µs a draw as before. Instancing would cut both.
- **The dense spheres are bound by the GPU.** The CPU spends 0.71 ms of its 0.74 ms frame waiting
  in `begin` for a frame slot.
- **The engine loop costs nothing measurable here.** `cubes-1000` takes 0.292 ms through the
  loop, against 0.28 ms for the renderer alone in the earlier example.

### Adding results

Run `scripts/bench-ab.sh --base HEAD` on another machine, plugged in. If its report says no
change, `stickshift-bench summary target/bench/ab-<time>/*.json` prints the table for all eight
runs. Add a section with the report's machine line, the OS, the engine version and the table.

### What a recording costs

The scenarios do not record. `stickshift-bench`'s `recording_cost` example does: it runs a
1920 × 1080 offscreen frame through a `Session` at 60 frames a second, with and without a 720p
recording of every frame, and prints each frame's time on the game's thread.

```sh
cargo run --release -p stickshift-bench --example recording_cost            # 600 frames a run
cargo run --release -p stickshift-bench --example recording_cost -- 300 t.json  # and a trace
```

On the M3 Max (December 2026, AC power, two processes each, alternating), what a recording adds
to the game's thread, frame by frame:

| | Median | p99 |
|---|---:|---:|
| Before step 3 (`abbecca`): the encoder on the game's thread | 1.02 / 1.06 ms | 2.04 / 0.95 ms |
| Step 3: the encoder on `ss-video` | 0.48 / 0.47 ms | 1.03 / 1.24 ms |

Half the cost left the game's thread: a trace shows `ss-video` spending a median 0.51 ms on each
frame. What is left is the capture itself (scaling the frame on the GPU and copying it out of the
read-back buffer). The first recording in a process now drops about four frames near its start:
AVFoundation takes about 0.1 s to start its first encoder (7 ms after that), which the game's thread
used to wait for.

## Earlier results: the renderer example

Before `stickshift-bench`, a renderer-only example (`examples/bench.rs` in `stickshift-render`,
since retired) drew the same grids straight into a `MetalRenderer`, without the engine loop. Its
**CPU time** ran from `begin_frame` through the submit (recording, light binning and encoding);
**GPU time** was the command buffer's execution time; **Frames/s** was frames over wall time with
three frames in flight and no vsync. Means and 95th percentiles over 300 frames after 60 of warm-up.

#### Apple M3 Max (40-core GPU, 48 GB), macOS 26.6.2

`v0.2` development build (point and spot lights), November 2026:

| Scenario | Draws | Triangles | CPU ms (mean / p95) | GPU ms (mean / p95) | Frames/s |
|---|---:|---:|---:|---:|---:|
| 100 cubes | 100 | 1,200 | 0.12 / 0.23 | 0.14 / 0.24 | 8147 |
| 1,000 cubes | 1,000 | 12,000 | 0.28 / 0.28 | 0.16 / 0.16 | 3610 |
| 1,000 cubes, shadows off | 1,000 | 12,000 | 0.20 / 0.24 | 0.08 / 0.08 | 4852 |
| 1,000 cubes, 64 lights | 1,000 | 12,000 | 0.28 / 0.29 | 0.19 / 0.19 | 3526 |
| 1,000 cubes, 256 lights | 1,000 | 12,000 | 0.29 / 0.31 | 0.27 / 0.28 | 3382 |
| 5,000 cubes | 5,000 | 60,000 | 1.17 / 1.24 | 0.47 / 0.48 | 853 |
| 16 dense spheres (1M triangles) | 16 | 1,048,576 | 0.74 / 0.86 | 0.92 / 0.96 | 1337 |

The scenarios without lights match the `v0.1.0` build's figures within run-to-run noise.

`v0.3` development build (GPU particles), November 2026:

| Scenario | Draws | Triangles | CPU ms (mean / p95) | GPU ms (mean / p95) | Frames/s |
|---|---:|---:|---:|---:|---:|
| 100 cubes | 100 | 1,200 | 0.13 / 0.27 | 0.14 / 0.25 | 7667 |
| 1,000 cubes | 1,000 | 12,000 | 0.29 / 0.31 | 0.18 / 0.39 | 3481 |
| 1,000 cubes, shadows off | 1,000 | 12,000 | 0.21 / 0.26 | 0.10 / 0.20 | 4763 |
| 1,000 cubes, 64 lights | 1,000 | 12,000 | 0.30 / 0.34 | 0.21 / 0.42 | 3360 |
| 1,000 cubes, 256 lights | 1,000 | 12,000 | 0.31 / 0.40 | 0.31 / 0.59 | 3191 |
| 1,000 cubes, 10,000 particles | 1,000 | 12,000 | 0.30 / 0.38 | 0.29 / 0.42 | 3363 |
| 1,000 cubes, 60,000 particles | 1,000 | 12,000 | 0.31 / 0.50 | 0.41 / 0.54 | 3149 |
| 1,000 cubes, 60,000 alpha particles | 1,000 | 12,000 | 0.31 / 0.48 | 0.41 / 0.51 | 3167 |
| 5,000 cubes | 5,000 | 60,000 | 1.22 / 1.27 | 0.48 / 0.50 | 817 |
| 16 dense spheres (1M triangles) | 16 | 1,048,576 | 0.78 / 1.01 | 0.96 / 1.12 | 1265 |

The scenarios without particles match the `v0.2` figures within run-to-run noise.

Repeated runs agree within a few percent.

### What those numbers said

- **Draw calls cost CPU time, about 0.24 µs each.** CPU time grows with the number of draws, from
  0.12 ms for 100 to 1.17 ms for 5,000, because every draw writes its own uniforms and is encoded
  twice (shadow pass and scene pass). That is cheap here, but it is the first cost to watch on
  slower CPUs; instancing repeated meshes would cut it.
- **The shadow pass is about half the GPU time** of a simple scene. Turning shadows off takes
  1,000 cubes from 0.16 ms to 0.08 ms of GPU time.
- **Lights are cheap where they are binned.** 256 point lights add 0.11 ms of GPU time to 1,000
  cubes at 1080p, and 0.01 to 0.02 ms of CPU time for binning them. Each fragment shades only the
  lights in its own cluster (see [ARCHITECTURE §4c](ARCHITECTURE.md#4c-point-and-spot-lights)),
  so the cost follows how much of the screen each light covers more than how many there are.
- **Particles cost GPU time, not CPU time.** 60,000 live particles add about 0.23 ms of GPU time
  to 1,000 cubes at 1080p (0.18 to 0.41 ms), additive or alpha alike, and nothing measurable on the
  CPU: the CPU plans per emitter and per burst, and the particles are moved and drawn on the GPU
  (see [ARCHITECTURE §4d](ARCHITECTURE.md#4d-particles)). 10,000 cost about 0.1 ms.
- **Triangle count is cheap on this GPU.** A million triangles across 16 draws takes 0.92 ms of GPU
  time and 0.74 ms of CPU time (mostly encoding two passes over large index buffers).
- **Nothing here is near a frame budget.** The heaviest scenario uses well under 10% of a 120 Hz
  frame on either processor.

### Adding results

Run the example on another machine and add a section for it: the device (the first line of the
output), the OS version, the engine version or commit, and the table.
