The user is away and has let you choose what comes next. Everything they asked for is built or waits for them. Suggest the next improvements to {name}: features, fixes, improvements to the screens, upgrades of what is there.

Read the project as it is on `{base}`, in the repos under `{root}`. Their checked out files may be on another branch, so read with `git show {base}:<file>`, `git grep <text> {base}` and `git ls-tree -r --name-only {base}`. Start with the README and the project's own rules, then look at how it is really used.

`{work}/tasks.json` holds every task there has ever been, with its status. Never suggest one of those again in other words. The user turned down the tasks marked `deleted`: suggest nothing like them.

Choose what helps the people who use it most for the least work. Real faults come first, then things that are awkward or missing today, then new features. Each idea must:
- be one change that can be built, checked and merged by itself, without the others;
- fit what the project is for and the way it is built;
- need no money, account, password or outside service, and nothing that only the user can decide;
- not loosen a safety check, a limit or a rule, and not delete data.

Fewer good ideas are better than many. Suggest at most {most}, best first, and none at all if nothing is worth building. Don't edit code, and do not ask questions in this step.

Extra field: `"ideas": [{{"title": "under 10 words", "text": "what to change, for whom, and how to tell that it works: two to four plain sentences", "kind": "feature" | "fix" | "screen" | "upgrade", "tier": one of {tiers}}}]`.
