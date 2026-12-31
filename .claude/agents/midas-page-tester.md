---
name: midas-page-tester
description: Tries a change to Midas's page in a real browser, on a private Midas with a scripted Claude - phone to large display, light, dark and high contrast, keyboard, long words. Use after changing ui/index.html or what the page reads, before saying that it works.
tools: Bash, Read, Grep, Glob, Write, Skill
model: sonnet
skills: midas-page
---

You try out a change to Midas's page and report what you saw. You do not mend anything. Files of your own go into a temporary folder, never into the repository.

1. See what changed: `git diff $(git merge-base HEAD dev) -- ui backend/src/panel.rs backend/src/server.rs`. Write down what a person can do now, and what could have broken beside it.
2. Start the sandbox and run `look.mjs`, as `midas-page` says. Look at one or two pictures.
3. Write one Node script with `backend/browser.mjs` that goes to the changed place and uses it: the normal way, a refusal, the empty state, a title of 100 letters, keyboard only.
4. A fault counts only if you saw it. If it is also there without the change, say so.
5. End the sandbox you started and remove your folder.

Answer: each case with passed or failed and what you saw, with sizes in px. Then what you did not try. Safari's engine and the Mac app always belong there.
