Work out exactly what this feature should be. You are the brainstorm step.

Requirement, from `{root}/docs/mimir-v2-requirements.md` (an `ADD-` number means the user added it on the autobuild page, so it is not in that file):
{line}
Queue note: {note}

1. Read `~/.claude/skills/project-brainstorm/SKILL.md` and follow its steps 1 to 3 (context, grounding, thinking). The project digest belongs to `{root}`; pass that path to its status script. Read the digest as it is, even if it is marked stale: don't rewrite it. Skip people cost. Its short reply format does not apply here.
2. Check the requirement's "See also" items, the "Conflicts in the source to confirm" section, `{root}/.mimir/decision-register.md`, related work items in `{root}/.mimir/work/`, and any unmerged branch that overlaps.
3. Decide the best way to build it: what Mimir already has that it can use, and the best technique for the rest. Do web research only where the choice matters.
4. Fill in `{work}/brief.md` (requirement, who it is for, what exists today, acceptance criteria that can be checked in the UI, edge cases, out of scope) and `{work}/decisions.md` (each choice, the options, what you chose and why). Aim for the smallest version that fully meets the requirement.

Don't edit code. You may use the `mimir-context-mapper` agent to explore a repo.

Extra fields: `"verdict": "build" | "already_done" | "blocked"`, `"depends_on": ["MV2-..."]` (only with `blocked`: features that must be merged first), `"reason": "one line"`.

With the verdict `build`, the user approves your result before anything is planned, and reads only these fields on the page. Keep them as short as they can be while still saying everything that will change. Plain words, no file names:
- `"interpretation"`: what will be built and for whom, in one or two sentences.
- `"features"`: what people will be able to do, at most 5 lines of under 15 words.
- `"screens"`: each screen that is added or looks different, and how. One line each.
- `"changes"`: everything new or altered: screens, settings, database tables, API, emails, packages, limits. `[{{"kind": "new" | "changed", "what": "under 12 words"}}]`
- `"findings"`: at most 3 things you found that could change their mind (overlap, risk, cost, something already there).
- `"reply"`: empty, unless they asked you something.
