#!/usr/bin/env bash
# One reproducible local run. The app under test uses a disposable home.
set -euo pipefail
cd "$(dirname "$0")/.."
# Keep cargo and rustc on the same selected toolchain when both rustup and
# Homebrew are on PATH. The system toolchain still works without rustup.
if command -v rustup >/dev/null && cargo_bin="$(rustup which cargo 2>/dev/null)"; then
    export PATH="$(dirname "$cargo_bin"):$PATH"
fi
export MACOSX_DEPLOYMENT_TARGET=14.0
export VECLIB_MAXIMUM_THREADS=1 OMP_NUM_THREADS=1 OPENBLAS_NUM_THREADS=1
scratch="$(mktemp -d "${TMPDIR:-/tmp}/byteward-tests.XXXXXXXX")"
trap 'rm -rf -- "$scratch"' EXIT
# macOS often spells TMPDIR via /var. Match the canonical paths required
# by the production cleanup preflight, including for fixtures under HOME.
scratch="$(cd "$scratch" && pwd -P)"
mkdir "$scratch/home"

cargo build --locked --release --lib --example decision_audit
cargo test --locked --release
# SwiftPM may otherwise reuse an executable linked to an older static library.
HOME="$scratch/home" BYTEWARD_TEST_HOME="$scratch/home" swift test --build-path "$scratch/swift"
python3 -B -m unittest discover -s scripts/decision_eval -p 'test_*.py'
python3 -B scripts/decision_eval/verify.py --builds --output dist/DecisionValidation "$@"
