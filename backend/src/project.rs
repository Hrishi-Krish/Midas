//! The project that Midas works on. A `midas.json` describes it; without one, Midas looks at the folder and works it out.
//! Nothing else in the program knows which project this is.
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::config::Slot;
use crate::envs::web_url;
use crate::os;
use crate::re;
use crate::util::capital;

/// The project file's name, in the project's own folder.
pub const FILE: &str = "midas.json";

fn bare<T: Default + PartialEq>(x: &T) -> bool {
    *x == T::default()
}

/// The git servers that Midas knows by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Server {
    Bitbucket,
    GitHub,
    Gitea,
    GitLab,
}

impl Server {
    /// From a repo's web address, as `envs::web_url` gives it. Only the host counts.
    pub fn of(web: &str) -> Option<Server> {
        let host = host(web);
        // A host with two of the words is the first of these.
        [
            ("bitbucket", Server::Bitbucket),
            ("github", Server::GitHub),
            ("gitea", Server::Gitea),
            ("gitlab", Server::GitLab),
        ]
        .into_iter()
        .find_map(|(word, server)| host.contains(word).then_some(server))
    }

    pub fn name(self) -> &'static str {
        match self {
            Server::Bitbucket => "Bitbucket",
            Server::GitHub => "GitHub",
            Server::Gitea => "Gitea",
            Server::GitLab => "GitLab",
        }
    }
}

