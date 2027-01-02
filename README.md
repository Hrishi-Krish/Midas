# Midas

Midas builds a project's tasks one at a time with Claude agents. It plans, builds, checks and tests each task in a copy of its own, and asks you where a decision is yours.

It works on any project that is a git repository, or a folder that holds several. It knows nothing about yours in advance: it looks at what is there, and you can tell it more in one file.

## Start

You need [git](https://git-scm.com) and [Claude Code](https://claude.com/claude-code), signed in. To build Midas once, and again after each update, you need [Rust](https://rustup.rs) 1.89 or later:

```bash
cargo build --release --manifest-path backend/Cargo.toml
```

The program is `backend/target/release/midas`. It is one file with everything in it, so you can copy it anywhere on your computer. Then, in your project's folder:

```bash
midas
```

It opens as its own window (Chrome, Chromium, Brave or Edge; otherwise a tab in your browser), and no agent runs until you press *Start building*. Closing the window leaves the program running; start it again to get back to it.

- `midas run` starts building straight away. `midas --help` lists the rest.
- `midas app --install --project <folder>` adds it to your apps for that project: the app menu on Linux, `~/Applications` on macOS, the Start menu on Windows.
- *Stop building* ends the agents and keeps the page open. *Close Midas completely* is at the bottom of the Services tab.

**As a Mac app.** On macOS, Midas can also be an app of its own, without a browser. Building it needs Node (for `npx`) as well as Rust:

```bash
desktop/build.sh
```

That makes `desktop/target/release/bundle/macos/Midas.app`, with the `midas` program inside; move it to your Applications folder. It opens the project named in `config.json`, or goes back to it if it is already running. Closing the window leaves the program running here too. The app is signed for this Mac only, so macOS will warn about it on another one.

**Which project?** The one named with `--project <folder>`, or else the one whose folder you are in, or else `project` in `config.json`.

**Which system?** macOS, Linux and Windows. The tests have run on macOS only; on Linux and Windows the program has been compiled and checked by the compiler, but not yet run.

## Try it without a project

```bash
midas demo
```

It opens Midas on a small made-up project, with tasks in every state. Scripted agents stand in for Claude, so it costs nothing and needs neither Claude Code nor a project; the costs it shows are invented. git is still needed. The first start takes some seconds to prepare. Press *Start building* to watch the agents work.

- `midas demo` goes back to the demo, with what you did in it. `midas demo --fresh` deletes it and starts over; close the running demo first. `midas demo --no-window` only prints the page's address.
- It is kept in a folder of its own: `demo` in Midas's data folder, beside `projects` (see [Where things are](#where-things-are)). `MIDAS_DEMO` names another one.
- A push goes to a copy of each repository inside that folder, never anywhere else. Settings and personal skills that you change in the demo stay in it too.

## When something does not work

Run `midas check` in your project's folder, or open *What Midas needs* on the Services tab. Both look at Claude Code (installed and signed in), git, the programs under `needs`, free disk space, the ports of test builds, the project folder and each base branch, and say how to fix what is missing. They only look and change nothing. `midas check` ends with exit code 1 if something has to be fixed, and otherwise 0.

## Plug in a project

Without any set-up, Midas finds the repositories, the branch that new work starts from, and the usual checks for Node, Python, Rust, Go, Flutter, Maven and Gradle projects. You add tasks on the page.

To change or add to that, run this in the project. It writes what was found to `midas.json`:

```bash
midas init
```

An example with two repositories in one folder:

```json
{
  "name": "Shop",
  "base": "origin/main",
  "requirements": "docs/requirements.md",
  "repos": [
    {"key": "shop-api", "id": "API", "name": "Api", "copy": [".venv"],
     "checks": [{"name": "pytest", "run": ".venv/bin/python -m pytest -q", "pick": "^FAILED "}]},
    {"key": "shop-web", "id": "WEB", "name": "Web", "copy": ["node_modules"],
     "checks": [{"name": "lint", "run": "npm run lint"}]}
  ],
  "prepare": ["createdb shop_{task}"],
  "remove": ["dropdb shop_{task}"],
  "env": {"DATABASE_URL": "postgresql://localhost/shop_{task}"},
  "services": [
    {"id": "api", "name": "Api", "repo": "shop-api", "port": 8000, "ready": "/health",
     "run": ".venv/bin/python -m uvicorn main:app --port {port:api}"},
    {"id": "web", "name": "Web", "repo": "shop-web", "port": 3000,
     "run": "npm run dev -- --port {port:web}"}
  ]
}
```

| Field | Says |
|---|---|
| `base` | the branch that new work starts from; a repo can have its own |
| `requirements` | a Markdown list to build from. Headings are the tiers (`## Must have`), and each item starts like `- **SHOP-12 Title** text`. Indented lines below an item, such as points or a second paragraph, belong to it |
| `repos` | `key` is the folder (`path` if it differs, `"."` for the project itself), `id` the capital letters of its agents, `copy` what git ignores and a copy needs |
| `checks` | `run` in the repo's folder. `pick` is a pattern for the lines worth showing, `when` runs it only if that file changed, `first` runs it before the others |
| `prepare`, `remove`, `before_services` | commands for a new copy, before an unused copy is removed, and before its services start |
| `after_merge` | commands that run after *Review and merge for me* has merged a task, such as building and installing the project |
| `env` | variables for a task's copy. Your own checkout never gets them |
| `services` | what *Services*, *Try it* and the test step start. `ready` is the address that answers once it is up |
| `open` | the service whose page is opened; without it, the last one with a port |
| `needs`, `off_limits` | programs that must be installed; words that agents must not use in a command |
| `actions` | buttons of your own beside the services (`id`, `name`, `run`, and `ask` for a confirmation) |
| `accounts`, `sign_in` | commands that list test accounts and print the address that signs in as `MIDAS_EMAIL` |
| `spent`, `work_item` | a command that prints what the project's own AI calls cost; one that makes the folder for a task's documents |

- Commands can use `{root}` (your project), `{ws}` (the copy), `{profile}` (the folder of the project file), `{task}`, `{slot}`, `{port:<id>}` and `{program}` (Midas itself), or the same as variables: `MIDAS_ROOT`, `MIDAS_WS`, `MIDAS_PORT_API` and so on.
- Services in a task's copy get ports of their own: 100 higher for testing, 102 higher for *Try it*. If another program uses a port that the test needs, no agent is started for it: the task comes to you as not tested, and its card names the port and what to do.
- A `prompts/` folder beside the project file adds to the agents' instructions: `rules.md` for all of them, `spec.md`, `plan.md`, `build.md`, `test.md` and the others for one step.
- Commands run through `sh` on macOS and Linux and `cmd` on Windows. Midas runs what this file says, so read it first in a project you did not write.
- `projects/mimir/` is a full example with a database per task, accounts and buttons. It lives outside its project, so `config.json` names it as `profile`.

## What happens for each task

| Step | Who |
|---|---|
| Order the queue (first run only, if there is a requirements list) | Opus |
| New branch and copy of each repo, then the project's `prepare` commands | program |
| Brainstorm: `brief.md`, `decisions.md`, and a short summary | Opus |
| **Your OK** on the summary | you |
| Plan: `plan.md` | Opus |
| Build, repos in parallel | Sonnet |
| The project's checks; failures go back to the builder (2 rounds) | program, no AI cost |
| `test_cases.md`, then testing on a local build | Sonnet, $2 cap |
| Report, then the next task | program |
| [Review and merge](#review-and-merge-for-me), only for a task where you ask for it | Opus reviews ($3 cap), then program |

## On the page

The **sidebar** leads to every page and shows the crew and the task that is being built, with a button to pause. It can be narrowed to icons. On a phone it is a bar at the bottom.

**Search**, in the sidebar (or ⌘K on macOS, Ctrl+K elsewhere; both work everywhere), finds any task, page or document and does the common things: start or pause building, add a task, open a task's branch in your code editor.

**Home**
- The stage on top shows King Midas and his crew at work: who is busy, who rests, and the finished tasks as bars of gold. Once two tasks are finished, it also says about how much work is left on the one being built. Click a figure to go there. Below it are the cards that wait for you, and beside them what comes next, today's spending, your Claude usage and the latest events.
- The cards lie in a pile. *Later* puts one at the back; a swipe to the right takes the gold button, one to the left is *Later*.
- *Set a limit* beside *Spent today* pauses building when today has cost that much. Agents that are working finish their turn first, so the day can end over it. Going on after that lifts the limit until midnight; the next day it applies again. It is per project and also in *Settings*. Questions you ask, commit drafts, skills written with Claude and conflicts settled for a push count towards the day but are not stopped, and the project's own AI calls during testing are not counted.
- **Needs you**, the pile, holds questions, summaries to approve, failures, finished tasks to review, and answers to your questions. What holds up work comes first. If test cases or checks failed, *What failed* under a finished task's numbers opens the reasons; the task's own page has it too.
- The number on the tab is everything that needs you: gold when work is held up. Desktop alerts come only when work is held up and can be switched off in *Settings*. When every remaining task waits for another one to be reviewed or merged, one alert names the task that holds up the most others.
- **The crew**: one small figure per agent. Open eyes and moving: working. Closed eyes: on standby. A raised "!": it needs you. Every agent takes messages; one that is resting reads yours at its next turn.
- **Approving a brainstorm**: the summary says what will be built, the features and screens, and everything new or changed. *Approve* starts the plan. *Send back with my reply* returns it with your changes or question, and it comes to you again. No reply is never taken as a yes: after 30 minutes the task is set aside and other work goes on, until three summaries wait (*Summaries that may wait for you* under Settings). Time while the computer sleeps does not count.
- **Questions**: click an option or type a reply. After 30 minutes the recommendation is used, or the task is set aside if going ahead would be unsafe. Time while the computer sleeps does not count. *Change this answer*, under the questions on a task's page, changes an answer later, also one that was used without you. A finished task then gets another round.
- **Write a report**, beside *History* on the *Latest* card, makes a short text for a stand-up or a chat: merged, finished, in progress, held up, next, and the cost, since today, yesterday (Friday on a Monday) or for the last 7 days. Edit it, then copy it. It is sent nowhere.

**Ask or change**, on a task's page:
- *Ask for an explanation* answers questions about what was built and why. Nothing can be changed by it, and building goes on meanwhile. The **reader** looks it up in the documents and code and is the cheapest (Sonnet, at most $1 a question). An agent **itself** remembers its reasons but re-reads everything it did first, so it costs much more (at most $4). A copy of it answers; the original is not disturbed. Settings changes both limits: *Dollars per question to the reader* and *to an agent itself*.
- *Request a change* sends the task back for another round. If the planner finds that no code has to change, the task returns to your review with its answer.

**A task's own page** (click any task) shows its steps with time, tokens and cost. Between steps you can add input and choose *Wait here for my OK*. You can skip the checks or the test, and do a finished step again. *Mark as done* is for steps you did yourself: unfinished steps before it are marked too, nothing starts by itself, and the agents go on from the next step when you continue the task. They are told what you did if you write it down. If nothing is left, the task is ready for your review, and its results say *done by you*. *Undo* takes it back until something has run since. Pause a running task first. Its documents, changed files, agents and history are there too. A document opens in a reader with its reading time, an outline if it is long, a list to switch to the task's other documents, and *Copy* for its Markdown. Once two other tasks are finished, the page also shows how long each step took beside what the last ten usually took and, while the task is being built, about how much work is left.

**Your notes**, on the same page, are for you alone and are saved while you type. Midas never puts them in a prompt or in a file made for agents, and agents are denied reading the file that holds them (`state.json`), its spare copy and damaged files set aside. That is not a locked safe: a program that an agent runs has the same rights on this computer as you, so keep passwords out of it.

**Tasks**, as a board (the default), a list, or a map of what waits for what
- Press a **column's name** on the board to fold it to a narrow strip, and again to unfold it. A folded column still takes a dropped card, and your browser remembers which ones are folded.
- The **priority tags** filter every view; pick one or several. On the map, what does not match is dimmed. Moving a task while filtered places it next to the tasks you can see.
- The **map** shows chains of tasks from left to right, and how many tasks each one holds up. A dashed line means it still waits, a solid one that it no longer does. Point at a task, or reach it with Tab, to light everything before and after it. What can start now is listed below, with *Start*.
- **Right-click** a task on the board or in the list, or press its ⋯ button, for a menu: open, start, queue, move to the top, hold, approve, reopen or delete it, copy its branch name, or open it in your code editor. It shows only what is possible now. With the keyboard: Tab to the button, Enter, then the arrow keys.
- **Backlog** runs in its own order when the queue is empty. Untick *Carry on with the backlog* to build only what you queue.
- **Queue** holds your picks. They are built first, in the order shown. Tick tasks in the list and press *Add to queue*, or drag cards on the board.
- **Start now** (or drag to *Working on*) pauses the running task and starts this one. A paused task keeps its code, finished steps and agents' conversations; *Continue now* carries on from there.
- **User approved** means finished. The card shows the next step: *Commit*, *Push*, then *Mark merged*. Only the last one moves it to Merged, and tasks that wait for it can start then.
- **Switch to this branch** runs your own services from that task's folder, Your checkouts and their uncommitted work are not touched. *Back to my checkout* returns. A task that agents are working on must be paused first.
- **Add a task** creates an `ADD-001` style task. It lives in `state.json`, not in the project. Line breaks in its description are kept, for you and for the agents. Under *Wait until these are merged* you choose tasks that have to be merged before it starts. Such a task goes to the queue or the backlog; it cannot start at once.
- **Add several** takes a pasted list, one task per line, as `Title: what it should do`. Bullets, numbers and checkboxes at the start are ignored, and a preview shows what will be added. If you close this window or *Add a task* before sending, or load the page again, your text and the priority are kept in this browser, for each project, until the tasks are added. *Start empty* throws them away.
- **New items in your requirements list**: items you write there after the first run are shown above the tasks. *Add to the end of the backlog* makes them tasks, with the indented lines below them. Existing tasks are not changed, and deleted ones are not offered again.
- **Edit** on a task's page changes its priority and what it waits for until the task is finished, and its title and text until agents have read them. Tasks that would wait for each other are refused. The requirements file is not changed.
- **Duplicate** opens the *Add a task* window filled in from that task, with the tasks it still waits for. What you type there is not kept if you close it.
- **Delete** takes a task off the list. Nothing on disk is removed, and it can be restored from the *Deleted* group in the list.
- The message after approving, marking as merged and deleting offers **Undo**. A deleted task that was in the queue goes back to its place there, also with *Restore*. A task deleted while it was being built comes back On hold. Marking a task as merged removes the dependencies copied into its folder. If you reopen it, they are copied again from your checkout before it is next worked on, tried or switched to.
- *Try it* starts a finished build on ports of its own, so it does not disturb yours. The card and the task's page show *Starting* until it is ready. One task starts at a time. If it fails, the reason and the last lines of the service's log stand there, with *Try again*.

**Saving the work**, on a task's page under *Save the work*
- **Commit**: *Review and commit* shows every changed file with its changes. Untick what should stay out. Each repo gets its own message; *Draft with AI* writes them from the ticked changes with a small model (`draft_model`, at most `draft_budget_usd`, $0.25, per draft; usually well under a cent). What you see is exactly what is committed. If files change while the window is open, it asks you to look again.
- **Reading the changes**: old and new line numbers and light colouring, none of it copied with the code. *Wrap* breaks long lines. ‹ and › go to the previous and next file. *Read* marks a file as read and opens the next unread one; a file that changes again counts as unread. The marks are kept in this browser and do not affect what is committed.
- A commit stays on this computer. *Undo* takes back the last one made in Midas as long as it is not pushed; the changes and the message are kept. Tasks that are built, approved, paused or failed can be committed; not while agents work on them.
- **Push** needs your approval of the task and a confirmation each time, which lists the commits per repo. First the latest of the branch the work is meant for (such as `dev`) is fetched and merged into the task's branch, so that conflicts show up here and not on the server. If both changed the same places, [an agent settles it](#merge-conflicts). After a merge without conflicts the checks are not run again. *Push* sends the task's own branch, never forces, and opens no merge or pull request.
- **Merge** happens on your git server, unless you use *Review and merge for me*. After a push the card links to its page for a new merge or pull request (GitHub, GitLab, Gitea and Bitbucket). Press *Mark merged* once it is merged. Midas then frees space in the task's folder: it removes the dependencies it copied there, and build caches that git ignores and that carry a `CACHEDIR.TAG`, such as Rust's `target`. The code stays, and a later build makes them again. When all of a task's commits are in this computer's copy of the target branch, the card says *Looks merged* and puts *Mark merged* first; that copy is only as new as the last fetch, and squash or rebase merges are not recognised.
- `.env` files, keys, `CLAUDE.md`, `AGENTS.md`, `.gitignore`, `.claude/` and `graphify-out/` are always left out.
- Commits you make in an editor or a terminal show up here too.

### Merge conflicts

When the latest dev and a task changed the same places, a push and *Review and merge for me* settle it by themselves:

1. An agent (Opus, at most `settle_budget_usd`, $5, per conflict; set it in `config.json`) merges the two sides in a folder of its own. The task's files stay as they are meanwhile.
2. Midas commits the merge and runs the project's checks, unless you skipped them for this task. If something fails, or marks of the conflict are left, the agent hears it and tries again, three times in all.
3. If it still does not work, or only you can decide between the two sides, the task's branch goes back to where it was, nothing is pushed, and the card says why.

A push does this also while building is paused, as you asked for it. The task's page shows what the agent is doing and for how long, and *Stop the push* ends it. After a failure you can tell the agent how to settle it when you try again. If you ask for *Review and merge for me* during a push, it starts when the push is done. The merge commit names the files that were settled, and the history says how. A conflict in a file that agents may not edit, such as `CLAUDE.md` or `.gitignore`, is left for you.

### Review and merge for me

You can ask Midas to do everything after "built" for you, one task at a time. On a task that is not built yet, tick *Review and merge for me* on its page. On a built or approved task, press the button of the same name, on its page or in *Needs you*, and confirm. It is never on by itself, also not for tasks that the backlog picks.

"dev" below means the branch the task started from (`base`). **It pushes to that branch.**

1. **Before it starts:** failed checks or test cases, or testing that was cut short, stop it. So do commits on your own local dev that the server does not have. Checks or a test that you skipped or marked as done do not.
2. **Review:** a new agent (Opus, at most `review_budget_usd`, $3, per review; set it in `config.json`) reads the brief, plan, test results and all changes. It changes nothing. It lists what must be fixed, and smaller remarks that do not hold anything up.
3. **Commit:** exactly the files that were reviewed, with a drafted message.
4. **Update:** the latest dev is merged into the task's branch, in every repo. [Conflicts](#merge-conflicts) are settled by an agent, and the result is reviewed again. If something came in, the project's checks run again.
5. **Merge:** the task's branch is pushed, then merged into dev with a merge commit, which is pushed. Nothing is ever forced. The task moves to *Merged*.
6. **Your dev:** your local dev is moved forward. A checkout that is on another branch, or has changes in the way, is left as it is, and you are told.
7. **After the merge:** the project's `after_merge` commands run. Then those of your own services that were running from an updated checkout are restarted.

It takes its turn like any other work, so *Pause*, *Stop building*, the usage limit and the daily spending limit apply, and after a restart it goes on where it was. *Turn off* stops it until the merge begins.

**What stops it:** a finding that must be fixed (*Send back to be fixed* starts a change round, after which it is reviewed again), files that change during the review, a conflict with dev that the agent could not settle, failing checks, a server that refuses the push to dev (the task's branch is pushed, so merge it there and press *Mark merged*), dev moving twice while it merges, or a command or service that fails after the merge. *Needs you* says which, and *Try again* does only what is missing.

**`after_merge`** holds the commands that build or install your project. They run in the task's folder, which then holds what dev holds, and without the variables under `env`. Each may take up to 30 minutes. A command that leaves something running must send its output elsewhere (`> log 2>&1 &`), or Midas keeps waiting for it. A changed `after_merge` counts after the next start of Midas, and a Midas older than this field refuses a project file that has it.

For Midas itself, in a project folder that holds the repo `Midas`, building and installing it looks like this. Adjust `$HOME/.local/bin` to where your program is:

```json
"after_merge": [
  "cargo build --release --locked --manifest-path Midas/backend/Cargo.toml --bin midas",
  "cp Midas/backend/target/release/midas \"$HOME/.local/bin/midas.new\"",
  "mv \"$HOME/.local/bin/midas.new\" \"$HOME/.local/bin/midas\""
]
```

Never `cp` straight onto a program that is running; copy it beside and `mv` it over. If these commands replaced the running Midas, it starts again once no agent works, keeps the open page working and carries on building. A new program that cannot run is not started: the old one goes on and says so.

**Usage** compares cost, tokens, time, commands, processes and failures by step, agent and task, finished ones included. Click a bar to look closer. *Worth improving* points out agents that cost more than usual, repeat work or go back over it. For things that were not allowed it names the rule and an example; for runs that were cut off, the reason. The coloured tags and the agent and task names filter the findings. *Copy for Claude* and *Download .md* export the findings you see as a brief for another Claude session: what to do, where the prompts and logs are, and the evidence. Costs are Claude's own estimates at API prices.

**Services**
- *Start all*, *Restart all*, *Stop all*, each service on its own, the project's own buttons, and the logs. They go on running when Midas closes. One that stops without you says *Ended by itself* until you start or stop it, and a start that fails shows the last lines of its log.
- *Log* shows the last 2,000 lines of a service. *Find in this log* and *Only problems* hide the other lines, and *Copy* takes exactly what is shown. While you read further up, the log stands still.
- *What Midas needs* says what is missing on this computer. It opens by itself when something has to be fixed.
- *Test accounts* lists the project's accounts, each with a *Sign in* button, if its project file says how. Only accounts on that list can be used.

*Pause building* lets running agents finish their turn. *Stop building* ends them at once; they continue from the same point later.

**Skills** lists the skills and plugins of this project (`.claude/skills`) and your personal ones (`~/.claude/skills`), and says what is wrong with them.
- Click one to read it beside the list. *Open and edit* lets you edit its files, add or delete files, check it, copy it to the other place, or delete it. Text you did not save stays while the page is open. A file that changed on disk meanwhile is not overwritten.
- **New**: *Start from a template* makes a small one to fill in, free. *Write it with Claude* writes it from your description; *Change with Claude* does the same for one you have. Claude works on a copy, can only read and write files, and runs nothing. You see every change, can ask for more, and press *Apply* or *Discard*. Nothing is used before you apply it. Each request costs at most `skill_budget_usd` ($3, Opus; add it to `config.json` to change it).
- The project's skills and plugins reach Midas's agents from their next turn on, except MCP servers in plugins, which the agents do not start. Personal ones are for your own Claude Code sessions.
- Hooks, scripts and servers in them run programs on your computer. Read them before you apply a draft.
- They are files in your own checkout, and Midas never commits `.claude/`: commit them yourself to share them.
- Plugins installed from a marketplace are not listed, because an update would overwrite your changes. Of anything you delete or replace, a copy is kept in `removed-skills/` in Midas's folder for the project.

**History** lists the last 200 things that happened, newest first. Search them by words, task number or task title, filter them by kind, and *Download* saves what you see as a text file.

**Settings** (⌘, on macOS, Ctrl+, elsewhere)
- *Appearance* has seven themes, each light and dark: Midas, Lapis, Graphite, Verdigris, Aubergine, Garnet and High contrast. It follows the system's light or dark setting unless you pick one. *Calm* stops the movement, which is also off when your system asks for less motion. There is a compact spacing. The choice is kept in the window, not in the project.
- *Budgets and limits* changes budgets, limits, the time to answer a question, the rounds of fixing, the free disk space to keep and the usage level at which Midas waits. *Save* writes all changes to `config.json` or, if one value is wrong, none of them. They are used from the next step on, without a restart; an agent that is running keeps its budget. Other projects that are running use them from their next start. Folders, models, priorities and the budgets that are not listed there are changed in `config.json` itself and apply at the next start.
- The daily spending limit, desktop alerts, auto mode and the list of keys are there too.

**Keys**: ⌘K or Ctrl+K finds a task, page, document or command. `?` lists the others, such as `1` to `7` for the pages, `/` for the search field on Tasks, `V` for board, list or map, `J` and `K` for the next and previous card or task, `[` and `]` through the tasks of a column, `A` for the gold button of the card on top of Home, `L` for *Later*, `N` for a new task and `P` to pause. The numbers pick an answer only after you go to a question with `J`, `K` or Tab; its answers then show their numbers. Ctrl+R loads the page again, also on macOS; *Refresh Midas* in Settings and in the search does the same.

### Auto mode

*Settings* holds what Midas may do while you are away. Auto mode is off until you turn it on.

- **Decisions:** the brainstorm needs no OK, and a question gets the answer the agent recommends. A question that is unsafe to guess sets its task aside for you, and waits you set yourself on a task stay.
- **When the queue is empty** it takes the backlog, then makes one task of the new findings under *Worth improving* on the Usage page, then has an agent think of up to five new tasks. Each has its own switch.
- **Limits:** it adds no more tasks once 10 of its own are not merged or deleted yet (you can change the number). The usage limit, the daily spending limit, the budgets and the stop after three failures in a row work as always.
- It never approves, commits, pushes or merges a result, except for a task where you chose *Review and merge for me*. It never makes that choice itself.

## Built with

- **Backend**: one Rust program in `backend/`. It is the loop, the local web server, the window and the guard.
- **UI**: one file, `ui/index.html`, in plain HTML, CSS and JavaScript. No framework and no build step.
- **Mac app**: a small [Tauri](https://tauri.app) window in `desktop/` around the same page. It is a crate of its own, so the backend does not depend on it.
- **Agents**: the Claude Code command line (`claude -p`), Opus for deciding and Sonnet for building. Their instructions are in `backend/prompts/`.

| Folder or file | Does |
|---|---|
| `ui/` | the page (`index.html`) and the icons |
| `backend/src/main.rs`, `app.rs` | the `midas` command; the window |
| `backend/src/project.rs` | what a project is: its file, or what is found out about it |
| `backend/src/os.rs` | everything that differs between macOS, Linux and Windows |
| `backend/src/runner/` | the loop, the tasks and what you can do with them; `land.rs` is *Review and merge for me* |
| `backend/src/server.rs` | the web server between the page and the runner |
| `backend/src/envs.rs`, `workspace.rs` | a task's folder, branch, checks and test services |
| `backend/src/state.rs` | what is kept in `state.json`, also from earlier versions |
| `backend/src/spare.rs` | the spare copy of the task list, and how the list is read and written safely |
| `backend/src/panel.rs`, `usage.rs` | what the page shows; costs and findings |
| `backend/src/saving.rs` | commit, undo, push and merge |
| `backend/src/skills.rs`, `runner/craft.rs` | skills and plugins; the drafts Claude writes |
| `backend/src/services.rs`, `accounts.rs` | your own services; test accounts |
| `backend/src/health.rs` | what `midas check` and *What Midas needs* look at |
| `backend/src/guard.rs` | blocks what agents must not do |
| `backend/src/demo/`, `backend/demo/` | `midas demo`: the made-up project, its scripted agents and their templates |
| `desktop/` | the Mac app: its window, menu and start page |
| `backend/prompts/` | the agents' instructions |
| `backend/tests/` | the tests, with a stand-in for Claude |
| `projects/` | project files kept outside their projects |
| `.claude/` | how to work on Midas itself with Claude: skills for each part, three helper agents, and hooks. `CLAUDE.md` says when to use which |

## Where things are

Each project has a folder of its own for Midas: `~/Library/Application Support/Midas/projects/` on macOS, `~/.local/share/midas/projects/` on Linux, `%LOCALAPPDATA%\Midas\projects\` on Windows. `data` in `config.json` puts it elsewhere for the project named there.

- `REPORT.md`: what was built, what was decided without you, what needs you.
- `state.json`: the task list. `state.spare.json` is its spare copy, at most about 5 minutes older, more while a merge is being checked. A `state.damaged-….json` is a damaged list that was set aside; delete it when you no longer need it.
- `features/<ID>/`: the code, on its own `feat/...` branch. Your own checkouts are not touched. Do not move this folder: git remembers where each copy is.
- `work/`: documents, test cases and agent logs, unless the project has a `work_item` command.
- `config.json`, in Midas's own folder: folders, models, priorities, and what Settings on the page changes. Without that file the built-in settings are used, and saving on the page creates it. Changes made in the file apply at the next start.

Only one Midas can run per project. Several projects can run at the same time; the second gets another port.

## Good to know

- Agents leave their work uncommitted; you commit it. A task that needs an unmerged one waits for you to merge it. Set `local_commits` to `true` to let the program commit on its own branches and build on top of them. It pushes only when you ask: with *Push*, or with *Review and merge for me* on a task.
- Your `.env` files are not copied, and agents may not read them. That covers `.env` and every `.env.*` in your checkout, in any folder, such as `.env.local` or `apps/web/.env`. Only `.env.example` can be read. A file you add while an agent is working is covered from its next turn. Programs that an agent runs, such as your tests, can still open these files. Give a copy what it needs with `env` or `prepare`.
- When Claude usage reaches 90% of a limit, it waits for the reset and then carries on.
- When Claude cannot be reached (no internet, or its service is down), building waits and tries again by itself, at first after 30 seconds and later every 10 minutes. No task fails because of it. *Try now* on the page tries at once.
- Building pauses when less is free than *Free disk space to keep* under Settings.
- If the task list cannot be saved (disk full, folder read-only), building waits and a card says what to do. It goes on by itself once saving works. Keep Midas open until then.
- If the task list is damaged or missing when Midas starts, it goes on from the spare copy, and a card says from what time it is. A damaged file is kept. If the spare copy cannot be read either, Midas does not start and changes nothing. Both files are on the same disk, so this is no backup against losing the disk. To start with an empty list, close Midas and delete both `state.json` and `state.spare.json`.
- The $2 testing cap covers a task in total, including later change rounds.
- *Tasks from the backlog per run* under Settings limits what the program picks from the backlog. Tasks you queue or start yourself are not counted.
- Test the program itself, free: `cargo test --manifest-path backend/Cargo.toml`
