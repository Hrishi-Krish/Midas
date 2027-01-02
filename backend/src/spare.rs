//! The spare copy of the task list, and how the list is read and written safely.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::config::{Config, Ctx};
use crate::os;
use crate::state::{Recovered, State};
use crate::util::now;

/// What a file that may be opened holds.
enum Found {
    Good(Box<State>),
    Missing,
    Damaged(String),
}

/// An error means that the file may not be opened, which says nothing about its content.
fn load(file: &Path, cfg: &Config) -> io::Result<Found> {
    match fs::read(file) {
        Ok(bytes) => Ok(parse(bytes, cfg)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Found::Missing),
        Err(e) => Err(e),
    }
}

/// Not `read_to_string`: it reports text that is not UTF-8 like a file that may not be opened.
fn parse(bytes: Vec<u8>, cfg: &Config) -> Found {
    let read = String::from_utf8(bytes)
        .map_err(|e| e.to_string())
        .and_then(|raw| State::read(&raw, cfg));
    match read {
        Ok(s) => Found::Good(Box::new(s)),
        Err(e) => Found::Damaged(e),
    }
}

/// Writes `tmp`, waits until it is on the disk, then lets it take the place of `at`.
///
/// # Errors
/// The disk does not take the content, or the file cannot be renamed. `at` stays as it was.
pub fn replace(tmp: &Path, at: &Path, content: &[u8]) -> io::Result<()> {
    let mut file = fs::File::create(tmp)?;
    file.write_all(content)?;
    os::on_disk(&file)?;
    drop(file); // Windows does not rename an open file
    fs::rename(tmp, at)
}

fn not_opened(file: &Path, e: &io::Error) -> String {
    format!(
        "{} cannot be opened: {e}. Midas did not start and changed nothing.",
        file.display()
    )
}

/// The task list to start with, and what to tell the user if it is the spare copy.
/// Nothing is saved here, and nothing moved unless the spare copy can take its place.
///
/// # Errors
/// Neither file can be used, or one may not be opened. The text says which, in full sentences.
pub fn open(ctx: &Ctx) -> Result<(State, Option<Recovered>), String> {
    // not held while files are read
    let cfg = ctx.cfg().clone();
    let (state, spare) = (ctx.state(), ctx.state_spare());
    let damage = match load(&state, &cfg).map_err(|e| not_opened(&state, &e))? {
        Found::Good(s) => return Ok((*s, None)),
        Found::Missing => None,
        Found::Damaged(e) => Some(e),
    };
    // before anything is moved
    let made = fs::metadata(&spare).and_then(|m| m.modified());
    let found = load(&spare, &cfg).map_err(|e| not_opened(&spare, &e))?;
    let (at, spare) = (state.display(), spare.display());
    let s = match (found, &damage) {
        (Found::Good(s), _) => *s,
        (Found::Missing, None) => return Ok((State::empty(), None)),
        (Found::Missing, Some(e)) => {
            return Err(format!(
                "{at} is damaged and cannot be read: {e}. There is no spare copy at {spare}. \
                 Midas did not start and changed nothing. \
                 Put a good copy back, or move the file away to start with an empty list."
            ));
        }
        (Found::Damaged(other), Some(e)) => {
            return Err(format!(
                "{at} is damaged and cannot be read: {e}. \
                 The spare copy {spare} cannot be read either: {other}. \
                 Midas did not start and changed nothing. \
                 Put a good copy back, or move both files away to start with an empty list."
            ));
        }
        (Found::Damaged(e), None) => {
            return Err(format!(
                "{at} is missing, and the spare copy {spare} cannot be read: {e}. \
                 Midas did not start and changed nothing. \
                 Put a good copy back, or move the spare copy away to start with an empty list."
            ));
        }
    };
    // 0 only on a system that keeps no such time
    let copy = made
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |t| t.as_secs_f64());
    let file = match damage {
        None => None,
        Some(_) => Some(set_aside(ctx)?.display().to_string()),
    };
    let told = Recovered {
        copy,
        file,
        at: now(),
    };
    Ok((s, Some(told)))
}

