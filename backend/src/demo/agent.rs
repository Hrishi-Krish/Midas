//! The scripted agents of the demo: what `midas` does when it is started in place of Claude.
//! It speaks Claude's stream format, writes made-up documents and code, and says what that would have cost.
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::project::{API, TASKS, WEB};
use super::stories::{Story, story};
use super::{folder, pause};
use crate::re;
use crate::util::{head, now, realpath, whole};

/// What the preparation tells the agents. A file, because variables cannot be set safely with threads.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Now {
    /// Answer without waiting.
    pub fast: bool,
    /// How many days ago all this is said to happen.
    pub ago_days: f64,
    /// The task whose plan cannot be made.
    pub fail: Option<String>,
    /// The task whose frontend builder stops halfway and says no more.
    pub halt: Option<String>,
}

impl Now {
    /// Missing or unreadable: normal pace, nothing special.
    pub fn read(demo: &Path) -> Now {
        std::fs::read(demo.join("agents/now.json"))
            .ok()
            .and_then(|x| serde_json::from_slice(&x).ok())
            .unwrap_or_default()
    }

    pub fn write(&self, demo: &Path) -> Result<(), String> {
        save(&demo.join("agents/now.json"), self)
    }
}

/// What one conversation remembers between its turns.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Memory {
    /// Running totals, as Claude reports them.
    cost: f64,
    tokens: f64,
    api_ms: i64,
    turns: u32,
    /// The result file, and the task it belongs to.
    out: Option<PathBuf>,
    id: String,
    title: String,
    /// The certificate question was answered.
    answered: bool,
    /// What the user replied to a summary or a plan.
    asked: Vec<String>,
}

/// What one turn does, besides the files it has changed already.
#[derive(Debug, Default)]
struct Turn {
    /// Activity: the content of one message each.
    acts: Vec<Value>,
    /// How long it takes at the normal pace.
    seconds: f64,
    cost: f64,
    /// The last word.
    text: String,
    /// The result file, written when the turn ends.
    result: Option<(PathBuf, Value)>,
    /// Says one thing and then waits until it is ended.
    halt: bool,
}

/// Where a turn may write.
struct Place<'a> {
    demo: &'a Path,
    /// The current folder: the task's copies of the repos.
    ws: &'a Path,
}

fn put(file: &Path, text: &str) -> Result<(), String> {
    file.parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(file, text))
        .map_err(|e| format!("{}: {e}", file.display()))
}

fn save(file: &Path, value: &impl Serialize) -> Result<(), String> {
    let text = serde_json::to_string(value).map_err(|e| format!("{}: {e}", file.display()))?;
    put(file, &text)
}

/// Where a conversation's memory is. Only letters that a session id has, so that it stays in the folder.
fn memory_file(demo: &Path, session: &str) -> PathBuf {
    let name: String = session
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    demo.join("agents").join(format!("{name}.json"))
}

fn said(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn read_file(file: &Path) -> Value {
    json!({"type": "tool_use", "name": "Read", "input": {"file_path": file}})
}

fn did(tool: &str, what: &str) -> Value {
    json!({"type": "tool_use", "name": tool, "input": {"description": what}})
}

fn done(summary: &str, more: Value) -> Value {
    let mut out = json!({"status": "done", "summary": summary, "decisions": []});
    if let (Some(all), Value::Object(more)) = (out.as_object_mut(), more) {
        all.extend(more);
    }
    out
}

fn bullets<'a>(all: impl IntoIterator<Item = &'a String>) -> String {
    let lines: Vec<String> = all.into_iter().map(|x| format!("- {x}")).collect();
    lines.join("\n")
}

/// The words the user replied with, if this message brings some.
fn replied<'a>(msg: &'a str, after: &str) -> Option<&'a str> {
    let text = msg.split_once(after)?.1;
    let text = text
        .split_once("\n\nWrite the result file again")
        .map_or(text, |x| x.0);
    Some(head(text.trim(), 500))
}

/// The document with the user's replies at its end.
fn with_replies(mut text: String, asked: &[String]) -> String {
    if !asked.is_empty() {
        text = format!("{text}\n## What you asked for\n\n{}\n", bullets(asked));
    }
    text
}

fn changes(story: &Story) -> String {
    let all: Vec<String> = story
        .changes
        .iter()
        .map(|(kind, what)| format!("- {kind}: {what}"))
        .collect();
    all.join("\n")
}

// ---- the steps ----

fn triage(work: &Path) -> Turn {
    let items: Vec<Value> = std::fs::read(work.join("items.json"))
        .ok()
        .and_then(|x| serde_json::from_slice(&x).ok())
        .unwrap_or_default();
    let queue: Vec<Value> = items
        .iter()
        .map(|item| {
            let waits = TASKS
                .iter()
                .find(|t| item["id"] == t.id)
                .map_or(&[][..], |t| t.waits);
            json!({"id": item["id"], "status": "ready", "depends_on": waits})
        })
        .collect();
    Turn {
        acts: vec![
            said("Reading the list and looking for what depends on what."),
            read_file(&work.join("items.json")),
        ],
        seconds: 8.0,
        cost: 0.12,
        result: Some((
            PathBuf::new(),
            done(
                "Ordered by priority, then by what depends on what.",
                json!({"queue": queue}),
            ),
        )),
        ..Turn::default()
    }
}

/// The one question of the demo.
fn question() -> Value {
    json!({"status": "question", "summary": "", "decisions": [], "questions": [{
        "question": "Who may check whether a certificate is real?",
        "why": "A public page shows a person's name to anyone with the link, so this is a privacy choice.",
        "options": ["Anyone with the link", "Only signed-in people"],
        "recommended": "Anyone with the link",
        "on_timeout": "skip",
    }]})
}

