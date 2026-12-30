Write the implementation plan. Read `{work}/brief.md` and `{work}/decisions.md`, then the code they touch in this workspace.
{note}

Write `{work}/plan.md` with these two sections:
1. **Approach.** What changes where, what is reused, what could break and how that is prevented, and the exact contract between parts that are built at the same time (routes, types, names, errors).
2. **Tasks.** One entry per task, as `**T-1**: title`, with its files, the file whose pattern to copy, its tests, and the acceptance criteria it serves. Name the functions to change and where they are (file and function, or a heading that a search finds), and quote the few lines a builder needs, so that nobody has to read a large file to find them. Then a table that gives each lane its tasks, one row per lane: `| WEB-1 | T-1, T-2 |`.

The builders are Sonnet agents that see only the plan, brief, decisions and code. Judge the impact yourself; there is no other step for it. If the project has database migrations, plan them as one chain from the current newest one.

The repos, with the letters that a lane in each must begin with:
{repos}

Extra field: `"waves"`: a list of waves, each a list of `{{"lane": "<letters>-<number>", "repo": "<name>"}}`. Lanes in one wave run in parallel and must never share a file. Use one lane per repo per wave unless the work is large. Each lane is an agent that reads everything from the start, so add one only for a large part that stands on its own. Leave out a repo that needs no change.

Later in this session you may be asked to settle questions from builders. Answer them yourself where you can.
