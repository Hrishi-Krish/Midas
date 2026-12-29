//! Skills and plugins: folders that teach Claude something. The project's own reach Midas's agents; the personal ones
//! are for the user's other Claude sessions.
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use crate::config::Ctx;
use crate::os;
use crate::process::{EnvError, Res, capture};
use crate::re;
use crate::util::{capital, expand, field, hex, list, now, realpath, whole};

const MANIFEST: &str = ".claude-plugin/plugin.json";
const SKILL: &str = "SKILL.md";
/// More than this is not something to edit on a page.
const LONGEST: u64 = 400_000;
const MOST_FILES: usize = 400;

/// Where a skill or plugin is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    Project,
    Personal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Skill,
    Plugin,
}

impl Place {
    pub fn parse(text: &str) -> Res<Place> {
        match text {
            "project" => Ok(Place::Project),
            "personal" => Ok(Place::Personal),
            _ => fail("Choose the project or your personal folder."),
        }
    }
    pub fn dir(self, ctx: &Ctx) -> PathBuf {
        match self {
            Place::Project => ctx.root.join(".claude/skills"),
            Place::Personal => ctx.personal.clone(),
        }
    }
}

impl Kind {
    pub fn parse(text: &str) -> Res<Kind> {
        match text {
            "skill" => Ok(Kind::Skill),
            "plugin" => Ok(Kind::Plugin),
            _ => fail("Choose a skill or a plugin."),
        }
    }
    pub fn word(self) -> &'static str {
        match self {
            Kind::Skill => "skill",
            Kind::Plugin => "plugin",
        }
    }
    pub fn of(at: &Path) -> Kind {
        if at.join(".claude-plugin").is_dir() {
            Kind::Plugin
        } else {
            Kind::Skill
        }
    }
}

fn fail<T>(why: &str) -> Res<T> {
    Err(EnvError(why.into()))
}

/// The user's own folder for them, as Claude Code finds it.
pub fn personal_dir() -> PathBuf {
    std::env::var("CLAUDE_CONFIG_DIR")
        .ok()
        .filter(|x| !x.is_empty())
        .map_or_else(|| expand("~/.claude"), |x| expand(&x))
        .join("skills")
}

/// Changes when the file's content does.
pub fn print(raw: &[u8]) -> String {
    hex(&Sha1::digest(raw))
}

// ---- finding them ----
/// Whether this can be the name of a new one. Claude Code takes only these.
pub fn new_name(name: &str) -> Res<()> {
    if re!(r"^[a-z0-9]+(-[a-z0-9]+)*$").is_match(name) && name.len() <= 64 {
        Ok(())
    } else {
        fail(
            "A name has only small letters, digits and single dashes, such as write-release-notes.",
        )
    }
}

/// The folder of one that is there.
pub fn find(ctx: &Ctx, place: Place, name: &str) -> Res<PathBuf> {
    let at = place.dir(ctx).join(name);
    if re!(r"^\w[\w.-]*$").is_match(name) && is_one(&at) {
        Ok(at)
    } else {
        fail("That skill or plugin is no longer there.")
    }
}

/// Whether the folder is a skill or a plugin.
pub fn is_one(at: &Path) -> bool {
    at.is_dir() && (at.join(SKILL).is_file() || at.join(".claude-plugin").is_dir())
}

/// All in one folder, by name.
fn all(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|x| (x.file_name().to_string_lossy().into_owned(), x.path()))
        .filter(|(name, at)| re!(r"^\w[\w.-]*$").is_match(name) && is_one(at))
        .collect();
    out.sort();
    out
}

/// The project's plugins that work. Claude Code does not load these by itself, so the agents are told about them.
pub fn for_agents(ctx: &Ctx) -> Vec<PathBuf> {
    all(&Place::Project.dir(ctx))
        .into_iter()
        .map(|x| x.1)
        .filter(|at| Kind::of(at) == Kind::Plugin && manifest(at).is_ok())
        .collect()
}