fn brainstorm(msg: &str, mem: &mut Memory, work: &Path) -> Result<Turn, String> {
    let story = story(&mem.id, &mem.title);
    let reply = replied(msg, "Then they decide again.\n\n")
        .filter(|_| msg.contains("The user read your summary"));
    if let Some(words) = reply {
        mem.asked.push(words.to_string());
    }
    let brief = include_str!("../../demo/agent/brief.md")
        .replace("{{features}}", &bullets(&story.features))
        .replace("{{screens}}", &bullets(&story.screens))
        .replace("{{title}}", &mem.title);
    put(&work.join("brief.md"), &with_replies(brief, &mem.asked))?;
    put(
        &work.join("decisions.md"),
        &format!(
            "# Decisions for {}\n\n{}\n",
            mem.title,
            bullets(&story.decisions)
        ),
    )?;
    mem.answered |= msg.contains("Answers:");
    let result = if mem.id == "LRN-004" && !mem.answered {
        question()
    } else {
        let changes: Vec<Value> = story
            .changes
            .iter()
            .map(|(kind, what)| json!({"kind": kind, "what": what}))
            .collect();
        done(
            &format!("{}: built on what Lantern already has.", mem.title),
            json!({
                "verdict": "build", "depends_on": [], "reason": "",
                "interpretation": story.interpretation, "features": story.features, "screens": story.screens,
                "changes": changes, "findings": story.findings,
                "reply": if reply.is_some() { "Good point. The brief now says so." } else { "" },
            }),
        )
    };
    Ok(Turn {
        acts: vec![
            said("Looking at what Lantern already has."),
            did("Grep", "Look for something to reuse"),
            read_file(&PathBuf::from(API).join("app/courses.py")),
            said("Writing down what will be built."),
            did("Write", "Write the brief and the decisions"),
        ],
        seconds: 20.0,
        cost: 0.85,
        result: Some((PathBuf::new(), result)),
        ..Turn::default()
    })
}

fn planner(msg: &str, mem: &mut Memory, now: &Now, work: &Path) -> Result<Turn, String> {
    let story = story(&mem.id, &mem.title);
    let reply = replied(msg, "Then give the full list of waves again.\n\n")
        .filter(|_| msg.contains("The user read the plan"));
    if let Some(words) = reply {
        mem.asked.push(words.to_string());
    }
    let acts = vec![
        said("Splitting the work so that both sides can go at once."),
        read_file(&work.join("brief.md")),
        did("Write", "Write the plan"),
    ];
    let result = if now.fail.as_deref() == Some(mem.id.as_str()) {
        json!({"status": "failed", "summary": "The brief asks for two things that rule each other out: reminders without any email, and reminders by email only."})
    } else {
        let plan = include_str!("../../demo/agent/plan.md")
            .replace("{{changes}}", &changes(&story))
            .replace("{{title}}", &mem.title);
        put(&work.join("plan.md"), &with_replies(plan, &mem.asked))?;
        done(
            "Two lanes that run side by side.",
            json!({
                "waves": [[{"lane": "API-1", "repo": API}, {"lane": "WEB-1", "repo": WEB}]],
                "answer": "Use the simpler one.",
                "reply": if reply.is_some() { "That fits the plan. It says so now." } else { "" },
                "decisions": ["Backend and frontend agree on the shape of the answer first"],
            }),
        )
    };
    Ok(Turn {
        acts,
        seconds: 15.0,
        cost: 0.6,
        result: Some((PathBuf::new(), result)),
        ..Turn::default()
    })
}

fn tester(mem: &Memory, work: &Path) -> Result<Turn, String> {
    let cases = include_str!("../../demo/agent/test_cases.md").replace("{{title}}", &mem.title);
    put(&work.join("test_cases.md"), &cases)?;
    Ok(Turn {
        acts: vec![
            said("Starting with the cases that matter most."),
            did("Write", "Write the test cases"),
            did("Bash", "Try: opens with nothing in it"),
            did("Bash", "Try: shows fifty rows"),
            did("Bash", "Try: refuses a broken file"),
        ],
        seconds: 25.0,
        cost: 0.45,
        result: Some((
            PathBuf::new(),
            done(
                "Everything that can be tried here works.",
                json!({"passed": 3, "failed": 0, "manual": 1, "failures": []}),
            ),
        )),
        ..Turn::default()
    })
}

/// The review before a merge finds nothing.
fn reviewer(work: &Path) -> Turn {
    Turn {
        acts: vec![
            said("Reading the brief, then every change."),
            read_file(&work.join("brief.md")),
            did("Bash", "Look at all the changes"),
            said("Comparing the changes with the plan."),
        ],
        seconds: 15.0,
        cost: 0.5,
        result: Some((
            PathBuf::new(),
            done(
                "The changes do what the brief asks for.",
                json!({"must": [], "remarks": []}),
            ),
        )),
        ..Turn::default()
    }
}

/// What both sides of a conflict say, one after the other. Lines that they share at the start or the end stay single.
fn joined(ours: &[&str], theirs: &[&str]) -> String {
    let same = |x: &(&&str, &&str)| x.0 == x.1;
    let top = ours.iter().zip(theirs).take_while(same).count();
    let (first, ours) = ours.split_at(top);
    let theirs = theirs.split_at(top).1;
    let end = ours
        .iter()
        .rev()
        .zip(theirs.iter().rev())
        .take_while(same)
        .count();
    let (ours, last) = ours.split_at(ours.len() - end);
    let theirs = theirs.split_at(theirs.len() - end).0;
    [first, ours, theirs, last].concat().concat()
}

