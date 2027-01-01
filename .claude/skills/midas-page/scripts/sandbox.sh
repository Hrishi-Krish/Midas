#!/bin/sh
# A private Midas from this copy of the code, on a made-up shop project. Its `claude` is the stand-in of the tests, so it costs nothing.
# Run it in the repository's top folder. Usage: sandbox.sh [port]
set -e
top=$(pwd)
[ -f "$top/backend/Cargo.toml" ] || { echo "Run this in the top folder of the Midas repository." >&2; exit 1; }
port=${1:-8950}
out=${CARGO_TARGET_DIR:-$top/backend/target}
(cd backend && cargo build --locked --bins)
box=$(mktemp -d "${TMPDIR:-/tmp}/midas-sandbox.XXXXXX")
trap 'rm -rf "$box"' EXIT
trap 'exit 130' INT TERM
mkdir -p "$box/fake" "$box/bin" "$box/home" "$box/data" "$box/shop/docs"
cp "$out/debug/midas" "$box/bin/midas"
cp "$out/debug/fake-claude" "$box/bin/claude"
cat > "$box/shop/docs/requirements.md" <<'M'
# Shop

## Must have

- **SHOP-001 Export orders** Download orders as a file.
- **SHOP-002 Search products** One search box on every page.

## Should have

- **SHOP-010 Dark theme** For the evening.
M
(cd "$box/shop" && git init -q -b main && git add -A && git -c user.name=Sandbox -c user.email=sandbox@example.invalid commit -q -m Start)
node -e '
const fs = require("fs"), [base, box, port] = process.argv.slice(1)
const c = { ...JSON.parse(fs.readFileSync(base, "utf8")), project: box + "/shop", data: box + "/data", ui_port: +port, min_free_disk_gb: 0 }
fs.writeFileSync(box + "/home/config.json", JSON.stringify(c))' "$top/backend/default-config.json" "$box" "$port"
# the page of this copy, read again at each load, so edits show at once
ln -s "$top/ui" "$box/home/ui"
echo "Folder: $box"
echo "Address: $box/midas.url"
env -u AUTOBUILD_WRITABLE -u AUTOBUILD_OFF_LIMITS FAKE_DIR="$box/fake" MIDAS_HOME="$box/home" MIDAS_URL_FILE="$box/midas.url" PATH="$box/bin:$PATH" \
  "$box/bin/midas" run --idle --no-open --project "$box/shop" &
pid=$!
trap 'kill $pid 2>/dev/null; wait $pid 2>/dev/null; rm -rf "$box"' EXIT
wait $pid
