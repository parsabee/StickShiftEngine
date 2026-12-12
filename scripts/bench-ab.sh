#!/usr/bin/env bash
# Measure a change: the engine's performance at a base commit (default: main)
# against the working tree, as a Markdown report for the pull request.
#
#   scripts/bench-ab.sh                         main vs the working tree
#   scripts/bench-ab.sh --base v0.4.1           another base
#   scripts/bench-ab.sh --base HEAD             an A/A run: the noise floor
#   scripts/bench-ab.sh --pairs 6 -- --only physics-1000,streaming
#
# It builds stickshift-bench at the base commit (in a git worktree under
# target/bench, with its own target directory) and in the working tree, both
# --release, then runs them alternately, base-head then head-base (ABBA), so any
# drift over the session lands on both sides alike. Each run is its own process
# doing every scenario's rounds. Arguments after `--` go to every `run`.
#
# Results and the report go to target/bench/ab-<time>/. Plug the Mac in and
# close what you can first: the report warns about battery power, Low Power
# Mode, thermal pressure and a busy machine, but cannot undo them.
set -euo pipefail

base_ref="main"
pairs=4
threshold=2
run_args=()
while [ $# -gt 0 ]; do
  case "$1" in
    --base) base_ref="$2"; shift 2 ;;
    --pairs) pairs="$2"; shift 2 ;;
    --threshold) threshold="$2"; shift 2 ;;
    --) shift; run_args=("$@"); break ;;
    -h|--help) sed -n '2,19p' "$0"; exit 0 ;;
    *) echo "bench-ab: unknown argument '$1' (see --help)" >&2; exit 2 ;;
  esac
done

root=$(git rev-parse --show-toplevel)
base_sha=$(git -C "$root" rev-parse --verify "${base_ref}^{commit}")
bench="$root/target/bench"
src="$bench/base-src"
out="$bench/ab-$(date +%Y%m%d-%H%M%S)"
mkdir -p "$out"

# A fresh worktree at the base commit; its build directory is kept between runs
# so rebuilding the base is incremental.
git -C "$root" worktree remove --force "$src" >/dev/null 2>&1 || rm -rf "$src"
git -C "$root" worktree prune
git -C "$root" worktree add --detach "$src" "$base_sha" >/dev/null
trap 'git -C "$root" worktree remove --force "$src" >/dev/null 2>&1 || true' EXIT
if [ ! -d "$src/crates/stickshift-bench" ]; then
  echo "bench-ab: $base_ref ($base_sha) has no stickshift-bench to measure with" >&2
  exit 1
fi

echo "Building base $base_ref (${base_sha:0:7})…"
CARGO_TARGET_DIR="$bench/base-target" \
  cargo build --release --quiet -p stickshift-bench --manifest-path "$src/Cargo.toml"
echo "Building head (the working tree)…"
cargo build --release --quiet -p stickshift-bench --manifest-path "$root/Cargo.toml"
base_bin="$bench/base-target/release/stickshift-bench"
head_bin="$root/target/release/stickshift-bench"

run() { # side pair
  local bin="$base_bin"
  [ "$1" = head ] && bin="$head_bin"
  echo "  pair $2/$pairs: $1"
  "$bin" run --out "$out/$1-$2.json" ${run_args[@]+"${run_args[@]}"} >/dev/null 2>"$out/$1-$2.log" \
    || { cat "$out/$1-$2.log" >&2; exit 1; }
}
echo "Running $pairs pairs, alternating…"
for i in $(seq 1 "$pairs"); do
  if [ $((i % 2)) -eq 1 ]; then run base "$i"; run head "$i"; else run head "$i"; run base "$i"; fi
done

"$head_bin" compare --threshold "$threshold" \
  --base "$out"/base-*.json --head "$out"/head-*.json | tee "$out/report.md"
echo
echo "Report: $out/report.md"
