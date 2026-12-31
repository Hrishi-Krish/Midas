---
name: midas-tests
description: How to test Midas's backend - which test file, the made-up project, the stand-in for Claude, and how to write a test that never fails by chance. Use when adding or changing anything in backend/tests/ or backend/src/, when a test fails now and then, or when a check reports a failure that your change did not cause.
---

# Tests that hold under load

No test contacts Claude, a git server on the network, or the user's own Midas.

| File in `backend/tests/` | Tests |
|---|---|
| `loop.rs` | the whole loop with a scripted Claude and a scripted outside world |
| `merge.rs`, `land_git.rs` | commit, push and merge, with real git and servers in a temporary folder |
| `land.rs` | *Review and merge for me*: the loop together with real git |
| `project.rs`, `accounts.rs`, `health.rs`, `skills.rs`, `program.rs` | what they are named after; `program.rs` starts the real program |
| `common/mod.rs` | what they share: `ctx`, `Scripted`, `OnlyGit`, `git`, `until`, `act`, `says` |
| `fake/claude.rs` | the stand-in for `claude` |

A function without surroundings is tested beside its code, in `#[cfg(test)]`.

## A test of the loop
- `World::new()` makes the project and the program. `w.done("built")` runs until the task has that status and the loop has left it; `w.go("what", |w| ..)` runs until something is true.
- `act(&w.r, json!({"action": ..}))` does what a button does. It returns the refusal, or `None`.
- `w.flag("fail-tester")` changes one turn of one agent: `<what>-<agent>`, and each works once. Read `fake/claude.rs` for all of them; `hang` holds an agent until it gets a message.
- `w.ws.fail("lint", "...")` makes the next checks fail. `before_checks` runs just before checks.
- `w.again(idle)` starts the program again on what it saved. Use it for everything that has to survive a restart.
- A new field in an agent's answer goes into `fake/claude.rs` as well.

## Never by chance
Most failed checks of earlier tasks were tests with a race, in code the task had not touched. They pass alone and fail while other tests run.

- **Never sleep and then look.** Wait for the thing itself with `until`, `w.go` or `w.done`.
- **Order**: if two things must come one after the other, wait for the first before you start the second.
- **Something short**: do not try to catch it by looking often. Hold it with `hang`, look, and let it go on; or look from `before_checks`.
- **Nothing happened**: wait for something later that proves it, then look.
- Ports, folders and `HOME` belong to one test. Never use a fixed port or a real folder of the user.

## When a check fails that you did not cause
1. Run that test alone, and then under load:
   ```bash
   cd backend && for i in 1 2 3 4 5 6 7 8 9 10; do cargo test --locked --test loop || break; done
   ```
2. If it also fails without your change, it is a race: mend the wait, with the same assertions. Never loosen or skip a test, or give it only more time.
3. Say in your result what the race was.

Inside a Midas agent, `AUTOBUILD_WRITABLE` and `AUTOBUILD_OFF_LIMITS` are set. No test may depend on them; the script of `midas-finish` takes them away.