// ---- reading them ----
/// A key at the top of a Markdown file, between the `---` lines.
fn front(text: &str, key: &str) -> Option<String> {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    if lines.next()?.trim_end() != "---" {
        return None;
    }
    let head: Vec<&str> = lines.take_while(|x| x.trim_end() != "---").collect();
    let (at, first) = head.iter().enumerate().find_map(|(i, x)| {
        let rest = x.strip_prefix(key)?.strip_prefix(':')?;
        Some((i, rest.trim()))
    })?;
    let mut parts = vec![];
    if !re!(r"^[|>][+-]?\d?$").is_match(first) {
        parts.push(first);
    }
    // a long value goes on in lines that are set in
    parts.extend(
        head[at + 1..]
            .iter()
            .take_while(|x| x.starts_with([' ', '\t']) || x.trim().is_empty())
            .map(|x| x.trim())
            .filter(|x| !x.is_empty()),
    );
    let whole = parts.join(" ");
    let plain = if whole.starts_with('"') {
        serde_json::from_str(&whole).unwrap_or_else(|_| whole.trim_matches('"').into())
    } else if whole.starts_with('\'') {
        whole.trim_matches('\'').replace("''", "'")
    } else {
        whole
    };
    Some(plain)
}

fn manifest(at: &Path) -> Result<Value, String> {
    let raw = fs::read_to_string(at.join(MANIFEST))
        .map_err(|_| format!("{MANIFEST} is missing. Without it Claude does not see a plugin."))?;
    let v: Value =
        serde_json::from_str(&raw).map_err(|e| format!("{MANIFEST} is not valid JSON: {e}."))?;
    if field(&v, "name").is_empty() {
        return Err(format!("{MANIFEST} has no \"name\"."));
    }
    Ok(v)
}

/// What Claude reads to decide when to use it, and what is wrong with it.
fn look(at: &Path, name: &str) -> (String, Vec<String>) {
    if Kind::of(at) == Kind::Plugin {
        return match manifest(at) {
            Ok(v) => (field(&v, "description"), vec![]),
            Err(e) => (String::new(), vec![e]),
        };
    }
    let Ok(text) = fs::read_to_string(at.join(SKILL)) else {
        return (String::new(), vec![format!("{SKILL} is missing.")]);
    };
    let (about, called) = (front(&text, "description"), front(&text, "name"));
    let mut bad = vec![];
    if about.as_ref().is_none_or(String::is_empty) {
        bad.push(format!("{SKILL} has no description at the top, between two --- lines. Claude needs it to know when to use the skill."));
    }
    if let Some(x) = called.filter(|x| x != name && !x.is_empty()) {
        bad.push(format!(
            "{SKILL} calls it \"{x}\", but its folder is \"{name}\". They should be the same."
        ));
    }
    (about.unwrap_or_default(), bad)
}

/// Whether parts of it run programs without being asked: hooks and servers.
fn runs(at: &Path) -> bool {
    if Kind::of(at) == Kind::Skill {
        let text = fs::read_to_string(at.join(SKILL)).unwrap_or_default();
        return front(&text, "hooks").is_some();
    }
    let own = manifest(at).unwrap_or_default();
    at.join("hooks").is_dir()
        || at.join(".mcp.json").is_file()
        || at.join(".lsp.json").is_file()
        || ["hooks", "mcpServers", "lspServers"]
            .iter()
            .any(|k| !own[*k].is_null())
}

pub fn view(ctx: &Ctx, place: Place) -> Value {
    let dir = place.dir(ctx);
    let one = |(name, at): (String, PathBuf)| {
        let (about, bad) = look(&at, &name);
        json!({"name": name, "kind": Kind::of(&at), "about": about, "bad": bad, "runs": runs(&at),
            "linked": at.is_symlink().then(|| realpath(&at))})
    };
    json!({"id": place, "dir": dir, "items": all(&dir).into_iter().map(one).collect::<Vec<_>>()})
}