/// The host in a web address, in small letters, without user name and password.
pub fn host(web: &str) -> String {
    let all = web.split('/').nth(2).unwrap_or("");
    all.rsplit('@').next().unwrap_or(all).to_lowercase()
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Project {
    pub name: String,
    /// What new work starts from, such as `origin/main`. A repo can have its own.
    #[serde(skip_serializing_if = "bare")]
    pub base: String,
    /// A Markdown list of things to build. Without one, tasks are added on the page.
    #[serde(skip_serializing_if = "bare")]
    pub requirements: String,
    pub repos: Vec<Repo>,
    /// Programs that must be installed.
    #[serde(skip_serializing_if = "bare")]
    pub needs: Vec<String>,
    /// Variables for a task's copy. The user's own checkout never gets them.
    #[serde(skip_serializing_if = "bare")]
    pub env: IndexMap<String, String>,
    /// Makes the folder for a task's documents and prints it as the last line. Without one, Midas makes it.
    #[serde(skip_serializing_if = "bare")]
    pub work_item: String,
    /// Run once in a new copy, in order, such as making its database.
    #[serde(skip_serializing_if = "bare")]
    pub prepare: Vec<String>,
    /// Run before an unused copy is removed.
    #[serde(skip_serializing_if = "bare")]
    pub remove: Vec<String>,
    /// Run each time before a copy's services start.
    #[serde(skip_serializing_if = "bare")]
    pub before_services: Vec<String>,
    /// Run in the task's folder after Midas has merged it, such as building and installing the project.
    #[serde(skip_serializing_if = "bare")]
    pub after_merge: Vec<String>,
    #[serde(skip_serializing_if = "bare")]
    pub services: Vec<Service>,
    /// The service whose address is opened. Without one, the last that has a port.
    #[serde(skip_serializing_if = "bare")]
    pub open: String,
    /// Prints in dollars what the project's own AI calls have cost in a copy.
    #[serde(skip_serializing_if = "bare")]
    pub spent: String,
    /// Prints `{"accounts": [{"email", "name", "role"}], "note": ""}`: who can sign in to a copy for testing.
    #[serde(skip_serializing_if = "bare")]
    pub accounts: String,
    /// Prints the address that opens a copy signed in as `MIDAS_EMAIL`.
    #[serde(skip_serializing_if = "bare")]
    pub sign_in: String,
    /// Buttons beside the services.
    #[serde(skip_serializing_if = "bare")]
    pub actions: Vec<Action>,
    /// Words that agents must not use in a command.
    #[serde(skip_serializing_if = "bare")]
    pub off_limits: Vec<String>,
    /// Where the project file is. Its `prompts/` folder adds to the agents' instructions.
    #[serde(skip)]
    pub dir: PathBuf,
    /// The git server of all its repos, if they share a known one.
    #[serde(skip)]
    pub server: Option<Server>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Repo {
    /// Its name in Midas, and its folder in a task's copy.
    pub key: String,
    /// Its folder in the project. Without one, the key. "." is the project's own folder.
    #[serde(skip_serializing_if = "bare")]
    pub path: String,
    /// Capital letters that begin its agents' names, such as WEB.
    pub id: String,
    /// What the page calls it.
    pub name: String,
    #[serde(skip_serializing_if = "bare")]
    pub base: String,
    /// Folders that git ignores and a copy needs, such as `node_modules`.
    #[serde(skip_serializing_if = "bare")]
    pub copy: Vec<String>,
    #[serde(skip_serializing_if = "bare")]
    pub checks: Vec<Check>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Check {
    pub name: String,
    pub run: String,
    /// A pattern for the lines worth showing. Without one, the end of the output.
    #[serde(skip_serializing_if = "bare")]
    pub pick: String,
    /// Only if the task changed this file.
    #[serde(skip_serializing_if = "bare")]
    pub when: String,
    /// Before the others, one at a time. The others run side by side.
    #[serde(skip_serializing_if = "bare")]
    pub first: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Service {
    pub id: String,
    pub name: String,
    /// The repo it runs in. Without one, the copy's folder.
    #[serde(skip_serializing_if = "bare")]
    pub repo: String,
    pub run: String,
    /// The port of the user's own. A task's copy gets another.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// The address that answers once it is ready, such as `/health`. Without one, an open port is enough.
    #[serde(skip_serializing_if = "bare")]
    pub ready: String,
    /// For a project with its own way to run the user's services: how to start and stop this one, and its files.
    #[serde(skip_serializing_if = "bare")]
    pub start: String,
    #[serde(skip_serializing_if = "bare")]
    pub stop: String,
    #[serde(skip_serializing_if = "bare")]
    pub pid: String,
    #[serde(skip_serializing_if = "bare")]
    pub log: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Action {
    pub id: String,
    pub name: String,
    pub run: String,
    /// Asked before it runs.
    #[serde(skip_serializing_if = "bare")]
    pub ask: String,
}

impl Repo {
    pub fn path(&self) -> &str {
        if self.path.is_empty() {
            &self.key
        } else {
            &self.path
        }
    }
    /// How its checks begin, so that a failure goes back to the right builder.
    pub fn side(&self) -> String {
        format!("{}: ", self.name.to_lowercase())
    }
}

impl Project {
    /// From the given file, from the project's folder, or worked out.
    pub fn load(root: &Path, file: Option<&Path>) -> Result<Project, String> {
        let own = root.join(FILE);
        let mut p = match file.or_else(|| own.is_file().then_some(&*own)) {
            Some(file) => {
                let raw = std::fs::read_to_string(file)
                    .map_err(|e| format!("{}: {e}", file.display()))?;
                let mut p: Project =
                    serde_json::from_str(&raw).map_err(|e| format!("{}: {e}", file.display()))?;
                p.dir = file.parent().unwrap_or(root).to_path_buf();
                if p.repos.is_empty() {
                    p.repos = Project::detect(root)?.repos;
                }
                p
            }
            None => Project::detect(root)?,
        };
        p.complete(root)?;
        Ok(p)
    }

    /// Fills in what was left out, and says what cannot work.
    fn complete(&mut self, root: &Path) -> Result<(), String> {
        if self.name.is_empty() {
            self.name = file_name(root);
        }
        if self.requirements.is_empty() && root.join("docs/requirements.md").is_file() {
            self.requirements = "docs/requirements.md".into();
        }
        let mut ids: HashSet<String> = self
            .repos
            .iter()
            .map(|r| r.id.clone())
            .filter(|x| !x.is_empty())
            .collect();
        for r in &mut self.repos {
            if !re!(r"^[\w.-]+$").is_match(&r.key) || r.key.starts_with('.') {
                return Err(format!(
                    "The repo key \"{}\" may hold only letters, digits, dots and dashes.",
                    r.key
                ));
            }
            let at = root.join(r.path());
            if !at.join(".git").exists() {
                return Err(format!(
                    "{} is not a git repository. Midas gives each task a branch of its own, so it needs one: run `git init` there and make a first commit.",
                    at.display()
                ));
            }
            if r.id.is_empty() {
                r.id = free_id(&r.key, &ids);
                ids.insert(r.id.clone());
            }
            if !re!(r"^[A-Z]+$").is_match(&r.id) {
                return Err(format!(
                    "The id \"{}\" of {} may hold only capital letters.",
                    r.id, r.key
                ));
            }
            if r.name.is_empty() {
                r.name.clone_from(&r.key);
            }
            if r.base.is_empty() {
                r.base = if self.base.is_empty() {
                    base_of(&at)
                } else {
                    self.base.clone()
                };
            }
            for c in &r.checks {
                regex::Regex::new(&c.pick)
                    .map_err(|e| format!("The pattern of the check \"{}\": {e}", c.name))?;
            }
        }
        for (what, all) in [
            ("key", self.repos.iter().map(|r| &r.key).collect::<Vec<_>>()),
            ("id", self.repos.iter().map(|r| &r.id).collect()),
            ("name", self.repos.iter().map(|r| &r.name).collect()),
        ] {
            if all.iter().collect::<HashSet<_>>().len() < all.len() {
                return Err(format!("Two repos have the same {what}."));
            }
        }
        for s in &self.services {
            if !re!(r"^\w+$").is_match(&s.id) {
                return Err(format!(
                    "The service id \"{}\" may hold only letters, digits and _.",
                    s.id
                ));
            }
            if !s.repo.is_empty() && self.repo(&s.repo).is_none() {
                return Err(format!(
                    "The service {} names a repo that is not there: {}.",
                    s.id, s.repo
                ));
            }
        }
        // No `origin` is no mistake. The address can hold a password, so only the server is kept.
        let mut found = self.repos.iter().map(|r| {
            let web = web_url(&root.join(r.path())).ok()?;
            Server::of(&web)
        });
        let first = found.next().flatten();
        self.server = first.filter(|x| found.all(|y| y == Some(*x)));
        Ok(())
    }

    /// Looks at the folder: a git repository, or a folder that holds some.
    pub fn detect(root: &Path) -> Result<Project, String> {
        let mut repos = vec![];
        if root.join(".git").exists() {
            repos.push(look_at(root, "."));
        } else {
            let mut inside: Vec<String> = std::fs::read_dir(root)
                .map_err(|e| format!("{}: {e}", root.display()))?
                .flatten()
                .filter(|x| x.path().join(".git").exists())
                .map(|x| x.file_name().to_string_lossy().into_owned())
                .filter(|x| !x.starts_with('.'))
                .collect();
            inside.sort();
            repos.extend(inside.iter().map(|x| look_at(&root.join(x), x)));
        }
        if repos.is_empty() {
            return Err(format!(
                "There is no git repository in {}. Run Midas in a project's folder, name one with `midas --project <folder>`, or run `git init` there and make a first commit.",
                root.display()
            ));
        }
        Ok(Project {
            name: file_name(root),
            repos,
            dir: root.to_path_buf(),
            ..Project::default()
        })
    }

    pub fn repo(&self, key: &str) -> Option<&Repo> {
        self.repos.iter().find(|r| r.key == key)
    }
    pub fn has(&self, key: &str) -> bool {
        self.repo(key).is_some()
    }
    pub fn keys(&self) -> Vec<String> {
        self.repos.iter().map(|r| r.key.clone()).collect()
    }
    /// The repo that an agent builds in, from its name.
    pub fn of_agent(&self, agent: &str) -> Option<&Repo> {
        let kind = agent.split('-').next().unwrap_or(agent);
        self.repos.iter().find(|r| r.id == kind)
    }
    /// The letters that begin the names of a repo's agents.
    pub fn id<'a>(&'a self, key: &'a str) -> &'a str {
        self.repo(key).map_or(key, |r| &r.id)
    }
    pub fn service(&self, id: &str) -> Option<&Service> {
        self.services.iter().find(|s| s.id == id)
    }
    /// The service that is opened in the browser.
    pub fn front(&self) -> Option<&Service> {
        self.service(&self.open)
            .or_else(|| self.services.iter().rev().find(|s| s.port.is_some()))
            .filter(|s| s.port.is_some())
    }
    /// What new work starts from, in words.
    pub fn base(&self) -> String {
        let mut all: Vec<&str> = self.repos.iter().map(|r| r.base.as_str()).collect();
        all.dedup();
        all.join(" or ")
    }
    /// What texts call the git server. Begins with a small letter if it is not known: use `capital` at the start of a sentence.
    pub fn server_name(&self) -> &'static str {
        self.server.map_or("the git server", Server::name)
    }
}

impl Service {
    pub fn port_in(&self, slot: Slot) -> Option<u16> {
        self.port.and_then(|p| p.checked_add(slot.shift))
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| "project".into(), |x| x.to_string_lossy().into_owned())
}

/// Capital letters from the last part of a repo's name that no other repo has.
fn free_id(key: &str, taken: &HashSet<String>) -> String {
    let last = key.rsplit(['-', '_', '.']).next().unwrap_or(key);
    let letters: String = last
        .chars()
        .filter(char::is_ascii_alphabetic)
        .take(10)
        .collect::<String>()
        .to_uppercase();
    let mut id = if letters.is_empty() {
        "REPO".into()
    } else {
        letters
    };
    while taken.contains(&id) {
        id.push('X');
    }
    id
}

/// The branch that new work starts from: the server's main one, or without a server the one checked out.
fn base_of(repo: &Path) -> String {
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (out.status.success() && !text.is_empty()).then_some(text)
    };
    git(&["symbolic-ref", "-q", "--short", "refs/remotes/origin/HEAD"])
        .or_else(|| {
            ["main", "master", "develop", "development", "trunk"]
                .iter()
                .map(|x| format!("origin/{x}"))
                .find(|x| {
                    git(&["rev-parse", "-q", "--verify", &format!("refs/remotes/{x}")]).is_some()
                })
        })
        .or_else(|| git(&["branch", "--show-current"]))
        .unwrap_or_else(|| "main".into())
}

/// What a repo is built with, from the files in it.
fn look_at(at: &Path, path: &str) -> Repo {
    let title = file_name(at);
    let key = re!(r"[^\w.-]+")
        .replace_all(&title, "-")
        .trim_matches(['-', '.'])
        .to_string();
    let last = key.rsplit(['-', '_']).next().unwrap_or(&key);
    let mut r = Repo {
        name: if path == "." {
            capital(&file_name(at))
        } else {
            capital(last)
        },
        path: if path == key {
            String::new()
        } else {
            path.into()
        },
        key,
        ..Repo::default()
    };
    let there = |x: &str| at.join(x).exists();
    let text = |x: &str| std::fs::read_to_string(at.join(x)).unwrap_or_default();
    let mut add = |name: &str, run: String, pick: &str| {
        r.checks.push(Check {
            name: name.into(),
            run,
            pick: pick.into(),
            ..Check::default()
        });
    };
    if there("Cargo.toml") {
        add("test", "cargo test".into(), r"^(test .* FAILED|error)");
    }
    if there("go.mod") {
        add("vet", "go vet ./...".into(), "");
        add("test", "go test ./...".into(), r"^(--- FAIL|FAIL)");
    }
    if there("pubspec.yaml") {
        add("analyze", "flutter analyze".into(), "");
        if there("test") {
            add("test", "flutter test".into(), "");
        }
    }
    if there("pom.xml") {
        add("test", "mvn -q test".into(), r"^\[ERROR\]");
    }
    if there("gradlew") || there("gradlew.bat") {
        add("test", format!("{}gradlew test", os::HERE), "");
    }
    if there("package.json") {
        let tool = if there("pnpm-lock.yaml") {
            "pnpm"
        } else if there("yarn.lock") {
            "yarn"
        } else if there("bun.lock") || there("bun.lockb") {
            "bun"
        } else {
            "npm"
        };
        let scripts = serde_json::from_str::<serde_json::Value>(&text("package.json"))
            .map(|v| v["scripts"].clone())
            .unwrap_or_default();
        for name in ["lint", "typecheck", "type-check", "test", "build"] {
            // npm puts a test that always fails in a new package
            if scripts[name]
                .as_str()
                .is_some_and(|x| !x.contains("no test specified"))
            {
                add(name, format!("{tool} run {name}"), "");
            }
        }
        r.copy.push("node_modules".into());
        r.checks.insert(
            0,
            Check {
                name: "install".into(),
                run: format!("{tool} install"),
                when: "package.json".into(),
                first: true,
                ..Check::default()
            },
        );
    }
    if ["pyproject.toml", "requirements.txt", "setup.py"]
        .iter()
        .any(|x| there(x))
    {
        let python = match [".venv", "venv"].into_iter().find(|x| there(x)) {
            Some(venv) => {
                r.copy.push(venv.into());
                Path::new(venv)
                    .join(os::VENV)
                    .join("python")
                    .to_string_lossy()
                    .into_owned()
            }
            None => os::PYTHON.into(),
        };
        if there("requirements.txt") {
            r.checks.insert(
                0,
                Check {
                    name: "install packages".into(),
                    run: format!("{python} -m pip install -q -r requirements.txt"),
                    when: "requirements.txt".into(),
                    first: true,
                    ..Check::default()
                },
            );
        }
        if there("tests") || there("test") || text("pyproject.toml").contains("pytest") {
            r.checks.push(Check {
                name: "pytest".into(),
                run: format!("{python} -m pytest -q"),
                pick: "^(FAILED|ERROR) ".into(),
                ..Check::default()
            });
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(at: &Path) {
        std::fs::create_dir_all(at.join(".git")).unwrap();
    }

    #[test]
    fn one_repository_is_a_project() {
        let d = tempfile::tempdir().unwrap();
        let at = d.path().join("My App");
        repo(&at);
        std::fs::write(at.join("go.mod"), "module x").unwrap();
        std::fs::write(
            at.join("package.json"),
            r#"{"scripts": {"lint": "eslint .", "test": "echo \"Error: no test specified\" && exit 1"}}"#,
        )
        .unwrap();
        let p = Project::load(&at, None).unwrap();
        let r = &p.repos[0];
        assert_eq!(
            (p.repos.len(), &*r.key, r.path(), &*r.id, &*r.copy[0]),
            (1, "My-App", ".", "APP", "node_modules")
        );
        assert_eq!(
            r.checks.iter().map(|c| &*c.name).collect::<Vec<_>>(),
            ["install", "vet", "test", "lint"]
        );
    }

    #[test]
    fn a_folder_of_repositories_is_a_project() {
        let d = tempfile::tempdir().unwrap();
        for x in ["shop-api", "shop-web", "other_web", ".hidden"] {
            repo(&d.path().join(x));
        }
        std::fs::create_dir(d.path().join("notes")).unwrap();
        let p = Project::load(d.path(), None);
        assert!(p.unwrap_err().contains("same name"), "both are called Web");
        std::fs::remove_dir_all(d.path().join("other_web")).unwrap();
        let p = Project::load(d.path(), None).unwrap();
        let all: Vec<_> = p
            .repos
            .iter()
            .map(|r| (&*r.key, &*r.id, &*r.name))
            .collect();
        assert_eq!(
            all,
            [("shop-api", "API", "Api"), ("shop-web", "WEB", "Web")]
        );
    }

    #[test]
    fn a_folder_without_git_is_refused_with_what_to_do() {
        let d = tempfile::tempdir().unwrap();
        assert!(
            Project::load(d.path(), None)
                .unwrap_err()
                .contains("git init")
        );
    }

    #[test]
    fn a_project_file_wins_and_mistakes_in_it_are_named() {
        let d = tempfile::tempdir().unwrap();
        repo(&d.path().join("a"));
        let try_it = |text: &str| {
            std::fs::write(d.path().join(FILE), text).unwrap();
            Project::load(d.path(), None)
        };
        let p = try_it(r#"{"name": "N", "base": "trunk", "repos": [{"key": "a", "id": "QQ"}]}"#)
            .unwrap();
        assert_eq!(
            (&*p.name, &*p.repos[0].id, &*p.base()),
            ("N", "QQ", "trunk")
        );
        let p = try_it(r#"{"repos": [{"key": "a"}], "after_merge": ["make install"]}"#).unwrap();
        assert_eq!(p.after_merge, ["make install"]);
        for (text, part) in [
            (r#"{"repo": []}"#, "unknown field"),
            (r#"{"after_merged": []}"#, "unknown field"),
            (r#"{"repos": [{"key": "b"}]}"#, "not a git repository"),
            (
                r#"{"repos": [{"key": "a", "id": "a1"}]}"#,
                "capital letters",
            ),
            (
                r#"{"repos": [{"key": "a", "checks": [{"pick": "("}]}]}"#,
                "pattern",
            ),
            (r#"{"services": [{"id": "x", "repo": "z"}]}"#, "not there"),
        ] {
            let why = try_it(text).unwrap_err();
            assert!(why.contains(part), "{why}");
        }
    }

    #[test]
    fn what_was_found_can_be_saved_and_read_again() {
        let d = tempfile::tempdir().unwrap();
        repo(d.path());
        std::fs::write(d.path().join("Cargo.toml"), "").unwrap();
        let p = Project::load(d.path(), None).unwrap();
        let text = serde_json::to_string_pretty(&p).unwrap();
        assert!(!text.contains("sign_in"), "{text}");
        std::fs::write(d.path().join(FILE), text).unwrap();
        assert_eq!(Project::load(d.path(), None).unwrap(), p);
    }

    #[test]
    fn the_server_is_read_from_the_host_alone() {
        for (web, want) in [
            ("https://github.com/a/b", Some(Server::GitHub)),
            ("https://GitHub.com/a/b", Some(Server::GitHub)),
            ("https://github.com/a/gitlab-tools", Some(Server::GitHub)),
            (
                "https://gitlab-ci-token:x@github.com/a/b",
                Some(Server::GitHub),
            ),
            ("https://github-work/a/b", Some(Server::GitHub)),
            ("https://gitlab.com/a/b", Some(Server::GitLab)),
            ("https://gitlab.example.com:8443/a/b", Some(Server::GitLab)),
            ("https://gitea.example.com/a/b", Some(Server::Gitea)),
            ("https://bitbucket.org/a/b", Some(Server::Bitbucket)),
            ("https://git.example.com/a/b", None),
            ("https://codeberg.org/a/b", None),
            ("", None),
        ] {
            assert_eq!(Server::of(web), want, "{web}");
        }
    }

    /// A project of one repository for each address. An empty address means no `origin`.
    fn with_remotes(remotes: &[&str]) -> Project {
        let d = tempfile::tempdir().unwrap();
        for (i, remote) in remotes.iter().enumerate() {
            let at = d.path().join(format!("r{i}"));
            let git = |args: &[&str]| {
                let done = Command::new("git").arg("-C").arg(&at).args(args).output();
                assert!(done.unwrap().status.success(), "git {args:?}");
            };
            std::fs::create_dir(&at).unwrap();
            git(&["init", "-q"]);
            if !remote.is_empty() {
                git(&["remote", "add", "origin", remote]);
            }
        }
        Project::load(d.path(), None).unwrap()
    }

    #[test]
    fn a_project_names_the_server_that_all_its_repos_share() {
        let (hub, lab) = ("git@github.com:a/b.git", "git@gitlab.com:a/b.git");
        for (remotes, want) in [
            (&[hub][..], "GitHub"),
            (&["git@github-work:a/b.git"], "GitHub"),
            (&["/srv/b.git"], "the git server"),
            (&[""], "the git server"),
            (&["ssh://bob@github.com/a/b.git"], "the git server"),
            (&[hub, "https://github.com/a/c.git"], "GitHub"),
            (&[hub, lab], "the git server"),
            (&[hub, "git@git.example.com:a/b.git"], "the git server"),
            (&["", hub], "the git server"),
        ] {
            assert_eq!(with_remotes(remotes).server_name(), want, "{remotes:?}");
        }
    }

    #[test]
    fn the_server_is_not_written_to_the_project_file() {
        let p = Project {
            server: Some(Server::GitHub),
            ..Project::default()
        };
        let text = serde_json::to_string(&p).unwrap();
        assert!(!text.contains("\"server\""), "{text}");
    }
}
