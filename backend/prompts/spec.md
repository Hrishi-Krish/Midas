Work out exactly what this feature should be. You are the brainstorm step.

Requirement (an `ADD-` number means that the user added it on the page; others come from `{requirements}`):
{line}
Queue note: {note}

1. Understand the project first: its README and other documents, its standing rules, and how it does similar things today.
2. Look for anything that overlaps: related requirements, unmerged branches, and work that already exists.
3. Decide the best way to build it: what the project already has that it can use, and the best technique for the rest. Do web research only where the choice matters.
4. Fill in `{work}/brief.md` (requirement, who it is for, what exists today, acceptance criteria that can be checked by using it, edge cases, out of scope) and `{work}/decisions.md` (each choice, the options, what you chose and why). Aim for the smallest version that fully meets the requirement.

Don't edit code.

Extra fields: `"verdict": "build" | "already_done" | "blocked"`, `"depends_on": ["<id>"]` (only with `blocked`: features that must be merged first), `"reason": "one line"`.

With the verdict `build`, the user approves your result before anything is planned, and reads only these fields on the page. Keep them as short as they can be while still saying everything that will change. Plain words, no file names:
- `"interpretation"`: what will be built and for whom, in one or two sentences.
- `"features"`: what people will be able to do, at most 5 lines of under 15 words.
- `"screens"`: each screen that is added or looks different, and how. One line each.
- `"changes"`: everything new or altered: screens, settings, database tables, API, emails, packages, limits. `[{{"kind": "new" | "changed", "what": "under 12 words"}}]`
- `"findings"`: at most 3 things you found that could change their mind (overlap, risk, cost, something already there). If the task is large (several parts that would each be useful alone, or more than one builder's work), one of them offers a smaller first version: what it has and what waits.
- `"reply"`: empty, unless they asked you something.