/// Every file of one, by its path with forward slashes. Links to elsewhere are left out.
pub fn files(at: &Path) -> Res<IndexMap<String, PathBuf>> {
    fn walk(top: &Path, dir: &Path, out: &mut IndexMap<String, PathBuf>) -> Res<()> {
        let mut here: Vec<_> = fs::read_dir(dir)?.flatten().collect();
        here.sort_by_key(fs::DirEntry::file_name);
        for x in here {
            let (kind, path) = (x.file_type()?, x.path());
            if kind.is_dir() && ![".git", "node_modules"].iter().any(|n| x.file_name() == *n) {
                walk(top, &path, out)?;
            } else if kind.is_file() && x.file_name() != ".DS_Store" {
                if out.len() >= MOST_FILES {
                    return Err(EnvError(format!(
                        "It has more than {MOST_FILES} files. Edit it in a code editor."
                    )));
                }
                let rest = path.strip_prefix(top).unwrap_or(&path);
                out.insert(os::slashes(&rest.to_string_lossy()), path);
            }
        }
        Ok(())
    }
    let (at, mut out) = (realpath(at), IndexMap::new());
    walk(&at, &at, &mut out)?;
    Ok(out)
}

/// One with all its files, for the page.
pub fn open(ctx: &Ctx, place: Place, name: &str) -> Res<Value> {
    let at = find(ctx, place, name)?;
    let mut all = vec![];
    for (path, file) in files(&at)? {
        let size = fs::metadata(&file)?.len();
        let raw = if size > LONGEST {
            None
        } else {
            Some(fs::read(&file)?)
        };
        let print = raw.as_deref().map(print);
        all.push(json!({"path": path, "size": size, "print": print,
            "text": raw.and_then(|x| String::from_utf8(x).ok())}));
    }
    let (about, bad) = look(&at, name);
    Ok(
        json!({"name": name, "place": place, "kind": Kind::of(&at), "about": about, "bad": bad, "runs": runs(&at), "folder": realpath(&at), "files": all}),
    )
}

/// What Claude Code itself says about a plugin: errors, then advice.
pub fn check(ctx: &Ctx, place: Place, name: &str) -> Res<Value> {
    let at = find(ctx, place, name)?;
    // in the demo there is no Claude Code to ask
    if ctx.demo || Kind::of(&at) == Kind::Skill {
        return Ok(json!({"bad": look(&at, name).1, "advice": []}));
    }
    let mut c = std::process::Command::new(os::program(&ctx.tools.claude));
    c.args(["plugin", "validate", "--json"]).arg(realpath(&at));
    let said = capture(c, None, false, Duration::from_secs(30))?;
    let v: Value = serde_json::from_str(&said.out)
        .map_err(|_| EnvError("Claude Code could not check this plugin.".into()))?;
    let (mut bad, mut advice) = (vec![], vec![]);
    for part in std::iter::once(&v["manifest"]).chain(list(&v, "contents")) {
        let file = Path::new(&field(part, "file"))
            .file_name()
            .map_or(String::new(), |x| x.to_string_lossy().into_owned());
        for (key, out) in [("errors", &mut bad), ("warnings", &mut advice)] {
            out.extend(
                list(part, key)
                    .iter()
                    .map(|x| format!("{file}: {}", field(x, "message"))),
            );
        }
    }
    Ok(json!({"bad": bad, "advice": advice}))
}

// ---- changing them ----
/// A file of one of them, by a path that came from the page.
fn inside(at: &Path, path: &str) -> Res<PathBuf> {
    let good = path.len() <= 200
        && path.split('/').all(|x| {
            re!(r"^[\w.@+-][\w.@+ -]*$").is_match(x) && !x.ends_with(['.', ' ']) && x != ".git"
        });
    let (top, file) = (realpath(at), realpath(&at.join(path)));
    if !good || !file.starts_with(&top) || file == top {
        return fail("Use a path inside the folder, such as references/style.md.");
    }
    Ok(file)
}