/// Rename the damaged `state.json` to a name that no file has.
fn set_aside(ctx: &Ctx) -> Result<PathBuf, String> {
    let state = ctx.state();
    let failed = |e: io::Error| {
        format!(
            "{} is damaged and cannot be set aside: {e}. Midas did not start and changed nothing.",
            state.display()
        )
    };
    let mut n = 1;
    loop {
        let to = ctx.state_damaged(n);
        match fs::symlink_metadata(&to) {
            Ok(_) => n += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::rename(&state, &to).map_err(failed)?;
                return Ok(to);
            }
            Err(e) => return Err(failed(e)),
        }
    }
}

/// Renews the spare copy from `state.json`, if that can be read. False: a merge is being checked, so try again soon.
///
/// # Errors
/// `state.json` cannot be read, or the spare copy cannot be written. The old spare copy stays.
pub fn renew(ctx: &Ctx) -> Result<bool, String> {
    let cfg = ctx.cfg().clone();
    let (state, spare) = (ctx.state(), ctx.state_spare());
    let unread = |e: &dyn std::fmt::Display| format!("{} cannot be read: {e}", state.display());
    let bytes = fs::read(&state).map_err(|e| unread(&e))?;
    // the very bytes that are loaded here become the spare
    let s = match parse(bytes.clone(), &cfg) {
        Found::Good(s) => s,
        Found::Damaged(e) => return Err(unread(&e)),
        Found::Missing => return Err(unread(&"it is missing")),
    };
    // A spare from the middle of a merge check would make a later start take that merge back.
    if s.features.values().any(|f| f.git.back.is_some()) {
        return Ok(false);
    }
    if fs::read(&spare).is_ok_and(|old| old == bytes) {
        return Ok(true);
    }
    replace(&ctx.state_spare_tmp(), &spare, &bytes)
        .map_err(|e| format!("{} cannot be written: {e}", spare.display()))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SETTINGS;
    use crate::state::{Feature, Move};

    fn project() -> (tempfile::TempDir, Ctx) {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("app");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(
            root.join(crate::project::FILE),
            r#"{"base": "origin/main"}"#,
        )
        .unwrap();
        let mut cfg: Config = serde_json::from_str(SETTINGS).unwrap();
        cfg.project = Some(root.display().to_string());
        cfg.data = Some(d.path().join("data").display().to_string());
        let ctx = Ctx::new(d.path(), cfg).unwrap();
        (d, ctx)
    }

    /// A list that can be told from another one.
    fn list(mark: &str) -> Vec<u8> {
        let mut s = State::empty();
        s.events.push(mark.into());
        serde_json::to_vec(&s).unwrap()
    }

    fn put(file: &Path, content: Option<&[u8]>) {
        if let Some(c) = content {
            fs::write(file, c).unwrap();
        }
    }

    fn both(ctx: &Ctx) -> [Option<Vec<u8>>; 2] {
        [ctx.state(), ctx.state_spare()].map(|x| fs::read(x).ok())
    }

    /// The names of the files set aside.
    fn aside(ctx: &Ctx) -> Vec<PathBuf> {
        let all = fs::read_dir(&ctx.data).unwrap();
        all.map(|x| x.unwrap().path())
            .filter(|x| x.to_string_lossy().contains("state.damaged-"))
            .collect()
    }

    #[test]
    fn a_good_list_is_used_whatever_the_spare_holds() {
        for spare in [None, Some(&b"x"[..]), Some(&list("spare")[..])] {
            let (_d, ctx) = project();
            put(&ctx.state(), Some(&list("main")));
            put(&ctx.state_spare(), spare);
            let (s, told) = open(&ctx).unwrap();
            assert_eq!((s.events, told.is_none()), (vec!["main".to_string()], true));
        }
    }

    #[test]
    fn with_neither_file_the_list_is_empty() {
        let (_d, ctx) = project();
        let (s, told) = open(&ctx).unwrap();
        assert!(s.features.is_empty() && told.is_none(), "{told:?}");
    }

    #[test]
    fn a_missing_list_comes_back_from_the_spare() {
        let (_d, ctx) = project();
        put(&ctx.state_spare(), Some(&list("spare")));
        let (s, told) = open(&ctx).unwrap();
        let told = told.unwrap();
        assert_eq!(s.events, ["spare"]);
        assert!(told.file.is_none() && told.copy > 0.0, "{told:?}");
    }

    #[test]
    fn a_damaged_list_is_set_aside_for_the_spare() {
        let (_d, ctx) = project();
        put(&ctx.state(), Some(b"{\"cut"));
        put(&ctx.state_spare(), Some(&list("spare")));
        let (s, told) = open(&ctx).unwrap();
        let file = PathBuf::from(told.unwrap().file.unwrap());
        assert_eq!(s.events, ["spare"]);
        assert_eq!(fs::read(file).unwrap(), b"{\"cut");
        assert!(!ctx.state().exists(), "it is the caller that saves");
    }

    #[test]
    fn without_a_good_file_nothing_changes() {
        let cut = &b"{\"cut"[..];
        for (state, spare) in [
            (None, Some(cut)),
            (Some(cut), Some(cut)),
            (Some(cut), None),
            (Some(&b"\xc3"[..]), None),
        ] {
            let (_d, ctx) = project();
            put(&ctx.state(), state);
            put(&ctx.state_spare(), spare);
            let before = both(&ctx);
            let why = open(&ctx).unwrap_err();
            let named = [ctx.state(), ctx.state_spare()].map(|x| x.display().to_string());
            assert!(named.iter().all(|x| why.contains(x)), "{why}");
            assert_eq!(both(&ctx), before);
            assert!(aside(&ctx).is_empty(), "{why}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_may_not_be_opened_is_not_damaged() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |file: &Path, mode| {
            fs::set_permissions(file, fs::Permissions::from_mode(mode)).unwrap();
        };
        for (state, locked_spare) in [
            (Some(list("main")), false),
            (Some(b"x".to_vec()), true),
            (None, true),
        ] {
            let (_d, ctx) = project();
            put(&ctx.state(), state.as_deref());
            put(&ctx.state_spare(), Some(&list("spare")));
            let before = both(&ctx);
            let locked = if locked_spare {
                ctx.state_spare()
            } else {
                ctx.state()
            };
            mode(&locked, 0o000);
            let why = open(&ctx).unwrap_err();
            mode(&locked, 0o600);
            assert!(why.contains("cannot be opened"), "{why}");
            assert_eq!(both(&ctx), before);
        }
    }

    #[test]
    fn a_second_damaged_file_does_not_replace_the_first() {
        let (_d, ctx) = project();
        put(&ctx.state_spare(), Some(&list("spare")));
        for damage in [b"one", b"two"] {
            put(&ctx.state(), Some(damage));
            open(&ctx).unwrap();
        }
        let mut kept: Vec<Vec<u8>> = aside(&ctx).iter().map(|x| fs::read(x).unwrap()).collect();
        kept.sort();
        assert_eq!(kept, [b"one", b"two"]);
    }

    #[test]
    fn a_damaged_list_leaves_the_spare_alone() {
        let (_d, ctx) = project();
        put(&ctx.state(), Some(b"x"));
        put(&ctx.state_spare(), Some(&list("spare")));
        let before = both(&ctx);
        renew(&ctx).unwrap_err();
        assert_eq!(both(&ctx), before);
    }

    #[test]
    fn the_spare_waits_while_a_merge_is_checked() {
        let (_d, ctx) = project();
        let mut s = State::empty();
        let mut f = Feature::new("A-1", "Title", "small", "", &[]);
        f.git.back = Some(Move {
            repo: "app".into(),
            from: "a".into(),
            to: "b".into(),
        });
        s.features.insert("A-1".into(), f);
        put(&ctx.state(), Some(&serde_json::to_vec(&s).unwrap()));
        put(&ctx.state_spare(), Some(&list("spare")));
        let before = both(&ctx);
        assert_eq!(renew(&ctx), Ok(false));
        assert_eq!(both(&ctx), before);
    }

    #[test]
    fn a_good_list_becomes_the_spare() {
        let (_d, ctx) = project();
        put(&ctx.state(), Some(&list("main")));
        assert_eq!(renew(&ctx), Ok(true));
        assert_eq!(fs::read(ctx.state_spare()).unwrap(), list("main"));
    }
}