/// A file with git's marks of a conflict (in the style `diff3`), settled by keeping what both sides added.
fn without_marks(text: &str) -> String {
    enum In {
        Both,
        Ours,
        Before,
        Theirs,
    }
    let mut out = String::with_capacity(text.len());
    let (mut ours, mut theirs) = (vec![], vec![]);
    let mut part = In::Both;
    for line in text.split_inclusive('\n') {
        part = match part {
            In::Both if line.starts_with("<<<<<<<") => In::Ours,
            In::Both => {
                out.push_str(line);
                In::Both
            }
            In::Ours if line.starts_with("|||||||") => In::Before,
            In::Ours | In::Before if line.starts_with("=======") => In::Theirs,
            In::Ours => {
                ours.push(line);
                In::Ours
            }
            In::Before => In::Before,
            In::Theirs if line.starts_with(">>>>>>>") => {
                out.push_str(&joined(&ours, &theirs));
                ours.clear();
                theirs.clear();
                In::Both
            }
            In::Theirs => {
                theirs.push(line);
                In::Theirs
            }
        };
    }
    out
}

/// Settles a conflict with the target branch, in the folder made for it. The message lists the files.
fn settler(msg: &str, ws: &Path) -> Result<Turn, String> {
    let mut acts = vec![said("Reading what each side wanted.")];
    for m in re!(r"(?m)^- `(.+?)`$").captures_iter(msg) {
        let file = realpath(&ws.join(&m[1]));
        if !file.starts_with(ws) {
            continue;
        }
        // one that a side deleted, or that is no text, stays as git left it
        if let Ok(text) = std::fs::read_to_string(&file) {
            put(&file, &without_marks(&text))?;
            acts.push(json!({"type": "tool_use", "name": "Edit", "input": {"file_path": file}}));
        }
    }
    Ok(Turn {
        acts,
        seconds: 8.0,
        cost: 0.7,
        text: "Both sides had added something in the same place. Both additions are there now."
            .into(),
        ..Turn::default()
    })
}

/// Writes a small skill or plugin in the current folder, or changes the one that is there.
fn writer(msg: &str, ws: &Path) -> Result<Turn, String> {
    let name = ws.file_name().and_then(|x| x.to_str()).unwrap_or("skill");
    let manifest = ws.join(".claude-plugin/plugin.json");
    let plugin = manifest.is_file() || msg.starts_with("You write a plugin");
    if plugin && !manifest.exists() {
        let about = json!({"name": name, "version": "0.1.0", "description": "A made-up plugin of the demo."});
        save(&manifest, &about)?;
    }
    let file = if plugin {
        ws.join("skills").join(name).join("SKILL.md")
    } else {
        ws.join("SKILL.md")
    };
    let text = std::fs::read_to_string(&file).map_or_else(
        |_| {
            format!(
                "---\nname: {name}\ndescription: \"A made-up skill of the demo. Use it to see how a skill looks.\"\n---\n\n1. Read what is there.\n2. Change only what was asked for.\n"
            )
        },
        |old| format!("{old}\nChanged again after your request.\n"),
    );
    put(&file, &text)?;
    Ok(Turn {
        acts: vec![
            said("Looking at what the project has already."),
            json!({"type": "tool_use", "name": "Write", "input": {"file_path": file}}),
        ],
        seconds: 8.0,
        cost: 0.2,
        text: format!(
            "I wrote a small example in `{name}`. In the demo it is always the same, whatever you ask for."
        ),
        ..Turn::default()
    })
}

/// A title as it may stand in code: nothing that ends a string, a comment or an element.
fn for_code(title: &str) -> String {
    let mut out: String = title
        .chars()
        .filter(|c| !c.is_control() && !"\"`\\<>{}".contains(*c))
        .collect();
    while out.contains("*/") {
        out = out.replace("*/", "");
    }
    out
}

/// Names that a file of the demo project or one of its languages has already.
const TAKEN: &str = " main courses home app and as assert async await break class continue def del elif else except \
finally for from global if import in is lambda nonlocal not or pass raise return try while with yield ";

/// The name of the module that a task adds: small letters, digits and `_`.
fn module(id: &str, title: &str) -> String {
    let plain = |text: &str| {
        let all = text.to_ascii_lowercase();
        let parts: Vec<&str> = all
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|x| !x.is_empty())
            .collect();
        parts.join("_")
    };
    // ASCII only, so the first 28 characters are whole
    let name = head(&plain(title), 28).trim_end_matches('_').to_string();
    let taken = TAKEN.split_whitespace().any(|x| x == name);
    if name.is_empty() || taken || name.starts_with(|c: char| c.is_ascii_digit()) {
        return format!("task_{}_{name}", plain(id))
            .trim_end_matches('_')
            .to_string();
    }
    name
}

fn component(module: &str) -> String {
    module
        .split('_')
        .flat_map(|word| {
            let mut letters = word.chars();
            let first = letters.next().map(|c| c.to_ascii_uppercase());
            first.into_iter().chain(letters)
        })
        .collect()
}

/// The backend's main file with the module's routes in it, or None if they are.
fn routed(main: &str, module: &str) -> Option<String> {
    let import = format!("from app import {module}\n");
    if main.contains(&import) {
        return None;
    }
    let app = "app = FastAPI(title=\"Lantern\")\n";
    let include = format!("app.include_router({module}.router)\n");
    main.contains(app)
        .then(|| main.replacen(app, &format!("{import}\n{app}{include}"), 1))
}

