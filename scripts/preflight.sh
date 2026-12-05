#!/usr/bin/env bash
# Stick Shift Engine toolchain preflight — verifies the project's build/runtime
# dependencies are installed. Run this before your first build; CI runs it too.
# Exits non-zero if a REQUIRED tool is missing.
#
#   ./scripts/preflight.sh               check what's needed to build the engine
#   ./scripts/preflight.sh --metallib    ALSO require the precompiled .metallib toolchain
#
# Three tiers:
#   * Required  — build + run the engine on macOS. The engine builds on a Mac; the
#                 currently supported platforms are macOS (Metal) and the browser
#                 (WebAssembly and WebGPU).
#   * .metallib — full Xcode (metal/metallib shader compiler). Only a warning by
#                 default; a hard requirement with --metallib (needed for release
#                 builds with precompiled shaders).
#   * Web       — rustup's wasm32-unknown-unknown target and wasm-bindgen, to build a
#                 game for the browser. Only ever a warning.
set -uo pipefail

MIN_RUST="1.91.0"
metallib=0
[ "${1:-}" = "--metallib" ] && metallib=1
fail=0

green="\033[32m"; red="\033[31m"; yellow="\033[33m"; reset="\033[0m"
ok()   { printf "  ${green}ok${reset}      %-16s %s\n" "$1" "$2"; }
miss() { printf "  ${red}MISSING${reset} %-16s %s\n" "$1" "$2"; fail=1; }
warn() { printf "  ${yellow}warn${reset}    %-16s %s\n" "$1" "$2"; }
have() { command -v "$1" >/dev/null 2>&1; }

# Emit MISSING when in the given tier is required, otherwise a warn.
need() { # tier_is_required  name  hint
  if [ "$1" -eq 1 ]; then miss "$2" "$3"; else warn "$2" "$3"; fi
}

echo "Platform:"
if [ "$(uname -s)" = "Darwin" ]; then
  ok "macOS" "$(sw_vers -productVersion 2>/dev/null)"
else
  miss "macOS" "Stick Shift Engine builds on macOS (raw Metal), the browser build included"
fi

echo
echo "Required (build + run the engine on macOS):"
if have cargo && have rustc; then
  rv=$(rustc --version 2>/dev/null | awk '{print $2}')
  if [ "$(printf '%s\n%s\n' "$MIN_RUST" "$rv" | sort -V | head -1)" = "$MIN_RUST" ]; then
    ok "rust" "$rv (>= $MIN_RUST)"
  else
    miss "rust" "$rv found; need >= $MIN_RUST (see rust-toolchain.toml)"
  fi
else
  miss "rust" "install from https://rustup.rs (or: brew install rust)"
fi
if have clang; then
  ok "clang" "$(clang --version 2>/dev/null | head -1 | sed 's/ (.*//')"
else
  miss "clang" "install Command Line Tools: xcode-select --install"
fi
if xcrun --sdk macosx --show-sdk-path >/dev/null 2>&1; then
  ok "macOS SDK" "$(xcrun --sdk macosx --show-sdk-version 2>/dev/null)"
else
  miss "macOS SDK" "xcode-select --install"
fi

echo
echo "Required for precompiled .metallib shaders:"
if xcode-select -p 2>/dev/null | grep -q "Xcode.app"; then
  ok "Xcode" "$(xcode-select -p)"
else
  need "$metallib" "Xcode" "install Xcode.app, then: sudo xcode-select -s /Applications/Xcode.app"
fi
if xcrun -sdk macosx metal --version >/dev/null 2>&1; then
  ok "metal" "shader compiler present"
else
  need "$metallib" "metal/metallib" "needs full Xcode (Xcode 16.3+: xcodebuild -downloadComponent MetalToolchain)"
fi

echo
echo "For the browser (WebAssembly):"
if have rustup; then
  if rustup target list --installed 2>/dev/null | grep -q "^wasm32-unknown-unknown$"; then
    ok "target" "wasm32-unknown-unknown"
  else
    warn "target" "rustup target add wasm32-unknown-unknown"
  fi
else
  warn "rustup" "Homebrew rust is host-only; install rustup for the wasm32 target"
fi
if have wasm-bindgen; then
  ok "wasm-bindgen" "$(wasm-bindgen --version 2>/dev/null | awk '{print $2}')"
else
  warn "wasm-bindgen" "cargo install wasm-bindgen-cli (the version in Cargo.lock)"
fi

echo
if [ "$fail" -ne 0 ]; then
  echo -e "${red}preflight: FAILED${reset} — install the MISSING required tools above."
  exit 1
fi
echo -e "${green}preflight: OK${reset}"
