Prepare the build queue. Read `{requirements}`. The items to queue are in `{work}/items.json`.

Find out what already exists or is under way: the project's documents and code in `{root}`, and the unmerged branches of each repo (`git branch -a --no-merged {base}`). Keep this quick; the brainstorm step looks at each task in depth.

Then order the items. Follow the tier order. Within a tier, put foundations before what depends on them, then prefer high value for low effort. An item may move ahead of its tier only when an earlier item truly needs it.

Extra field: `"queue": [{{"id": "<id>", "status": "ready" | "in_progress" | "already_done", "depends_on": ["<id>"], "note": "short reason, branch name if in progress"}}]`, containing every item in items.json exactly once, in build order. Use `depends_on` only when the item cannot be built without the other one; each such link makes the item wait until the user has merged the other. Use `already_done` only if you found it complete in `{base}`. Do not ask questions in this step.