/// The home page with a link to the new page, or None if it has one.
fn linked(home: &str, module: &str, title: &str) -> Option<String> {
    let link = format!("<a href=\"/{module}\">{title}</a>");
    if home.contains(&format!("<a href=\"/{module}\">")) {
        return None;
    }
    if home.contains("</main>") {
        return Some(home.replacen("</main>", &format!("  {link}\n    </main>"), 1));
    }
    let heading = "<h1>Lantern</h1>";
    let main = format!("<main>\n      {heading}\n      {link}\n    </main>");
    home.contains(heading)
        .then(|| home.replacen(heading, &main, 1))
}

/// The files of one lane: name in the repo and the whole text. Only those that are missing or lack something.
fn pieces(repo: &Path, back: bool, module: &str, title: &str) -> Vec<(PathBuf, String)> {
    let name = component(module);
    let filled = |template: &str| {
        template
            .replace("{{module}}", module)
            .replace("{{name}}", &name)
            .replace("{{title}}", title)
    };
    let new = if back {
        [
            (
                format!("app/{module}.py"),
                filled(include_str!("../../demo/agent/module.py")),
            ),
            (
                format!("tests/test_{module}.py"),
                filled(include_str!("../../demo/agent/test_module.py")),
            ),
        ]
    } else {
        [
            (
                format!("src/pages/{name}.tsx"),
                filled(include_str!("../../demo/agent/page.tsx")),
            ),
            (
                format!("src/pages/{name}.test.tsx"),
                filled(include_str!("../../demo/agent/page.test.tsx")),
            ),
        ]
    };
    let mut out: Vec<(PathBuf, String)> = new
        .into_iter()
        .map(|(file, text)| (repo.join(file), text))
        .filter(|(file, _)| !file.exists())
        .collect();
    let old = repo.join(if back {
        "app/main.py"
    } else {
        "src/pages/Home.tsx"
    });
    let changed = std::fs::read_to_string(&old).ok().and_then(|x| {
        if back {
            routed(&x, module)
        } else {
            linked(&x, module, title)
        }
    });
    out.extend(changed.map(|text| (old, text)));
    out
}

fn builder(msg: &str, mem: &mut Memory, now: &Now, name: &str, at: &Place) -> Result<Turn, String> {
    let back = name.starts_with("API-");
    let repo = at.ws.join(if back { API } else { WEB });
    let title = for_code(&mem.title);
    let module = module(&mem.id, &mem.title);
    let halt = now.halt.as_deref() == Some(mem.id.as_str())
        && name == "WEB-1"
        && !msg.contains("You were interrupted");
    let mut new = if repo.is_dir() {
        pieces(&repo, back, &module, &title)
    } else {
        vec![]
    };
    if halt {
        new.truncate(1);
    } else if new.is_empty() && repo.is_dir() {
        // every later turn changes something, or there would be nothing to show for it
        let (file, mark) = if back {
            (format!("app/{module}.py"), "#")
        } else {
            (format!("src/pages/{}.tsx", component(&module)), "//")
        };
        let file = repo.join(file);
        let mut text = std::fs::read_to_string(&file).unwrap_or_default();
        let n = text.matches("Changed again after your request").count() + 1;
        text = format!("{text}{mark} Changed again after your request ({n}).\n");
        new.push((file, text));
    }
    for (file, text) in &new {
        put(file, text)?;
    }
    let what = if back { "the endpoint" } else { "the page" };
    let mut acts = vec![said("Reading the plan, then the code that it touches.")];
    if halt {
        // the turn is not over: what follows is still the first one
        mem.turns = mem.turns.saturating_sub(1);
        return Ok(Turn {
            acts,
            halt: true,
            ..Turn::default()
        });
    }
    let work = mem
        .out
        .as_deref()
        .and_then(|x| x.parent()?.parent())
        .unwrap_or(at.ws);
    acts.extend([
        read_file(&work.join("plan.md")),
        did("Grep", "Look for the pattern to copy"),
    ]);
    acts.extend(new.iter().map(|(file, _)| {
        let input = json!({"file_path": file});
        json!({"type": "tool_use", "name": "Edit", "input": input})
    }));
    acts.extend([
        did("Write", "Write the tests"),
        did("Bash", "Run the tests that belong to this"),
        said("Reading the change once more."),
        did("Bash", "Run lint and the type check"),
        did("Write", "Write down what was done"),
    ]);
    let summary = if back {
        "The endpoint and its tests are there."
    } else {
        "The page and the link on the home page are there."
    };
    put(
        &work.join("lanes").join(format!("{name}.md")),
        &format!("# {name}: {what}\n\n{summary}\n"),
    )?;
    Ok(Turn {
        acts,
        seconds: 45.0,
        cost: if back { 1.4 } else { 1.1 },
        result: Some((
            PathBuf::new(),
            done(
                summary,
                json!({"decisions": ["Kept one file instead of adding a helper module"]}),
            ),
        )),
        ..Turn::default()
    })
}

// ---- what is asked ----

fn commit_messages(msg: &str) -> Turn {
    let found = re!(r"one task: (\S+) (.+)").captures(msg);
    let (id, title) = found
        .as_ref()
        .map_or(("this task", "Finish the task"), |m| {
            let [id, title] = m.extract().1;
            (id, title.trim_end_matches('.'))
        });
    let mut letters = title.chars();
    let what: String = letters
        .next()
        .into_iter()
        .flat_map(char::to_lowercase)
        .chain(letters)
        .collect();
    let one = |repo: &str, area: &str| {
        let line = format!("feat({area}): add {what}");
        format!(
            "=== {repo}\n{}\n\nPart of {id}.",
            head(&line, 65).trim_end()
        )
    };
    Turn {
        seconds: 3.0,
        cost: 0.004,
        text: format!("{}\n{}", one(API, "api"), one(WEB, "web")),
        ..Turn::default()
    }
}

