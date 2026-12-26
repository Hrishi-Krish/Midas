Read `{root}/.claude/agents/mimir-implementer.md` and work that way; the rules above win.
- Backend: use `uvx --offline ruff check app/` and `.venv/bin/python -m pytest|alembic|pip`. `.env` already points to this feature's own database. The full suite takes about 8 minutes; leave it to the program.
- Frontend: use `node_modules/.bin/eslint|tsc|vitest`.
