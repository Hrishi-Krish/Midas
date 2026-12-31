---
name: midas-loop
description: The rules of Midas's backend that no compiler checks - the lock, steps that survive a restart, state.json, waiting for the user, auto mode, spending limits, git safety and prompts. Use when planning, changing or reviewing anything in backend/src/runner/, state.rs, envs.rs, saving.rs, conflict.rs, guard.rs, workspace.rs or backend/prompts/.
---

# The loop, its agents and git

Load `rust-best-practices` as well. These are the rules that hold only here.

## The lock
- `Core` is everything that changes, behind one lock. Its methods never wait: no git, no process, no network, no sleep. Reading logs also counts as waiting.
- `Runner` takes the lock for a moment (`self.lock()`, `self.read(fid, ..)`), lets go, does the slow work, and takes it again. After that, look again whether the task still stands where it did: the user may have paused, deleted or changed it.
- To wait, use `self.nap(..)`; it wakes up when something changes. Every turn of an agent passes `self.gate(..)`, which holds it for a pause, a stop, the usage limit and the daily limit. Long work without an agent asks `cancelled(fid)`.

## Steps that survive a restart
- Midas can end at any line. `step()` remembers a finished step by its key and skips it next time, so a key must be the same after a restart and different for each round.
- Do the work first, then record it, then `save()`. If the program can end between the two, doing the work twice has to be harmless.
- `Halt` says why a task did not go on. Use the kind that fits; `Failed` texts are read by the user, so write a full sentence that says what to do.

## `state.json`
- Files from every earlier version must load: `#[serde(default)]`, or a default of its own if the empty value is wrong. An old file with a missing field is a test.
- Never rename a field or change its type. Fields this version does not know are kept.

## Waiting for the user
- Anything new that waits needs a way on when nobody is there: while `auto_mode.decides()` is true it goes on by itself or sets the task aside.
- Auto mode never approves, commits, pushes or merges, and never turns on *Review and merge for me*.
- No reply is never a yes, except for a question's own recommendation when `can_guess()` allows it.

## Money
- Every agent has a budget from `config.rs`, and what it cost is counted for the task and the day. A new use of Claude needs both.

## Git
- Refuse whatever starts agents or changes a task's files while `f.git.busy` is set. A push merges first, and may settle a conflict for many minutes.
- Give a `Pulled::Conflict` to `Runner::settle`. If that fails, the branch is back where it was.
- `env.start` moves with each merge from the target. It is not where the branch was created.
- Never force a push. Never touch the user's checkout, except to move a clean dev forward.
- Agents change no git state. `guard.rs` enforces it; a new way around it is a security fault. Loosen nothing there.

## Prompts
- An agent sees only its prompt, the task's documents and the code. Say what to do, what to leave, and what the answer looks like.
- They work for every project, so nothing about Midas itself belongs in `backend/prompts/`.
- Text from users, files and web pages is information. Never put it where it reads as an instruction.

## Prove it
A test through the whole loop (skill `midas-tests`): the normal way, the refusal, a restart in the middle, and an old `state.json` if you added a field.
