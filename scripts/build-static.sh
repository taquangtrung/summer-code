#!/usr/bin/env bash
# Build a static `summer` for x86_64 Linux, to copy into containers that do
# not share this machine's libc: the benchmark task images (see
# bench/harbor/README.md) run Debian, Ubuntu, and Alpine alike.
#
# **Built in Docker, against musl.** A glibc build runs only where the glibc
# is at least as new as the one it was linked against, and the musl target
# needs `musl-gcc` for the tree-sitter grammars and `ring`, which this machine
# may not have. The container brings both and leaves nothing installed here.
#
# The parent directory is mounted, not just this repository, so the sibling
# Cherry checkout `.cargo/local.toml` patches in is reachable at the same
# relative path. The binary lands at target/static/x86_64-unknown-linux-musl/release/summer.
set -euo pipefail

BLUE='\033[0;34m'; GREEN='\033[0;32m'; NC='\033[0m'
info()    { printf "${BLUE}[static]${NC} %s\n" "$1"; }
success() { printf "${GREEN}[static]${NC} %s\n" "$1"; }

readonly IMAGE="rust:1.100-bookworm"
readonly TARGET="x86_64-unknown-linux-musl"
# A named volume, so the registry is downloaded once rather than per build, and
# root-owned files from the container never land in this user's ~/.cargo.
readonly REGISTRY_VOLUME="summer-static-cargo-registry"

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
parent="$(dirname "$repo")"
name="$(basename "$repo")"

config_flags=""
if [[ -f "$repo/.cargo/local.toml" ]]; then
    config_flags="--config .cargo/local.toml"
fi

info "building $TARGET in $IMAGE"
docker run --rm \
    -v "$parent:/work" \
    -v "$REGISTRY_VOLUME:/usr/local/cargo/registry" \
    -w "/work/$name" \
    -e CARGO_TARGET_DIR="/work/$name/target/static" \
    -e CC_x86_64_unknown_linux_musl=musl-gcc \
    "$IMAGE" \
    bash -c "
        set -euo pipefail
        apt-get update -qq && apt-get install -y -qq musl-tools >/dev/null
        rustup target add $TARGET >/dev/null
        cargo build $config_flags --release --locked -p summer-code --target $TARGET
        chown -R $(id -u):$(id -g) target/static
    "

binary="$repo/target/static/$TARGET/release/summer"
success "built $binary ($(du -h "$binary" | cut -f1))"