fn explain(msg: &str, mem: &Memory) -> Turn {
    let about = re!(r"about feature (\S+) (.+?)\. They read")
        .captures(msg)
        .map(|m| format!("{} {}", &m[1], &m[2]))
        .or_else(|| (!mem.id.is_empty()).then(|| format!("{} {}", mem.id, mem.title)))
        .unwrap_or_else(|| "this task".into());
    Turn {
        acts: vec![read_file(Path::new("decisions.md"))],
        seconds: 5.0,
        cost: 0.03,
        text: format!(
            "Because **it keeps the first version small**.\n\n- The brief for {about} asks for one clear list, so `decisions.md` leaves filters for later.\n- `plan.md` changes no existing data, so they can be added without trouble."
        ),
        ..Turn::default()
    }
}

/// The path, if it is one that this demo's Midas could have named.
fn result_file(msg: &str, demo: &Path) -> Option<PathBuf> {
    let path = PathBuf::from(&re!(r"must be to write `(.+?)`").captures(msg)?[1]);
    let inside = realpath(path.parent()?).starts_with(demo);
    (inside && path.is_absolute()).then_some(path)
}

/// Reads the message, changes what the step changes and says what to report.
/// `tools` is the value of `--tools`, which only questions, commit messages and the writer of skills have.
fn answer(
    msg: &str,
    tools: Option<&str>,
    mem: &mut Memory,
    now: &Now,
    at: &Place,
) -> Result<Turn, String> {
    match tools {
        Some("") => return Ok(commit_messages(msg)),
        Some(x) if x.contains("Write") => return writer(msg, at.ws),
        Some(_) => return Ok(explain(msg, mem)),
        None => {}
    }
    // the folder in which Midas merges, beside the task's own
    if at.ws.extension().is_some_and(|x| x == "merge") {
        return settler(msg, at.ws);
    }
    if mem.out.is_none()
        && let Some(out) = result_file(msg, at.demo)
    {
        mem.out = Some(out);
        if let Some(m) = re!(r"Feature: (\S+) (.+)").captures(msg) {
            (mem.id, mem.title) = (m[1].into(), m[2].trim().into());
        }
    }
    mem.turns += 1;
    let Some(out) = mem.out.clone() else {
        return Ok(Turn {
            text: "Nothing to do in the demo.".into(),
            ..Turn::default()
        });
    };
    let work = out.parent().and_then(Path::parent).unwrap_or(at.ws);
    let name = out.file_stem().and_then(|x| x.to_str()).unwrap_or("");
    let mut turn = match name {
        "triage" => triage(work),
        "brainstorm" => brainstorm(msg, mem, work)?,
        "planner" => planner(msg, mem, now, work)?,
        x if x.starts_with("tester") => tester(mem, work)?,
        x if x.starts_with("reviewer-") => reviewer(work),
        "ideas" => Turn {
            acts: vec![said("Looking for what could be better.")],
            seconds: 5.0,
            cost: 0.2,
            result: Some((
                PathBuf::new(),
                done("Nothing to add in the demo.", json!({"ideas": []})),
            )),
            ..Turn::default()
        },
        x if x.starts_with("API-") || x.starts_with("WEB-") => builder(msg, mem, now, x, at)?,
        _ => Turn {
            result: Some((
                PathBuf::new(),
                done("Nothing to do in the demo.", json!({})),
            )),
            ..Turn::default()
        },
    };
    // a little different from task to task, and a later turn has less to do
    let share = 0.9 + (mem.title.chars().count() % 5) as f64 / 20.0;
    turn.cost *= if mem.turns > 1 { share * 0.3 } else { share };
    if let Some((file, _)) = &mut turn.result {
        file.clone_from(&out);
        turn.acts.push(said("Done."));
        turn.text = "Done.".into();
    }
    Ok(turn)
}

// ---- the stream ----

