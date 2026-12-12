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
  small* when both medians are under 5 µs.
- **Workload changes** lists counters (draws, lights, entities…) that differ between the sides:
  part of any change is then different work, not the same work done faster or slower.
- **Not compared** lists scenarios only one side ran, or whose version changed.

A scenario bound by the GPU hides changes on the CPU: the CPU already waits for a frame slot
(`begin`), so CPU time saved or added moves the wait, not the frame. Read `begin` and `gpu` next to
`frame`.

## The tool

```sh
cargo run --release -p stickshift-bench -- list
cargo run --release -p stickshift-bench -- run [--rounds N] [--frames N] [--warmup N] [--only A,B] [--out FILE]
cargo run --release -p stickshift-bench -- compare --base FILE... --head FILE... [--threshold PERCENT]
```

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
stretch of slow frames stays together as it happened. The random numbers have fixed seeds, so the
same files always give the same report.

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
