Build lane **{lane}** in `{repo}`.

Copy the patterns of the code around yours, and judge what a change affects by its callers in this workspace. If you are blocked, write the result file with `question` (it goes to the planner, who usually answers at once).

Read `{work}/plan.md`, `{work}/decisions.md` and `{work}/brief.md`, then do every task in your lane, with tests alongside. Earlier work on this task may be committed already, so look at `git diff --merge-base {base}` and `git status` in the repo. If part of it is done, carry on from there. Write what you did to `{work}/lanes/{lane}.md`. Before finishing, run lint, type checks and only the tests for the files you touched. The program runs the full checks afterwards.
New packages are allowed only if the plan names them; add them to the repo's own list of packages and mention them in `decisions`.
