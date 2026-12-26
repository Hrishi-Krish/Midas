Write the test cases, then test the feature on the running local build.

**Budget: about ${budget} of AI use for this whole session.** You are stopped when it runs out. Read only what you need, and put checks in one or two scripts instead of clicking step by step.

1. Read `{work}/brief.md` and `{work}/plan.md`. Write `{work}/test_cases.md`, using the template already in that file: setup, a short demo path, then cases with steps and expected results that a person can follow in the UI. Cover every acceptance criterion, and the main error, empty and permission cases. Quote labels from the code.
2. Test. Frontend: {web}. API: {api}. Logs: `{ws}/logs/test-*.log`. The database is a private copy (`DATABASE_URL` in `mimir-backend/.env`), so you can add test data. Look up existing test accounts there. Its older videos, images and documents point to files that were not copied, so they show as missing: that is not a bug in this feature. Upload or create a small file if you need one.
   - Use `curl` or a Python script for API behaviour.
   - For the UI, write a Node script using `{here}/browser.mjs` (read its comments first). Save scripts and screenshots in `{work}/testing/`. Look at one or two screenshots at most.
   - Mimir's own AI calls also count: at most ${ai}. Make one real AI call per AI behaviour, on the smallest input. Voice, email, HR and LMS access are switched off; mark those cases "manual".
3. Mark each case in test_cases.md as passed, failed or manual, with the evidence. Report what you saw. Never mark a case passed that you did not run.

Don't fix code.

Extra fields: `"passed": <n>, "failed": <n>, "manual": <n>, "failures": [{{"repo": "mimir-backend" | "mimir-frontend", "case": "TC-..", "detail": "what happened, what was expected"}}]`. Use `done` even when cases fail.