/// Makes a small one that works, for the user to fill in.
pub fn create(ctx: &Ctx, place: Place, kind: Kind, name: &str, about: &str) -> Res<()> {
    new_name(name)?;
    if about.is_empty() {
        return fail("Say in a sentence what it does and when Claude should use it.");
    }
    let at = place.dir(ctx).join(name);
    if at.exists() {
        return fail("There is already one with this name.");
    }
    let skill = |name: &str| {
        // a JSON text is also a valid YAML one, whatever characters it has
        format!(
            "---\nname: {name}\ndescription: {}\n---\n\n# {}\n\nWrite here what Claude should do, step by step.\n",
            json!(about),
            capital(&name.replace('-', " "))
        )
    };
    let texts = match kind {
        Kind::Skill => vec![(SKILL.to_string(), skill(name))],
        Kind::Plugin => vec![
            (
                MANIFEST.into(),
                format!(
                    "{:#}\n",
                    json!({"name": name, "version": "0.1.0", "description": about})
                ),
            ),
            (format!("skills/{name}/{SKILL}"), skill(name)),
        ],
    };
    for (path, text) in texts {
        write(&at.join(path), text.as_bytes())?;
    }
    Ok(())
}

fn write(file: &Path, raw: &[u8]) -> Res<()> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    Ok(fs::write(file, raw)?)
}

/// Saves one file. `seen`: the print of what the user was editing, or empty for a new file.
pub fn save(ctx: &Ctx, place: Place, name: &str, path: &str, text: &str, seen: &str) -> Res<()> {
    let file = inside(&find(ctx, place, name)?, path)?;
    match fs::read(&file) {
        Ok(_) if seen.is_empty() => fail("There is already a file with this name."),
        Ok(raw) if print(&raw) != seen => fail(
            "This file changed on disk since you opened it. Copy your text, open the file again and put it in.",
        ),
        // a text box on a page knows only \n
        Ok(raw) if raw.windows(2).any(|x| x == b"\r\n") => write(
            &file,
            text.replace("\r\n", "\n").replace('\n', "\r\n").as_bytes(),
        ),
        Err(_) if !seen.is_empty() => fail("This file is no longer there."),
        _ => write(&file, text.as_bytes()),
    }
}

/// Removes one file. A copy of the whole folder is kept.
pub fn drop_file(ctx: &Ctx, place: Place, name: &str, path: &str) -> Res<()> {
    let at = find(ctx, place, name)?;
    let file = inside(&at, path)?;
    if [SKILL, MANIFEST].contains(&path) && at.join(path).is_file() {
        return fail("It does not work without this file. To remove all of it, use Delete.");
    }
    keep(ctx, &at, name)?;
    Ok(fs::remove_file(file)?)
}

/// Removes one. A copy is kept in Midas's own folder.
pub fn remove(ctx: &Ctx, place: Place, name: &str) -> Res<()> {
    let at = find(ctx, place, name)?;
    keep(ctx, &at, name)?;
    if at.is_symlink() {
        // only the link: the folder it leads to belongs to something else
        return Ok(fs::remove_file(&at).or_else(|_| fs::remove_dir(&at))?);
    }
    Ok(fs::remove_dir_all(at)?)
}

/// Puts a copy in the other place.
pub fn copy(ctx: &Ctx, from: Place, name: &str, to: Place) -> Res<()> {
    let (at, new) = (find(ctx, from, name)?, to.dir(ctx).join(name));
    if new.exists() {
        return fail("There is already one with this name.");
    }
    copy_files(&at, &new)
}

