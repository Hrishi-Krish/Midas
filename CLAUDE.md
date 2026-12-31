<!-- gitnexus:start -->
# GitNexus — Code Intelligence

This project is indexed by GitNexus as **Midas** (1383 symbols, 3486 relationships, 121 execution flows). Use the GitNexus MCP tools to understand code, assess impact, and navigate safely.

> If any GitNexus tool warns the index is stale, run `npx gitnexus analyze` in terminal first.

## Always Do

- **MUST run impact analysis before editing any symbol.** Before modifying a function, class, or method, run `gitnexus_impact({target: "symbolName", direction: "upstream"})` and report the blast radius (direct callers, affected processes, risk level) to the user.
- **MUST run `gitnexus_detect_changes()` before committing** to verify your changes only affect expected symbols and execution flows.
- **MUST warn the user** if impact analysis returns HIGH or CRITICAL risk before proceeding with edits.
- When exploring unfamiliar code, use `gitnexus_query({query: "concept"})` to find execution flows instead of grepping. It returns process-grouped results ranked by relevance.
- When you need full context on a specific symbol — callers, callees, which execution flows it participates in — use `gitnexus_context({name: "symbolName"})`.

## Never Do

- NEVER edit a function, class, or method without first running `gitnexus_impact` on it.
- NEVER ignore HIGH or CRITICAL risk warnings from impact analysis.
- NEVER rename symbols with find-and-replace — use `gitnexus_rename` which understands the call graph.
- NEVER commit changes without running `gitnexus_detect_changes()` to check affected scope.

## Resources

| Resource | Use for |
|----------|---------|
| `gitnexus://repo/Midas/context` | Codebase overview, check index freshness |
| `gitnexus://repo/Midas/clusters` | All functional areas |
| `gitnexus://repo/Midas/processes` | All execution flows |
| `gitnexus://repo/Midas/process/{name}` | Step-by-step execution trace |

## CLI

| Task | Read this skill file |
|------|---------------------|
| Understand architecture / "How does X work?" | `.claude/skills/gitnexus/gitnexus-exploring/SKILL.md` |
| Blast radius / "What breaks if I change X?" | `.claude/skills/gitnexus/gitnexus-impact-analysis/SKILL.md` |
| Trace bugs / "Why is X failing?" | `.claude/skills/gitnexus/gitnexus-debugging/SKILL.md` |
| Rename / extract / split / refactor | `.claude/skills/gitnexus/gitnexus-refactoring/SKILL.md` |
| Tools, resources, schema reference | `.claude/skills/gitnexus/gitnexus-guide/SKILL.md` |
| Index, status, clean, wiki CLI commands | `.claude/skills/gitnexus/gitnexus-cli/SKILL.md` |

<!-- gitnexus:end -->

## How work is done here

For every task, in a session with the user and in Midas's own build agents. Load the skill of a step when you reach it (`.claude/skills/<name>/SKILL.md`).

| Step | Skill | Agent that can help |
|---|---|---|
| 1. Understand: which part, what changes with it, who else is at it | `midas-map` | `midas-scout` |
| 2. Build: loop, agents, git, state | `midas-loop`, `rust-best-practices` | |
| 2. Build: page, server data, Mac app | `midas-page` | |
| 3. Test | `midas-tests` | |
| 4. Look at it, if a person sees it | `midas-page` | `midas-page-tester` |
| 5. Finish: checks, README, honest result | `midas-finish` | `midas-reviewer` |
| 6. Commit and merge | "When a piece of work is finished" below | |

- A small change needs no agent. Use one when its part can be done apart from yours: the scout before a feature, the page tester after a visible change, the reviewer before the commit of anything that is not trivial.
- Midas's own agents (brainstorm, planner, builder, tester, reviewer, settler) are the steps of `backend/src/runner/`, not files in `.claude/agents/`. Do not write them a second time there. Builders, testers, reviewers and settlers cannot start agents.
- **Hooks** (`.claude/hooks/midas.py`, wired in `.claude/settings.json`): at the start they say where the branch stands; before a git command they refuse a commit on `dev` or `main`, a merge into `main` and a forced push; at the end they look once at the files you changed. They never replace the checks.
- Midas's agents start above the repository, so this file is not loaded for them. They get `.claude/hooks/task-guide.md` instead. A rule that they must know belongs there or in a skill.
- **`.claude/` of the user's checkout is live**: the copy of every task links to it, so an edit there reaches agents that are working now. Change it in a worktree, and run `python3 -m unittest discover -s .claude/hooks` first.

