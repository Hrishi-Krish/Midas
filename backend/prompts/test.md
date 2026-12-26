Write the test cases, then test the feature on the running local build.

**Budget: about ${budget} of AI use for this whole session.** You are stopped when it runs out. Read only what you need, and put checks in one or two scripts instead of clicking step by step.

1. Read `{work}/brief.md` and `{work}/plan.md`. Write `{work}/test_cases.md`, with: setup, a short demo path, then cases with steps and expected results that a person can follow. Cover every acceptance criterion, and the main error, empty and permission cases. Quote labels from the code.
2. Test. {places}
   Logs: `{ws}/logs/test-*.log`. This is a private copy, so you can add test data. Upload or create a small file if you need one.
   - Use `curl` or a Python script for API behaviour.
   - For the UI, write a Node script using `{browser}` (read its comments first). Save scripts and screenshots in `{work}/testing/`. Look at one or two screenshots at most.
   - AI calls made by the project itself also count: at most ${ai}. Make one real AI call per AI behaviour, on the smallest input. Mark what cannot be tested here "manual", such as real email or payments.
3. Mark each case in test_cases.md as passed, failed or manual, with the evidence. Report what you saw. Never mark a case passed that you did not run.

Don't fix code.

Extra fields: `"passed": <n>, "failed": <n>, "manual": <n>, "failures": [{{"repo": "<name of the repo at fault>", "case": "TC-..", "detail": "what happened, what was expected"}}]`. Use `done` even when cases fail.

The repos:
{repos}
