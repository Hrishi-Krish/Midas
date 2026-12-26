Build lane **{lane}** in `{repo}`.

Read `{root}/.claude/agents/mimir-implementer.md` and work that way, with these changes: the rules above win; judge impact with grep and callers in this workspace; the branch is already checked; if you are blocked, write the result file with `question` (it goes to the planner, who usually answers at once).

Read `{work}/plan.md`, `{work}/decisions.md` and `{work}/brief.md`, then do every task in your lane, with tests alongside. Earlier work on this task may be committed already, so look at `git diff --merge-base origin/development` and `git status` in the repo. If part of it is done, carry on from there. Write what you did to `{work}/lanes/{lane}.md`. Before finishing, run lint, type checks and only the tests for the files you touched (the full backend suite takes about 8 minutes; leave it to the program). The program runs the full checks afterwards.
- Backend: use `uvx --offline ruff check app/` and `.venv/bin/python -m pytest|alembic|pip`. `.env` already points to this feature's own database.
- Frontend: use `node_modules/.bin/eslint|tsc|vitest`.
New packages are allowed only if the plan names them; add them to requirements.txt or package.json and mention them in `decisions`.
