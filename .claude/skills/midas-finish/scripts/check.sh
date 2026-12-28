#!/bin/sh
# Runs the checks for what changed since dev, committed or not. Run it in the repository's top folder.
# check.sh [--quick] [--all]    --quick: without the tests    --all: also what did not change
quick= all= bad=
for x; do case $x in --quick) quick=1 ;; --all) all=1 ;; *) echo "Unknown: $x" >&2; exit 2 ;; esac; done
[ -f backend/Cargo.toml ] || { echo "Run this in the top folder of the Midas repository." >&2; exit 2; }
# the tests start agents of their own, which must not inherit the limits of the one that runs this
unset AUTOBUILD_WRITABLE AUTOBUILD_OFF_LIMITS
base=
for x in origin/dev dev; do base=$(git merge-base HEAD "$x" 2>/dev/null) && break; done
changed=$( { git diff --name-only "${base:-HEAD}"; git ls-files --others --exclude-standard; } | sort -u)
touched() { [ -n "$all" ] || printf '%s\n' "$changed" | grep -Eq "$1"; }
said=$(mktemp -d); trap 'rm -rf "$said"' EXIT
try() { # name, folder, command
  name=$1 dir=$2; shift 2
  if (cd "$dir" && "$@") >"$said/$name.out" 2>&1; then echo "ok      $name"; else echo "FAILED  $name"; : >"$said/$name.bad"; fi
}
rust() {
  try "$1-format" "$1" cargo fmt --check
  try "$1-clippy" "$1" cargo clippy --all-targets --all-features --locked -- -D warnings
  [ -n "$quick" ] || try "$1-tests" "$1" cargo test --locked
}
page() {
  node -e '
    const { spawnSync } = require("child_process"), all = [...require("fs").readFileSync("ui/index.html", "utf8").matchAll(/<script>([^]*?)<\/script>/g)]
    if (!all.length) { console.error("There is no script in ui/index.html."); process.exit(1) }
    for (const m of all) { const r = spawnSync(process.execPath, ["--check", "--input-type=module", "-"], { input: m[1], encoding: "utf8" }); if (r.status) { console.error(r.stderr); process.exitCode = 1 } }'
}
# What does not depend on each other runs side by side. The two crates take turns: each build uses every core.
if touched '^ui/index\.html$'; then try page-script . page & fi
if touched '^\.claude/hooks/|^\.claude/settings\.json$'; then try hooks . python3 -m unittest discover -s .claude/hooks & fi
{
  # the page, the prompts and the default settings are built into the program, and the tests read config.json
  if touched '^(backend/|ui/|config\.json$)'; then rust backend; fi
  if touched '^desktop/'; then rust desktop; fi
} &
wait
for x in "$said"/*.bad; do
  [ -e "$x" ] || continue
  bad=1 name=$(basename "$x" .bad)
  echo; echo "== $name"; tail -n 60 "$said/$name.out"
done
[ -z "$bad" ] || exit 1
ls "$said" | grep -q . || echo "Nothing that has a check was changed."
