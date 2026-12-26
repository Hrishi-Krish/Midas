# Midas

The Mimir developer menu, formerly Mimir-Dev-Menu. A project of its own that works on the Mimir folder named in `config.json`.

Builds the features in `docs/mimir-v2-requirements.md` one at a time and keeps going until nothing is left to build.

## Start

Open **Midas** from the app menu. It opens as its own window, and no agent runs until you press *Start building*. Closing the window leaves the program running; open the app again to get back to it.

- *Stop building* ends the agents and keeps the menu open. *Close Midas completely* is at the bottom of the Services tab.
- To put it in the app menu again: `python3 app.py --install`. To remove it, delete `~/.local/share/applications/midas.desktop`.
- From a terminal, `python3 run.py` starts building straight away and opens the page in your browser. Ctrl+C ends it.

## What happens for each feature

| Step | Who |
|---|---|
| Order the queue (first run only) | Opus |
| New branch, copy of both repos, copy of the database | program |
| Brainstorm: `brief.md`, `decisions.md`, and a short summary | Opus |
| **Your OK** on the summary | you |
| Plan: `plan.md` | Opus |
| Build, backend and frontend in parallel | Sonnet |
| Lint, tests, builds; failures go back to the builder (2 rounds) | program, no AI cost |
| `test_cases.md`, then testing on a local build | Sonnet, $2 cap |
| Report, then the next feature | program |

## On the page

**Dashboard**
- The strip on top shows what needs you, how many tasks stand where, what was spent today, and your Claude usage. Click a figure to go there.
- **Needs you** holds questions, summaries to approve, failures, finished tasks to review, and answers to your questions. While a task is being built it stands at the side. It takes the big place when something holds up work, when building is paused or off, and for 15 minutes after you pause a task.
- The number on the tab is everything that needs you: gold when work is held up, teal when it can wait. Desktop alerts come only when work is held up and can be switched off there.
- **The crew**: one small figure per agent. Open eyes and moving: working. Closed eyes: on standby. A raised "!": it needs you. Every agent takes messages; one that is resting reads yours at its next turn.
- **Approving a brainstorm**: the summary says what will be built, the features and screens, and everything new or changed. *Approve* starts the plan. *Send back with my reply* returns it with your changes or question, and it comes to you again. No reply is never taken as a yes: after 30 minutes the task is set aside and other work goes on, until three summaries wait (`max_waiting_approvals`, add it to `config.json` to change it).
- **Questions**: click an option or type a reply. After 30 minutes the recommendation is used, or the task is set aside if going ahead would be unsafe.

**Ask or change**, on a task's page:
- *Ask for an explanation* answers questions about what was built and why. Nothing can be changed by it, and building goes on meanwhile. The **reader** looks it up in the documents and code and is the cheapest (Sonnet, at most $1 a question). An agent **itself** remembers its reasons but re-reads everything it did first, so it costs much more (at most $4). A copy of it answers; the original is not disturbed. Limits: `ask_budget_usd` and `ask_agent_budget_usd` in `config.json`.
- *Request a change* sends the task back for another round. If the planner finds that no code has to change, the task returns to your review with its answer.

**A task's own page** (click any task) shows its steps with time, tokens and cost. Between steps you can add input and choose *Wait here for my OK*. You can skip the checks or the test, and do a finished step again. *Mark as done* is for steps you did yourself: unfinished steps before it are marked too, nothing starts by itself, and the agents go on from the next step when you continue the task. They are told what you did if you write it down. If nothing is left, the task is ready for your review, and its results say *done by you*. *Undo* takes it back until something has run since. Pause a running task first. Its documents, changed files, agents and history are there too.

**Tasks**, as a board (the default) or a list
- The coloured **priority tags** filter both views; pick one or several. Moving a task while filtered places it next to the tasks you can see.
- **Backlog** runs in its own order when the queue is empty. Untick *Carry on with the backlog* to build only what you queue.
- **Queue** holds your picks. They are built first, in the order shown. Tick tasks in the list and press *Add to queue*, or drag cards on the board.
- **Start now** (or drag to *Working on*) pauses the running task and starts this one. A paused task keeps its code, finished steps and agents' conversations; *Continue now* carries on from there.
- **User approved** means finished. The card shows the next step: *Commit*, *Push*, then *Mark merged*. Only the last one moves it to Merged, and tasks that wait for it can start then.
- **Switch to this branch** runs your own services (ports 8001 and 3000) from that task's folder, with its own copy of the database. Your checkouts and their uncommitted work are not touched. *Back to my checkout* returns. A task that agents are working on must be paused first.
- **Add a task** creates an `ADD-001` style task. It lives in `state.json`, not in the requirements file.
- **Delete** takes a task off the list. Nothing on disk is removed, and it can be restored from the *Deleted* group in the list.
- *Try it* starts a finished build at http://localhost:3102. 

