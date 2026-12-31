---
name: midas-finish
description: What "done" means for a change to Midas, with one script that runs the right checks for the files you changed. Use before you say that a change is finished, before you write a result file as a builder, and before every commit.
---

# Finished

1. **Checks.** In the repository's top folder:
   ```bash
   sh .claude/skills/midas-finish/scripts/check.sh
   ```
   It looks at what changed against `dev` and runs only what concerns it. In a Midas task the skill's folder is one level higher: run `sh ../.claude/skills/midas-finish/scripts/check.sh` in `Midas/`. A builder adds `--quick`, which leaves out the tests, and runs the tests it touched by name: the program runs them all afterwards.
2. **Every row that applies** under "What changes together" in `midas-map`.
3. **Looked at it**, if a person sees it (`midas-page`).
4. **`README.md`** says what a user would notice now.
5. **Nothing left behind**: no scripts, pictures or made-up data in the repository, no program still running that you started.
6. **An honest result**: what you ran, what you saw, what you did not check. "Not tried in the Mac app" is a good sentence.

## Then
- **A Midas agent** stops here. Leave everything uncommitted and write the result file.
- **A session with the user** goes on with "When a piece of work is finished" in `CLAUDE.md`. If other branches have to do something differently from now on, add it to "Changes that apply on every branch". Push only if the user asks.
