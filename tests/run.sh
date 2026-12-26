#!/usr/bin/env bash
# Runs every test at the same time, each in its own process. No AI cost, no network, no desktop alerts.
cd "$(dirname "$0")" || exit 1
for f in test_loop.Loop test_merge.Merge test_accounts.Accounts; do grep -oP '(?<=def )test_\w+' "${f%.*}.py" | sed "s/^/$f./"; done |
  xargs -P 12 -I{} sh -c 'if o=$(python3 -W ignore -m unittest {} 2>&1); then echo "PASS {}"; else echo "FAIL {}"; echo "$o" | tail -12; exit 1; fi'