**Saving the work**, on a task's page under *Save the work*
- **Commit**: *Review and commit* shows every changed file with its changes. Untick what should stay out. Each repo gets its own message; *Draft with AI* writes both from the ticked changes with a small model (`draft_model`, at most `draft_budget_usd`, $0.25, per draft; usually well under a cent). What you see is exactly what is committed. If files change while the window is open, it asks you to look again.
- A commit stays on this computer. *Undo* takes back the last one made in Midas as long as it is not pushed; the changes and the message are kept. Tasks that are built, approved, paused or failed can be committed; not while agents work on them.
- **Push** needs your approval of the task and a confirmation each time, which lists the commits per repo. It goes to the task's own branch, never forces, and opens no merge request.
- **Merge** happens on GitLab. After a push the card links to GitLab's page for a new merge request. Press *Mark merged* once it is in development.
- `.env` files, keys, `CLAUDE.md`, `AGENTS.md`, `.gitignore`, `.claude/` and `graphify-out/` are always left out.
- Commits you make in VS Code or a terminal show up here too.

**Usage** compares cost, tokens, time, commands, processes and failures by step, agent and task, finished ones included. Click a bar to look closer. *Worth improving* points out agents that cost more than usual, repeat work or go back over it. The coloured tags and the agent and task names filter the findings. *Copy for Claude* and *Download .md* export the findings you see as a brief for another Claude session: what to do, where the prompts and logs are, and the evidence. Costs are Claude's own estimates at API prices.

**Services**
- The **Start** button at the top has *Start all*, *Restart all*, *Upgrade Alembic head* and *Stop all*. The tab adds each service on its own, the backend only, and the logs.
- It uses `mimir.sh`, so the terminal menu and this page always agree about your own checkout. While you are switched to a task's branch, `./mimir.sh` in a terminal still shows your checkout.

*Pause building* lets running agents finish their turn. *Stop building* ends them at once; they continue from the same point later.

**Help**

- The test accounts of the copy of Mimir that is running, each with a *Sign in* button that opens your browser signed in. No password is needed. Beside each account is a console command that does the same on Mimir's login page (F12, Console), with a copy button. Microsoft sign-in does not work in a task's copy.
- It uses the backend's sign-in by email alone (`POST /auth/login`). Once that is removed for release, this button stops working and test accounts need another way in.
- Accounts are read from that copy's database: made-up addresses (`example.com`, `.local`, `.test`) and `admin@…`. Real colleagues are left out, and Midas refuses to sign in as them.

## Built with

- **Program**: Python 3 using only its standard library, so there is nothing to install. `run.py` is the loop and the local web server.
- **Page**: one file, `ui.html`, in plain HTML, CSS and JavaScript. No framework and no build step. `app.py` opens it in Chrome as a window of its own.
- **Agents**: the Claude Code command line (`claude -p`), Opus for deciding and Sonnet for building. Their instructions are in `prompts/`.
- **Tools it calls**: git worktrees (one folder per task), PostgreSQL and Redis (a database copy per task), Mimir's own `mimir.sh`, and Node for Mimir's frontend and `browser.mjs`.

| File | Does |
|---|---|
| `run.py` | the loop, the tasks, the web server |
| `envs.py` | a task's folder, branch, database and test services |
| `panel.py`, `usage.py` | what the page shows; costs and findings |
| `saving.py` | commit, undo and push |
| `services.py`, `accounts.py` | your own services; test accounts |
| `guard.py` | blocks what agents must not do |

## Folders

- `mimir` in `config.json` is the project Midas works on. `data` holds `state.json`, `REPORT.md`, `queue/` and `features/`. Do not move `features/`: git remembers where each task's folder is.
- Only one Midas can run on the same `data` folder.

## Where things are

- `REPORT.md`: what was built, what was decided without you, what needs you.
- `features/<ID>/`: the code, on branch `feat/mv2-...`. Your own checkouts and database are not touched.
- `.mimir/work/<date>-mv2-.../`: documents, test cases and agent logs.
- `config.json`: models, reply time, budgets, tiers. Changes apply at the next start.

## Good to know

- Agents leave their work uncommitted; you commit it. A feature that needs an unmerged one waits for you to merge it. Set `local_commits` to `true` to let the program commit on its own branches and build on top of them. It never pushes by itself.
- When Claude usage reaches 90% of a limit, it waits for the reset and then carries on.
- Test builds cannot send email or reach HR, Moodle, Azure or the voice services. Mark those cases off yourself.
- The $2 testing cap covers a feature in total, including later change rounds. Older videos and files do not play in test builds; they are not copied.
- Two features built separately may both add a database migration. Whoever merges second re-points theirs.
- `max_features_per_run` limits what the program picks from the backlog. Tasks you queue or start yourself are not counted.
- Test the program itself, free: `sh tests/run.sh`
