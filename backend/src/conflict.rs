//! Merging two sides that changed the same places. The merge is done in a folder of its own, so that the task's files
//! stay as they are until everything is settled. An agent edits the files there; every git step is done here.
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::envs::keep_out;
use crate::process::{EnvError, Res};
use crate::re;
use crate::saving::{git, head, on_branch, run_in};
use crate::state::Env;
use crate::util::tail;

/// Why the latest of the target branch could not be merged in by git alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    /// The newest commit of the target branch.
    pub new: String,
    /// The files that both sides changed in the same places.
    pub files: Vec<String>,
    /// What to tell the user if nobody settles it.
    pub why: String,
}

impl Conflict {
    /// Files that agents may not edit, such as CLAUDE.md. The user has to settle those.
    pub fn off_limits(&self) -> bool {
        self.files.iter().any(|x| keep_out(x))
    }
}

/// A file of the conflict, and where its marks are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marked {
    pub file: String,
    /// The first and the last line of each conflict, counted from 1. Empty if the file holds no marks.
    pub places: Vec<(usize, usize)>,
}

/// The first and the last line of each conflict in the text. A mark without its partners is a place of its own.
fn places(text: &str) -> Vec<(usize, usize)> {
    let mark = re!(r"^(<{7}|\|{7}|>{7})( |\r?$)");
    let (mut found, mut open) = (Vec::new(), None::<(usize, usize)>);
    for (at, line) in (1..).zip(text.split('\n')) {
        if !mark.is_match(line) {
            continue;
        }
        if line.starts_with('<') {
            found.extend(open.replace((at, at)));
            continue;
        }
        let from = open.map_or(at, |x| x.0);
        open = Some((from, at));
        if line.starts_with('>') {
            found.extend(open.take());
        }
    }
    found.extend(open);
    found
}

/// The list of files for the agent, each with the lines of its conflicts under it.
pub fn listed(files: &[Marked]) -> String {
    /// More places than this are only counted, to keep the message short.
    const MOST: usize = 20;
    let one = |x: &Marked| {
        let mut out = format!("- `{}`", x.file);
        let lines: Vec<String> = x
            .places
            .iter()
            .take(MOST)
            .map(|&(from, to)| {
                if from == to {
                    from.to_string()
                } else {
                    format!("{from}-{to}")
                }
            })
            .collect();
        if !lines.is_empty() {
            out.push_str("\n  Conflicts at lines ");
            out.push_str(&lines.join(", "));
            if x.places.len() > MOST {
                let _ = write!(out, " and {} more", x.places.len() - MOST);
            }
        }
        out
    };
    files.iter().map(one).collect::<Vec<_>>().join("\n")
}

/// The folder in which a conflict is settled.
#[derive(Debug)]
pub struct Desk<'a> {
    pub dir: PathBuf,
    env: &'a Env,
    repo: &'a str,
    /// The task's commit and that of the target branch.
    sides: [&'a str; 2],
    files: &'a [String],
}

/// Beside the task's folder, so that an agent that may write here cannot reach the task's files.
fn place(env: &Env) -> PathBuf {
    PathBuf::from(format!("{}.merge", env.ws))
}

/// Remove what an earlier try left behind.
pub fn clear(env: &Env) -> Res<()> {
    let dir = place(env);
    match fs::remove_dir_all(&dir) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        x => x?,
    }
    for repo in env.bases.keys() {
        git(env, repo, &["worktree", "prune"])?;
    }
    Ok(())
}

/// Run git in the folder. The project's hooks stay out of it: what they need is not installed there.
fn at(dir: &Path, args: &[&str]) -> Res<crate::process::Out> {
    let quiet = [
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "merge.conflictStyle=diff3",
        "-c",
        "rerere.enabled=false",
    ];
    run_in(dir, &[&quiet[..], args].concat(), &[], None, 300)
}

fn must(dir: &Path, args: &[&str]) -> Res<String> {
    let r = at(dir, args)?;
    if r.ok {
        return Ok(r.out);
    }
    let why = if r.err.is_empty() { r.out } else { r.err };
    Err(EnvError(tail(why.trim(), 600).into()))
}

