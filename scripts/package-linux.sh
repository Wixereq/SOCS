#!/usr/bin/env bash
# Builds a SOCS AppImage in target/release/bundle/appimage/.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

triple=$(rustc -vV | sed -n 's/^host: //p')
# Resolve and bundle distribution libraries rather than vendor SDK copies that may come first in
# the library path (for example CUDA's libOpenCL in /opt/cuda).
export LD_LIBRARY_PATH="/usr/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"

echo "==> Building the frontend"
if command -v npm >/dev/null; then
  npm --prefix desktop run build
else
  (cd desktop && node node_modules/typescript/bin/tsc --noEmit && node node_modules/vite/bin/vite.js build)
fi

echo "==> Building the recording engine"
# The engine sits in usr/bin of the AppImage; let it find the bundled libraries in usr/lib.
cargo rustc --locked --release -p socs --bin socs -- -C 'link-arg=-Wl,-rpath,$ORIGIN/../lib'
mkdir -p desktop/src-tauri/binaries
cp target/release/socs "desktop/src-tauri/binaries/socs-$triple"

echo "==> Bundling the AppImage"
(cd desktop && node node_modules/@tauri-apps/cli/tauri.js build --config src-tauri/bundle/linux.json)

ls -1 target/release/bundle/appimage/*.AppImage