/// Copies only its files: no links to elsewhere, no installed packages.
pub fn copy_files(from: &Path, to: &Path) -> Res<()> {
    for (path, file) in files(from)? {
        let new = to.join(path);
        if let Some(dir) = new.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::copy(file, new)?;
    }
    Ok(())
}

/// Where copies of removed and replaced ones are.
pub fn kept(ctx: &Ctx) -> PathBuf {
    ctx.data.join("removed-skills")
}

fn keep(ctx: &Ctx, at: &Path, name: &str) -> Res<()> {
    let mut to = kept(ctx).join(format!("{name}-{}", whole(now() * 1000.0)));
    while to.exists() {
        to.as_mut_os_string().push("x");
    }
    os::copy_tree(&realpath(at), &to)?;
    Ok(())
}

/// The print of every file, to see later whether one changed.
pub fn prints(at: &Path) -> Res<IndexMap<String, String>> {
    files(at)?
        .into_iter()
        .map(|(path, file)| Ok((path, print(&fs::read(file)?))))
        .collect()
}

/// Makes the files of one the same as a draft's. The folder itself stays, and with it links that lead to it.
pub fn replace(ctx: &Ctx, place: Place, name: &str, draft: &Path) -> Res<()> {
    let at = place.dir(ctx).join(name);
    let new = files(draft)?;
    if at.exists() {
        keep(ctx, &at, name)?;
        for (path, file) in files(&at)? {
            if !new.contains_key(&path) {
                fs::remove_file(file)?;
            }
        }
    }
    for (path, file) in new {
        let to = at.join(path);
        let raw = fs::read(&file)?;
        if fs::read(&to).ok().as_deref() != Some(&*raw) {
            write(&to, &raw)?;
        }
    }
    Ok(())
}

/// What is wrong with a draft, and whether it runs programs by itself.
pub fn judge(at: &Path, name: &str, kind: Kind) -> (Vec<String>, bool) {
    if kind == Kind::Plugin && Kind::of(at) == Kind::Skill {
        return (vec![format!("{MANIFEST} is missing.")], false);
    }
    (look(at, name).1, runs(at))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_top_of_a_skill() {
        for (text, about) in [
            ("---\nname: a\ndescription: Do: it\n---\nx", Some("Do: it")),
            ("---\ndescription: \"a \\\"b\\\"\"\n---", Some("a \"b\"")),
            ("---\ndescription: 'it''s'\n---", Some("it's")),
            (
                "---\ndescription: >-\n  one\n  two\nname: x\n---",
                Some("one two"),
            ),
            ("---\ndescription: one\n  two\n---", Some("one two")),
            ("---\nname: a\n---\ndescription: later", None),
            ("description: x", None),
            ("", None),
        ] {
            assert_eq!(front(text, "description").as_deref(), about, "{text}");
        }
    }

    #[test]
    fn a_path_stays_in_its_folder() {
        let d = tempfile::tempdir().unwrap();
        let (at, out) = (d.path().join("a"), d.path().join("out"));
        fs::create_dir_all(&at).unwrap();
        fs::create_dir_all(&out).unwrap();
        os::link(&out, &at.join("link")).unwrap();
        for x in ["SKILL.md", ".claude-plugin/plugin.json", "a b/c.txt"] {
            assert!(inside(&at, x).is_ok(), "{x}");
        }
        for x in [
            "",
            ".",
            "..",
            "../x",
            "a/../../x",
            "/etc/x",
            "a//b",
            "link/x",
            ".git/config",
            "a\\b",
            "C:x",
            "x/",
            "link",
        ] {
            assert!(inside(&at, x).is_err(), "{x}");
        }
    }

    #[test]
    fn names_are_ones_that_claude_takes() {
        assert!(
            ["a", "write-notes", "x2"]
                .iter()
                .all(|x| new_name(x).is_ok())
        );
        assert!(
            ["", "A", "a--b", "-a", "a-", "a b", "../a", "a.b"]
                .iter()
                .all(|x| new_name(x).is_err())
        );
    }
}
