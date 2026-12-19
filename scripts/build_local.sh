#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
echo "==> cargo build --release"
cargo build --release
echo "==> 成品: target/release/dji-video-merge"
echo "==> 运行测试: cargo test"