/// One line of the stream. False: nobody listens any more.
fn tell(mut line: Value, ago_days: f64) -> bool {
    let at = now() - ago_days * 86400.0;
    if let Some(at) = chrono::DateTime::from_timestamp_millis(whole(at * 1000.0)) {
        line["written_at"] = json!(at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
    }
    let mut out = std::io::stdout().lock();
    writeln!(out, "{line}").and_then(|()| out.flush()).is_ok()
}

/// The text of the message on the input.
fn heard() -> String {
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    serde_json::from_str::<Value>(&line)
        .ok()
        .and_then(|x| Some(x["message"]["content"][0]["text"].as_str()?.to_string()))
        .unwrap_or_default()
}

/// Waits until Midas closes the input, or ends this.
fn until_closed() {
    let _ = std::io::stdin().lock().read_to_end(&mut Vec::new());
}

/// One turn of a scripted agent. `args` are those that Claude would have had. Returns the exit code.
pub fn main(args: &[String]) -> i32 {
    let ws = std::env::current_dir().map(|x| realpath(&x)).ok();
    let Some((ws, demo)) = ws.and_then(|ws| folder(&ws).map(|demo| (ws, demo))) else {
        eprintln!("This is a part of `midas demo` and does nothing by itself.");
        return 1;
    };
    match turn(
        args,
        &Place {
            demo: &demo,
            ws: &ws,
        },
    ) {
        Ok(()) => 0,
        Err(why) => {
            eprintln!("{why}");
            1
        }
    }
}

fn turn(args: &[String], at: &Place) -> Result<(), String> {
    let after = |x: &str| {
        let i = args.iter().position(|a| a == x)?;
        args.get(i + 1).map(String::as_str)
    };
    let session = after("--resume")
        .or_else(|| after("--session-id"))
        .ok_or("The scripted agent was started without a session.")?;
    let mut mem: Memory = std::fs::read(memory_file(at.demo, session))
        .ok()
        .and_then(|x| serde_json::from_slice(&x).ok())
        .unwrap_or_default();
    // a copy of a conversation goes on under an id of its own
    let session = if args.iter().any(|a| a == "--fork-session") {
        uuid::Uuid::new_v4().to_string()
    } else {
        session.to_string()
    };
    let memory = memory_file(at.demo, &session);
    let model = after("--model").unwrap_or("demo");
    let told = Now::read(at.demo);
    let ago = told.ago_days;
    let init = json!({"type": "system", "subtype": "init", "session_id": session, "model": model});
    if !tell(init, ago) {
        return Ok(());
    }
    let msg = heard();
    let began = Instant::now();
    let turn = answer(&msg, after("--tools"), &mut mem, &told, at)?;
    // already now: a turn that is ended halfway is resumed from this
    save(&memory, &mem)?;
    let step = turn.seconds / turn.acts.len().max(1) as f64;
    for act in turn.acts {
        let usage = json!({"input_tokens": 900, "cache_creation_input_tokens": 5200,
            "cache_read_input_tokens": 41000, "output_tokens": 640});
        let id = uuid::Uuid::new_v4().simple().to_string();
        let message = json!({"id": id, "usage": usage, "content": [act]});
        if !tell(json!({"type": "assistant", "message": message}), ago) {
            return Ok(());
        }
        if !told.fast {
            pause(step);
        }
    }
    if turn.halt {
        until_closed();
        return Ok(());
    }
    // with no waiting, the time it would have taken goes by what it costs
    let ms = if told.fast {
        whole(turn.cost * 400_000.0)
    } else {
        whole(began.elapsed().as_secs_f64() * 1000.0)
    };
    mem.cost += turn.cost;
    mem.tokens += 5000.0 + turn.cost * 100_000.0;
    mem.api_ms += ms * 4 / 5;
    save(&memory, &mem)?;
    if let Some((file, result)) = &turn.result {
        save(file, result)?;
        if result["status"] == "done" {
            let windows =
                json!({"five_hour": {"utilization": 0.34}, "seven_day": {"utilization": 0.52}});
            let info = json!({"status": "allowed", "unifiedWindows": windows});
            if !tell(
                json!({"type": "rate_limit_event", "rate_limit_info": info}),
                ago,
            ) {
                return Ok(());
            }
        }
    }
    let t = mem.tokens;
    let used = json!({"inputTokens": whole(t * 0.03), "cacheCreationInputTokens": whole(t * 0.12),
        "cacheReadInputTokens": whole(t * 0.82), "outputTokens": whole(t * 0.03)});
    let mut models = serde_json::Map::new();
    models.insert(model.to_string(), used);
    let result = json!({"type": "result", "subtype": "success", "is_error": false, "session_id": session,
        "result": turn.text, "total_cost_usd": (mem.cost * 10_000.0).round() / 10_000.0,
        "duration_ms": ms, "duration_api_ms": mem.api_ms, "modelUsage": models});
    if tell(result, ago) {
        until_closed();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// A demo folder with a task's copies of the two repos and its work folder.
    struct Set {
        _keep: tempfile::TempDir,
        demo: PathBuf,
        ws: PathBuf,
        work: PathBuf,
    }

    impl Set {
        fn new() -> Set {
            let keep = tempfile::tempdir().unwrap();
            let demo = realpath(keep.path());
            let (ws, work) = (demo.join("data/features/ws"), demo.join("data/work/one"));
            fs::create_dir_all(work.join("out")).unwrap();
            for (file, text) in [
                (
                    format!("{API}/app/main.py"),
                    include_str!("../../demo/api/main.py"),
                ),
                (
                    format!("{WEB}/src/pages/Home.tsx"),
                    include_str!("../../demo/web/Home.tsx"),
                ),
            ] {
                put(&ws.join(file), text).unwrap();
            }
            Set {
                _keep: keep,
                demo,
                ws,
                work,
            }
        }

        /// The first message of a conversation, as Midas writes it.
        fn first(&self, name: &str, id: &str, title: &str) -> String {
            let out = self.work.join(format!("out/{name}.json"));
            format!(
                "- Feature: {id} {title}\nYour last action must be to write `{}` as JSON:\n",
                out.display()
            )
        }

        fn say(&self, msg: &str, mem: &mut Memory, now: &Now) -> Turn {
            let at = Place {
                demo: &self.demo,
                ws: &self.ws,
            };
            answer(msg, None, mem, now, &at).unwrap()
        }

        fn ask(&self, name: &str, id: &str, title: &str) -> (Turn, Memory) {
            let mut mem = Memory::default();
            let msg = self.first(name, id, title);
            let turn = self.say(&msg, &mut mem, &Now::default());
            (turn, mem)
        }

        fn read(&self, at: &str) -> String {
            fs::read_to_string(self.demo.join(at)).unwrap()
        }
    }

    fn result(turn: &Turn) -> &Value {
        &turn.result.as_ref().unwrap().1
    }

    const WS: &str = "data/features/ws";
    const WORK: &str = "data/work/one";

    #[test]
    fn the_queue_has_every_item_with_what_it_waits_for() {
        let set = Set::new();
        let items = json!([{"id": "LRN-011"}, {"id": "LRN-001"}, {"id": "ADD-001"}]);
        put(&set.work.join("items.json"), &items.to_string()).unwrap();
        let (turn, _) = set.ask("triage", "QUEUE", "Order the build queue");
        let queue = result(&turn)["queue"].as_array().unwrap();
        let ids: Vec<&Value> = queue.iter().map(|x| &x["id"]).collect();
        assert_eq!(ids, ["LRN-011", "LRN-001", "ADD-001"]);
        assert_eq!(queue[0]["depends_on"], json!(["LRN-001"]));
        assert_eq!(queue[2]["depends_on"], json!([]));
    }

    #[test]
    fn a_brainstorm_writes_the_documents_and_takes_a_reply() {
        let set = Set::new();
        let (turn, mut mem) = set.ask("brainstorm", "LRN-003", "Search across courses and notes");
        let spec = result(&turn);
        for field in [
            "verdict",
            "depends_on",
            "reason",
            "interpretation",
            "features",
            "screens",
            "changes",
            "findings",
            "reply",
        ] {
            assert!(spec.get(field).is_some(), "{field}: {spec}");
        }
        assert_eq!(spec["reply"], "");
        assert!(set.read(&format!("{WORK}/decisions.md")).contains("owner"));

        let msg = "The user read your summary and replies below. Then they decide again.\n\nAlso search titles\n\nWrite the result file again when done.";
        let again = set.say(msg, &mut mem, &Now::default());
        assert_ne!(result(&again)["reply"], "");
        let brief = set.read(&format!("{WORK}/brief.md"));
        assert!(brief.ends_with("- Also search titles\n"), "{brief}");
        assert!(again.cost < turn.cost);
    }

    #[test]
    fn the_certificate_question_is_asked_until_it_is_answered() {
        let set = Set::new();
        let (turn, mut mem) = set.ask("brainstorm", "LRN-004", "Certificates as PDF");
        assert_eq!(result(&turn)["status"], "question");
        assert_eq!(result(&turn)["questions"][0]["on_timeout"], "skip");
        let again = set.say("You were interrupted. Carry on.", &mut mem, &Now::default());
        assert_eq!(result(&again)["status"], "question");
        let answered = set.say(
            "Answers:\n- Only signed-in people",
            &mut mem,
            &Now::default(),
        );
        assert_eq!(result(&answered)["status"], "done");
        let later = set.say("The user read your summary", &mut mem, &Now::default());
        assert_eq!(result(&later)["status"], "done");
    }

    #[test]
    fn the_planner_names_two_lanes_and_fails_only_when_told_to() {
        let set = Set::new();
        let now = Now {
            fail: Some("LRN-005".into()),
            ..Now::default()
        };
        let mut mem = Memory::default();
        let msg = set.first("planner", "LRN-005", "Deadline reminders");
        let failed = set.say(&msg, &mut mem, &now);
        assert_eq!(result(&failed)["status"], "failed");
        let again = set.say("Try again", &mut mem, &Now::default());
        assert_eq!(result(&again)["waves"][0][0]["lane"], "API-1");
        assert_eq!(result(&again)["waves"][0][1]["repo"], WEB);
        assert!(
            set.read(&format!("{WORK}/plan.md"))
                .contains("| WEB-1 | T-3, T-4 |")
        );
    }

    #[test]
    fn the_tester_passes_and_an_unknown_agent_has_nothing_to_do() {
        let set = Set::new();
        let (turn, _) = set.ask("tester-r1", "LRN-003", "Search");
        assert_eq!(
            (&result(&turn)["passed"], &result(&turn)["failures"]),
            (&json!(3), &json!([]))
        );
        assert!(turn.cost < 1.35);
        assert!(set.read(&format!("{WORK}/test_cases.md")).contains("TC-4"));
        let (other, _) = set.ask("scout", "LRN-003", "Search");
        assert_eq!(result(&other)["status"], "done");
        assert_eq!(result(&other)["summary"], "Nothing to do in the demo.");
    }

    #[test]
    fn builders_change_their_repo_again_on_every_turn() {
        let set = Set::new();
        let (_, mut api) = set.ask("API-1", "LRN-013", "Duplicate a course");
        set.ask("WEB-1", "LRN-013", "Duplicate a course");
        let file = format!("{WS}/{API}/app/duplicate_a_course.py");
        assert!(
            set.read(&format!("{WS}/{API}/app/main.py"))
                .contains("app.include_router(duplicate_a_course.router)")
        );
        let home = format!("{WS}/{WEB}/src/pages/Home.tsx");
        assert!(
            set.read(&home)
                .contains("<a href=\"/duplicate_a_course\">Duplicate a course</a>")
        );
        assert!(set.read(&format!("{WORK}/lanes/WEB-1.md")).contains("page"));
        let first = set.read(&file);
        set.say("Fix it", &mut api, &Now::default());
        let second = set.read(&file);
        set.say("Fix it", &mut api, &Now::default());
        assert!(first != second && second != set.read(&file));
        // a second task on top of the first: both links stay
        set.ask("WEB-1-r1", "LRN-014", "Lessons offline");
        let both = set.read(&home);
        assert!(both.contains("/duplicate_a_course") && both.contains("/lessons_offline"));
    }

    #[test]
    fn a_halted_builder_does_the_rest_when_resumed() {
        let set = Set::new();
        let now = Now {
            halt: Some("LRN-012".into()),
            ..Now::default()
        };
        let mut mem = Memory::default();
        let msg = set.first("WEB-1", "LRN-012", "Comments on lessons");
        let turn = set.say(&msg, &mut mem, &now);
        assert!(turn.halt && turn.result.is_none() && turn.acts.len() == 1);
        let page = set
            .ws
            .join(WEB)
            .join("src/pages/CommentsOnLessons.test.tsx");
        assert!(!page.exists());
        let rest = set.say("You were interrupted. Carry on.", &mut mem, &now);
        assert!(!rest.halt && page.exists() && mem.turns == 1);
        assert_eq!(result(&rest)["status"], "done");
    }

    #[test]
    fn odd_titles_give_names_and_code_that_hold() {
        for (title, name) in [
            ("Say \"hello\" & <wave>", "say_hello_wave"),
            ("!!! */ ???", "task_add_001"),
            ("Поиск", "task_add_001"),
            ("2 factor", "task_add_001_2_factor"),
            ("Home", "task_add_001_home"),
            (
                "A very long title that goes on and on for ever",
                "a_very_long_title_that_goes",
            ),
        ] {
            assert_eq!(module("ADD-001", title), name, "{title}");
        }
        assert_eq!(component("task_add_001"), "TaskAdd001");
        assert_eq!(for_code("a\"b`c\\d<e>{f} **//"), "abcdef ");
        let set = Set::new();
        set.ask("API-1", "ADD-001", "\"\"\" {x} <y>");
        set.ask("WEB-1", "ADD-001", "\"\"\" {x} <y>");
        let home = set.read(&format!("{WS}/{WEB}/src/pages/Home.tsx"));
        assert!(!home.contains("{x}") && !home.contains("<y>"), "{home}");
    }

    #[test]
    fn every_step_says_something_at_least_every_five_seconds() {
        let set = Set::new();
        for name in [
            "triage",
            "brainstorm",
            "planner",
            "tester",
            "API-1",
            "WEB-1",
        ] {
            let (turn, _) = set.ask(name, "LRN-003", "Search");
            assert!(turn.seconds / turn.acts.len() as f64 <= 5.0, "{name}");
        }
    }

    #[test]
    fn the_reviewer_and_the_idea_finder_answer_with_their_lists() {
        let set = Set::new();
        let (review, _) = set.ask("reviewer-1", "LRN-003", "Search");
        assert_eq!(
            (&result(&review)["must"], &result(&review)["remarks"]),
            (&json!([]), &json!([]))
        );
        let (ideas, _) = set.ask("ideas", "QUEUE", "Order the build queue");
        assert_eq!(result(&ideas)["ideas"], json!([]));
    }

    #[test]
    fn a_conflict_is_settled_with_what_both_sides_added() {
        let set = Set::new();
        let ws = set.demo.join("data/features/one.merge");
        let text = "<main>\n<<<<<<< HEAD\n  <h1>\n  a\n</main>\n||||||| 123\n<h1>\n=======\n  <h1>\n  b\n</main>\n>>>>>>> 456\nend\n";
        put(&ws.join("src/Home.tsx"), text).unwrap();
        let at = Place {
            demo: &set.demo,
            ws: &ws,
        };
        let msg = "Git could not merge these files by itself:\n- `src/Home.tsx`\n  Conflicts at lines 2-14\n- `gone.txt`\n";
        let mut mem = Memory::default();
        let turn = answer(msg, None, &mut mem, &Now::default(), &at).unwrap();
        assert!(turn.text.contains("Both additions"), "{}", turn.text);
        assert_eq!(
            fs::read_to_string(ws.join("src/Home.tsx")).unwrap(),
            "<main>\n  <h1>\n  a\n  b\n</main>\nend\n"
        );
        assert!(!ws.join("gone.txt").exists());
    }

    #[test]
    fn the_writer_makes_a_skill_or_a_plugin_and_changes_it_when_asked_again() {
        let set = Set::new();
        for (kind, file) in [
            ("skill", "SKILL.md"),
            ("plugin", "skills/my-plugin/SKILL.md"),
        ] {
            let ws = set.demo.join(format!("data/skills/now/my-{kind}"));
            fs::create_dir_all(&ws).unwrap();
            let at = Place {
                demo: &set.demo,
                ws: &ws,
            };
            let tools = Some("Read,Write,Edit,Glob,Grep");
            let mut mem = Memory::default();
            for msg in [
                format!("You write a {kind} for Claude Code"),
                "Shorter.".into(),
            ] {
                answer(&msg, tools, &mut mem, &Now::default(), &at).unwrap();
            }
            let text = fs::read_to_string(ws.join(file)).unwrap();
            assert!(text.contains(&format!("name: my-{kind}")), "{text}");
            assert!(text.contains("Changed again"), "{text}");
            assert_eq!(ws.join(".claude-plugin").is_dir(), kind == "plugin");
        }
    }

    #[test]
    fn a_result_is_only_written_inside_the_demo() {
        let set = Set::new();
        let msg = "must be to write `/tmp/elsewhere/out/triage.json` as JSON";
        let turn = set.say(msg, &mut Memory::default(), &Now::default());
        assert!(turn.result.is_none());
    }

    #[test]
    fn questions_and_commit_messages_name_the_task() {
        let set = Set::new();
        let at = Place {
            demo: &set.demo,
            ws: &set.ws,
        };
        let msg = "The changes belong to one task: LRN-002 Bulk upload of learners.\n";
        let mut mem = Memory::default();
        let draft = answer(msg, Some(""), &mut mem, &Now::default(), &at).unwrap();
        let repos = [API.to_string(), WEB.to_string()];
        let texts = crate::saving::drafts(&draft.text, &repos);
        assert_eq!(
            texts[API],
            "feat(api): add bulk upload of learners\n\nPart of LRN-002."
        );
        assert_eq!(texts.len(), 2);
        let msg =
            "The user has a question about feature LRN-002 Bulk upload. They read your answer";
        let told = answer(msg, Some("Read,Grep,Glob"), &mut mem, &Now::default(), &at).unwrap();
        assert!(told.text.contains("LRN-002 Bulk upload") && told.text.contains("decisions.md"));
        assert!(draft.result.is_none() && told.result.is_none());
    }
}
