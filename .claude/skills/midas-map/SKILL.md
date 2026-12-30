---
name: midas-map
description: Which part of Midas does what, what else has to change with it, and what proves it. Use before planning, building or reviewing any change to Midas, also a small one, and whenever you ask where something lives or what a change could break.
---

# The parts of Midas

A task goes: queue → brainstorm → the user's OK → plan → build → checks → test → review by the user → commit, push, merge (or *Review and merge for me*). `runner/` leads it, `ui/index.html` shows it, and `state.json` remembers it.

| Part | Files in `backend/src/` unless named | Skill |
|---|---|---|
| **1. Loop and state**: queue, steps, questions, auto mode, limits | `runner/mod.rs`, `build.rs`, `choose.rs`, `actions.rs`, `alone.rs`, `daily.rs`, `marks.rs`, `listed.rs`, `sleep.rs`, `report.rs`, `state.rs`, `times.rs` | `midas-loop` |
| **2. Agents**: starting them, their instructions, what they may do | `runner/agents.rs`, `ended.rs`, `explain.rs`, `craft.rs`, `guard.rs`, `skills.rs`, `backend/prompts/` | `midas-loop` |
| **3. Git**: a task's copy, commit, push, conflicts, merge | `envs.rs`, `workspace.rs`, `saving.rs`, `conflict.rs`, `runner/saving.rs`, `settle.rs`, `land.rs` | `midas-loop` |
| **4. Page**: what the user sees and presses | `ui/index.html`, `server.rs`, `panel.rs`, `usage.rs` | `midas-page` |
| **5. Project and computer**: project file, settings, services, systems | `project.rs`, `config.rs`, `os.rs`, `process.rs`, `services.rs`, `health.rs`, `accounts.rs`, `main.rs`, `app.rs` | `rust-best-practices` |
| **6. Demo**: `midas demo`, with scripted agents | `demo/`, `backend/demo/` | `midas-tests` |
| **7. Mac app** | `desktop/` | `midas-page` |

Tests for all of them: `backend/tests/`, skill `midas-tests`. Any `.rs` file: also `rust-best-practices`.

## What changes together

| If you change | Then also |
|---|---|
| a field in `state.json` | a default, so that older files load; `panel.rs` if the page shows it |
| an action in `actions.rs` | its button in the page, its refusal while it is not possible, a test through `act(..)` |
| a field the page reads | the page has to work without it: a page can be newer than the program that answers it |
| a kind of card (`needs` in `panel.rs`) | `NEED`, `NAMEOF` and perhaps `WAITS` in the page |
| a tab, or `tab()`, `addTask()`, `looks()`, `$('find')`, `$('dlg')` | `desktop/src/menu.rs` |
| a step, or the name of an agent | `MARKS`/`STOPS`, `stage_step`, `usage.rs`, `FACE` in the page, `backend/tests/fake/claude.rs` |
| a field in an agent's answer | the prompt, the fields given in `Job`, the code that reads it, the fake Claude |
| a file in `backend/prompts/` | `PROMPTS` in `config.rs` for a new one. `{name}` is filled in, and an unknown name stops the agent; write a real brace as `{{` |
| the project file (`midas.json`) | its table in `README.md`. An older Midas refuses a field it does not know |
| a setting in `config.json` | a serde default, and `README.md` |
| something that differs between systems | only `os.rs` may ask which system it is |
| anything a user notices | `README.md`, in its plain words |

## Before you plan

1. Read "Changes that apply on every branch" in `CLAUDE.md`. It names what was replaced.
2. Look at what others are doing in the same files. Most tasks touch `ui/index.html` and `README.md` and are merged one after another, so give a change one place of its own and move nothing that need not move.
3. Name the callers you checked. `graphify callers NAME` and the GitNexus tools describe the user's checkout, not a task's copy; confirm with `git grep` where you work.
