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

Read the section with this name in `CLAUDE.md`. It names the skill for each step, in `.claude/skills/midas-*/SKILL.md`; they are plain Markdown that any agent can read. Before you say that something is finished, run `sh .claude/skills/midas-finish/scripts/check.sh`.

## Branches, and changes that apply on every branch

Read the sections "Branches" and "Changes that apply on every branch" in `CLAUDE.md` before you start, and follow them. They are kept only there.

## Rust (everything in `backend/`)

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
