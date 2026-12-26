Write the implementation plan. Read `{work}/brief.md` and `{work}/decisions.md`, then the code they touch in this workspace.
{note}

Use `{root}/.claude/skills/mimir-build/references/05-plan.md` for the contents of `plan.md` (sections 1 and 2; there is no approval gate and no separate impact agent: judge the impact yourself). Write `{work}/plan.md`.

The builders are Sonnet agents that see only the plan, brief, decisions and code. Give each task its files, the pattern file to copy, its tests, and the acceptance criteria it serves. State the API contract exactly, because the backend and frontend are built at the same time. Plan migrations as one chain from the current single head.

Extra field: `"waves": [[{{"lane": "BE-1", "repo": "mimir-backend"}}, {{"lane": "FE-1", "repo": "mimir-frontend"}}], ...]`. Lanes in one wave run in parallel and must never share a file. Use one lane per repo per wave unless the work is large. Leave out a repo that needs no change.

Later in this session you may be asked to settle questions from builders. Answer them yourself where you can.