impl<'a> Desk<'a> {
    /// Begin the merge again in its own folder, where the conflicts stay open.
    pub fn open(env: &'a Env, repo: &'a str, sha: &'a str, c: &'a Conflict) -> Res<Desk<'a>> {
        clear(env)?;
        let dir = place(env);
        let to = dir.to_string_lossy();
        let own = env.repo(repo);
        must(&own, &["worktree", "add", "-q", "--detach", &to, sha])?;
        let desk = Desk {
            env,
            repo,
            sides: [sha, &c.new],
            files: &c.files,
            dir: dir.clone(),
        };
        let r = at(&dir, &["merge", "-q", "--no-commit", "--no-ff", &c.new])?;
        if !at(&dir, &["rev-parse", "-q", "--verify", "MERGE_HEAD"])?.ok {
            return Err(EnvError(format!(
                "The merge could not be prepared. {}",
                tail(r.err.trim(), 600)
            )));
        }
        Ok(desk)
    }

    /// Every file of the conflict, in order, with the places where it holds the marks now.
    pub fn marked(&self) -> Vec<Marked> {
        self.files
            .iter()
            .map(|file| Marked {
                file: file.clone(),
                places: fs::read(self.dir.join(file))
                    .map_or_else(|_| vec![], |raw| places(&String::from_utf8_lossy(&raw))),
            })
            .collect()
    }

    /// Make the merge commit out of the files as they are now. The task's branch does not move.
    /// Files that are never committed stay as git merged them, whatever a tool of the agent made of them.
    pub fn commit(&self, text: &str) -> Res<String> {
        let edited = must(&self.dir, &["diff", "--name-only", "-z"])?;
        let new = must(
            &self.dir,
            &["ls-files", "--others", "--exclude-standard", "-z"],
        )?;
        let files: BTreeSet<&str> = edited
            .split('\0')
            .chain(new.split('\0'))
            .filter(|x| !x.is_empty() && !keep_out(x))
            .collect();
        if !files.is_empty() {
            let files: Vec<&str> = files.into_iter().collect();
            must(&self.dir, &[&["add", "-A", "--"], &files[..]].concat())?;
        }
        let tree = must(&self.dir, &["write-tree"])?;
        let [ours, theirs] = self.sides;
        let args = [
            "commit-tree",
            tree.trim(),
            "-p",
            ours,
            "-p",
            theirs,
            "-m",
            text,
        ];
        Ok(git(self.env, self.repo, &args)?.trim().into())
    }
}

impl Drop for Desk<'_> {
    fn drop(&mut self) {
        if let Err(e) = clear(self.env) {
            tracing::warn!(repo = self.repo, error = %e, "the folder of a merge was not removed");
        }
    }
}

/// Move the task's branch and its files from one commit to another. Changes that are not committed stay; if they are
/// in the way, nothing moves.
pub fn jump(env: &Env, repo: &str, from: &str, to: &str) -> Res<()> {
    on_branch(env, repo)?;
    if head(env, repo)? != from {
        return Err(EnvError(
            "Something was committed in the meantime, so the branch was left as it is.".into(),
        ));
    }
    git(env, repo, &["reset", "-q", "--keep", to])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_conflict_is_one_place_from_its_first_to_its_last_mark() {
        let one = "<<<<<<< a\nx\n||||||| b\ny\n=======\nz\n>>>>>>> c\n";
        assert_eq!(places(&format!("{one}between\n{one}")), [(1, 7), (9, 15)]);
        assert_eq!(places("a\n=======\nb\n"), []);
    }

    #[test]
    fn a_mark_left_alone_is_a_place_of_its_own() {
        assert_eq!(places("a\n>>>>>>> c\n"), [(2, 2)]);
        assert_eq!(places("a\n||||||| b\n"), [(2, 2)]);
        assert_eq!(places("<<<<<<< a\nx\n"), [(1, 1)]);
        assert_eq!(places("<<<<<<< a\n<<<<<<< a\n>>>>>>> c"), [(1, 1), (2, 3)]);
    }

    #[test]
    fn lines_may_end_in_a_return_and_longer_marks_are_not_marks() {
        assert_eq!(places("<<<<<<<\r\nx\r\n>>>>>>>\r\n"), [(1, 3)]);
        assert_eq!(places("<<<<<<<<< a\n||||||||| b\n>>>>>>>>> c\n"), []);
    }

    #[test]
    fn the_list_names_twenty_places_and_counts_the_rest() {
        let files = [
            Marked {
                file: "a.txt".into(),
                places: (1..=23).map(|x| (x, x)).collect(),
            },
            Marked {
                file: "gone.txt".into(),
                places: vec![],
            },
            Marked {
                file: "b.txt".into(),
                places: vec![(120, 134), (410, 420)],
            },
        ];
        let first = (1..=20).map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            listed(&files),
            format!(
                "- `a.txt`\n  Conflicts at lines {} and 3 more\n- `gone.txt`\n- `b.txt`\n  Conflicts at lines 120-134, 410-420",
                first.join(", ")
            )
        );
    }
}
