Prepare the build queue. Read `{root}/docs/mimir-v2-requirements.md`, including "Conflicts in the source to confirm". The items to queue are in `{work}/items.json`.

Find out what already exists or is under way: `{root}/.mimir/decision-register.md`, `{root}/.mimir/work/*/state.md`, and in both repos the unmerged branches (`git branch -a --no-merged origin/development`) and the code. Known: MV2-072 is being built by the user on `feat/assign-by-prompt`. Keep this quick; the brainstorm step looks at each feature in depth.

Then order the items. Follow the tier order. Within a tier, put foundations before what depends on them, then prefer high value for low effort. An item may move ahead of its tier only when an earlier item truly needs it.

Extra field: `"queue": [{{"id": "MV2-001", "status": "ready" | "in_progress" | "already_done", "depends_on": ["MV2-..."], "note": "short reason, branch name if in progress"}}]`, containing every item in items.json exactly once, in build order. Use `depends_on` only when the item cannot be built without the other one; each such link makes the item wait until the user has merged the other. Use `already_done` only if you found it complete in `origin/development`. Do not ask questions in this step.