## Branches

Before working on a feature, always check the current branch (`git status -sb`, `git branch`). Every new feature is done on an appropriate branch, never directly on `dev` or `main`:

- If an earlier branch is for the same piece of work, continue on it. Otherwise create a new one from `dev`, such as `feature/<short-name>`.
- Before the first change, bring that branch up to date with the latest `dev`. If `dev` exists on the remote, fetch it and update the local `dev` first.
- If there are uncommitted changes that you did not make, or the update gives conflicts you cannot settle safely, stop and ask the user. Do not discard or stash their work.

### When a piece of work is finished

This is the standard sequence. It is for sessions that work with the user; an agent whose own rules forbid git commands that change something (Midas's build agents) skips it.

1. Run the checks for what you changed, and `gitnexus_detect_changes()`.
2. If other branches have to know about the change, add it to "Changes that apply on every branch" below, in the same commit.
3. Commit on the feature branch.
4. Fetch, bring the local `dev` up to date with `origin/dev`, and merge `dev` into the feature branch. If that brought anything in, run the checks again.
5. Merge the feature branch into the local `dev` with `git merge --no-ff`. Only into `dev`: never into `main`, and push nothing unless the user asks.
6. Bring `dev` into every other unfinished feature branch, in that branch's own worktree, with `git merge --no-ff dev`. Leave a branch as it is, and tell the user which and why, when
   - it has uncommitted changes (do not commit, stash or discard them),
   - the merge conflicts and you cannot settle it safely (`git merge --abort`), or
   - it is a Midas task (`feat/add-…`) that is not paused. Midas takes over a moved branch only when a paused task is continued; otherwise the task fails.
7. Tell the user which branches have it now. Do not install anything on their computer as part of this.

Before every push the user asks for, whatever the branch, pull first: fetch, and merge the latest `origin/dev` into what you push. If it conflicts and you cannot settle it safely, push nothing and tell the user. Never force a push. Midas does the same when a task is pushed from its page.

## Changes that apply on every branch

These are in `dev` and hold for all work, whatever the branch is about. If your branch does not have one yet, build so that it fits once `dev` is merged in, and do not bring back what it replaced. Newest first. Keep each entry to what another branch has to do differently, and remove it when it no longer matters.

- **Skills, agents and hooks for each step** (December 2026, `.claude/`). See "How work is done here". A rule about how to build something goes into the skill of its part, not into this file. A change to a hook needs a test in `.claude/hooks/test_midas.py`.
- **The page was redesigned** (December 2026, `ui/index.html`). It replaces the earlier sidebar with toolbar and its dashboard. If your branch changed the old page, build the feature again in the new one; do not bring back old markup or styles.
  - The tabs are `dash` (*Home*), `tasks`, `usage`, `services`, `skills`, `events` (*History*) and `settings`. *Help* is gone: test accounts are on *Services*, the keys in *Settings*.
  - What waits for the user is one entry in `NEED`: it returns the label, heading, body and buttons of a card. A new kind also needs `NAMEOF`, and `RANK` if it does not hold up work.
  - Take colours from the variables, by their role: `--key` and `--keyfill` for what can be pressed or chosen, `--gold` only for what is the user's turn, `--live` and `--livefill` for what runs. Never fixed ones. There are seven themes (`data-theme`), each light and dark; text needs a contrast of 4.5.
  - King Midas and the crew are drawn by `fig(role, mood)`; a new agent needs a face in `FACE`. Movement has to stop with `data-motion="calm"` and `prefers-reduced-motion`; ask `still()`.
  - A command people look for goes in the palette (⌘K), a key in the list in *Settings*.
  - Nothing may overflow from 375 px wide up to fullscreen on a large display, also in the smallest Mac window (980 by 620).
- **Merge conflicts with the target branch are settled by an agent** (December 2026, `conflict.rs`, `runner/settle.rs`).
  - `saving::pull` returns `Pulled`. Hand a `Pulled::Conflict` to `Runner::settle` instead of reporting it as an error; it runs the checks and puts everything back if it fails.
  - A push can therefore take many minutes. `f.git.busy` stays set for all of it. `f.git.since`, `doing` and `last` say what is going on; the task's page shows them and has *Stop the push* (`push-stop`).
  - *Review and merge for me* may be asked for during a push: `land.on` is then set without `going`, and `land_after_push` starts it.
- **Auto mode and a Settings page** (December 2026, `runner/alone.rs`, `State::auto_mode`, `settings()` in the page).
  - The Settings page is there: a setting that people change goes on it as another `.opt` row, not in a window of its own.
  - While `auto_mode.decides()` is true nobody is there. A new step that waits for the user has to go on by itself then, or set the task aside; it must not hold up the loop.
  - Auto mode never approves, commits, pushes or merges. Keep it that way.
- **A push from the page first merges the latest target branch into the task's branch** (December 2026, `saving::pull`). A push now changes the task's files, so any action that starts agents or changes those files has to be refused while `f.git.busy` is set.
  - `env.start` moves forward with that merge, so `changed(env, true)` lists only the task's own work. Do not take it for the commit where the branch was created.
- **Midas is also a Mac app** (December 2026, `desktop/`, Tauri). It shows the same `ui/index.html` in Safari's engine (WebKit), so a page change has to work there as well as in Chrome.
  - The app's menu calls `tab()`, `addTask()`, `looks()`, `$('find')` and `$('dlg')` in the page. If you rename one, or add or rename a tab, change `desktop/src/menu.rs` too.
  - The Dock badge comes from the page's title, `(3) Midas`. Keep that form.
  - `<html data-shell="mac">` means the page is in the app. The top of the sidebar is then kept free for the window's buttons (not in fullscreen, `data-full`), and `data-tauri-drag-region` marks where the window can be dragged. Keep both.
  - A change in `desktop/` is finished when `cargo fmt --check`, `cargo clippy --all-targets --all-features --locked -- -D warnings` and `cargo test --locked` pass there. The Rust rules below hold there too.

## Rust (everything in `backend/`)

Always follow the Rust best practices and guidelines.

Before writing, changing or reviewing any `.rs` file or `Cargo.toml` in `backend/`, load the `rust-best-practices` skill (`.claude/skills/rust-best-practices/SKILL.md`) and follow it. Put this rule in the prompt of every subagent that touches the backend.

A backend change is finished only when all of these pass, run from `backend/`:

- `cargo fmt --check`
- `cargo clippy --all-targets --all-features --locked -- -D warnings`
- `cargo test --locked`

The rules a compiler can check are in `[lints]` in `backend/Cargo.toml`. Do not weaken them to get a change through: fix the code, or use `#[expect(lint, reason = "...")]` on the smallest item.

Where this project differs from the skill:

- Error texts that the page or the terminal shows to the user are full sentences.
- Text a command prints for the user goes through `println!`/`eprintln!`; diagnostics go through `tracing`.
- There is no async code: the program uses threads. Do not add an async runtime.

## graphify

This project has a knowledge graph at graphify-out/ with god nodes, community structure, and cross-file relationships.

Rules:
- When graphify-out/graph.json exists, use the graph before your first grep, search or source-file read for a codebase question, and put this rule in every subagent prompt that explores code. For a precise structural lookup, run a terse `file:line` command — `graphify def NAME`, `graphify callers NAME` / `graphify callees NAME` (add `--depth 3` for callers of callers), `graphify chain FROM TO`, `graphify importers FILE`, `graphify tests NAME`, or `graphify outline FILE`; `callers` already cross-checks with rg, so do not grep again to confirm. Use `graphify query "<question>"` for a broad question about how a feature spans files. Read raw files only for the lines these commands point to. Use `graphify path "<A>" "<B>"` for relationships and `graphify explain "<concept>"` for focused concepts. When the answer is under a Markdown heading, `graphify section "<heading>"` prints that section's text, so the .md need not be opened. These return a scoped subgraph, usually much smaller than GRAPH_REPORT.md or raw grep output.
- If graphify-out/wiki/index.md exists, use it for broad navigation instead of raw source browsing.
- Read graphify-out/GRAPH_REPORT.md only for broad architecture review or when query/path/explain do not surface enough context.
- After modifying code, run `graphify update .` to keep the graph current (AST-only, no API cost).
- A committed graphify-out/graph.json is rewritten whole on every build, so a large diff to it in a pull request is expected. Do not flag it as churn or suggest skipping the graph rebuild or its hooks.
