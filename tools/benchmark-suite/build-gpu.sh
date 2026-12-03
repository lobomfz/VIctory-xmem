#!/usr/bin/env bash
set -euo pipefail

repo=$(cd -- "$(dirname -- "$0")/../.." && pwd)
cd "$repo"
command -v jq >/dev/null || { echo "Install jq to locate Cargo's Windows test executable." >&2; exit 1; }
git diff --quiet HEAD -- Cargo.toml Cargo.lock crates || {
    echo "Commit the production source changes before building a revision-bound GPU probe." >&2
    exit 1
}
export BENCH_GPU_REVISION
BENCH_GPU_REVISION=$(git rev-parse --verify HEAD)

build_log=$(mktemp)
trap 'rm -f -- "$build_log"' EXIT

case "$(uname -s)" in
    Linux)
        PKG=victory-gpu PROFILE=release ./build.sh test --lib --no-run --message-format=json >"$build_log"
        ;;
    MINGW*|MSYS*|CYGWIN*)
        cargo test --locked --release -p victory-gpu --lib --no-run --message-format=json >"$build_log"
        ;;
    *)
        echo "Build the GPU test binary on Linux with the project MSVC SDK or on native Windows." >&2
        exit 1
        ;;
esac

test_exe=$(jq -er -s '
    [ .[] | select(.reason == "compiler-artifact" and .target.name == "victory_gpu"
        and .profile.test == true and .executable != null) | .executable ]
    | if length == 1 then .[0] else error("expected one victory_gpu test executable") end
' "$build_log")
destination="$repo/local/benchmarks/gpu"
mkdir -p "$destination"
candidate=$(mktemp "$destination/rtbench.XXXXXX")
trap 'rm -f -- "$build_log" "$candidate"' EXIT
cp -- "$test_exe" "$candidate"
chmod +x "$candidate"
mv -f -- "$candidate" "$destination/rtbench.exe"
printf 'Built %s for %s\n' "$destination/rtbench.exe" "$BENCH_GPU_REVISION"
