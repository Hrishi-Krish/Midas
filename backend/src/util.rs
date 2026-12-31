//! Small helpers shared by every module: time, text, loose JSON, paths and prompt templates.
use std::fmt::Write as _;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};

use chrono::{Local, NaiveDateTime, TimeZone};
use serde_json::Value;

/// A regular expression that is compiled once.
#[macro_export]
macro_rules! re {
    ($pattern:expr) => {{
        static RE: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new($pattern).expect("valid pattern"));
        &*RE
    }};
}

/// Seconds since 1970.
pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// The local time as the event list writes it.
pub fn clock() -> String {
    Local::now().format("%Y-%m-%d %H:%M").to_string()
}

/// A time from the event list, back in seconds.
pub fn parse_clock(text: &str) -> Option<f64> {
    let at = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").ok()?;
    Some(Local.from_local_datetime(&at).earliest()?.timestamp() as f64)
}

pub fn local(at: f64) -> chrono::DateTime<Local> {
    Local
        .timestamp_opt(whole(at), 0)
        .earliest()
        .unwrap_or_else(Local::now)
}

/// The first `n` characters.
pub fn head(text: &str, n: usize) -> &str {
    text.char_indices()
        .nth(n)
        .and_then(|(i, _)| text.get(..i))
        .unwrap_or(text)
}

/// The last `n` characters.
pub fn tail(text: &str, n: usize) -> &str {
    if n == 0 {
        return "";
    }
    text.char_indices()
        .rev()
        .nth(n - 1)
        .and_then(|(i, _)| text.get(i..))
        .unwrap_or(text)
}

pub fn last_lines(text: &str, n: usize) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..]
        .iter()
        .map(std::string::ToString::to_string)
        .collect()
}

/// The last `n` lines of a log, without colour codes. Only its last 200,000 bytes are read.
pub fn log_lines(file: &Path, n: usize) -> std::io::Result<Vec<String>> {
    let mut file = std::fs::File::open(file)?;
    let size = file.metadata()?.len();
    file.seek(SeekFrom::Start(size.saturating_sub(200_000)))?;
    let mut raw = vec![];
    file.read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    Ok(last_lines(
        &re!(r"\x1b\[[0-9;?]*[A-Za-z]").replace_all(&text, ""),
        n,
    ))
}

/// The first line, at most 200 characters of it, and then the last `n` characters of the rest.
pub fn brief(text: &str, n: usize) -> String {
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    if rest.is_empty() {
        head(first, 200).into()
    } else {
        format!("{}\n{}", head(first, 200), tail(rest, n))
    }
}

/// The whole part. Out of range gives the nearest end, and not a number gives 0.
#[expect(
    clippy::cast_possible_truncation,
    reason = "dropping the fraction is the point, and the cast saturates"
)]
pub fn whole(x: f64) -> i64 {
    x as i64
}

/// A length as the signed number the page counts with.
pub fn count(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

pub fn round(x: f64, digits: usize) -> f64 {
    format!("{x:.digits$}").parse().unwrap_or(x)
}

pub fn capital(text: &str) -> String {
    let mut c = text.chars();
    c.next().map_or(String::new(), |x| {
        x.to_uppercase().collect::<String>() + c.as_str()
    })
}

/// Agents write their results by hand, so any field can be missing or of another type. These never fail.
pub fn text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

pub fn field(v: &Value, key: &str) -> String {
    v.get(key).map(text).unwrap_or_default()
}

/// The first of these fields that says something.
pub fn first(v: &Value, keys: &[&str]) -> String {
    keys.iter()
        .map(|k| field(v, k))
        .find(|x| !x.is_empty())
        .unwrap_or_default()
}

pub fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

pub fn strings(v: &Value, key: &str) -> Vec<String> {
    list(v, key).iter().map(text).collect()
}

pub fn number(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// Two JSON objects as one; the second wins.
pub fn merged(mut a: Value, b: Value) -> Value {
    if let (Some(a), Value::Object(b)) = (a.as_object_mut(), b) {
        a.extend(b);
    }
    a
}

pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

pub fn expand(path: &str) -> PathBuf {
    match path.strip_prefix("~") {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            home().join(rest.trim_start_matches(['/', '\\']))
        }
        _ => PathBuf::from(path),
    }
}

/// The real path, with links followed, also when its last parts do not exist yet.
pub fn realpath(path: &Path) -> PathBuf {
    let whole = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let mut todo: Vec<std::ffi::OsString> = parts(&whole);
    let (mut out, mut links) = (start(&whole), 0);
    while let Some(part) = todo.pop() {
        if part == ".." {
            out.pop();
            continue;
        }
        let next = out.join(&part);
        match std::fs::read_link(&next) {
            Ok(to) if links < 40 => {
                links += 1;
                if to.is_absolute() {
                    out = start(&to);
                }
                todo.extend(parts(&to));
            }
            _ => out = next,
        }
    }
    out
}

/// Where an absolute path begins: `/`, or a drive.
fn start(path: &Path) -> PathBuf {
    path.components()
        .take_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
        .collect()
}

fn parts(path: &Path) -> Vec<std::ffi::OsString> {
    path.components()
        .rev()
        .filter(|c| matches!(c, Component::Normal(_) | Component::ParentDir))
        .map(|c| c.as_os_str().to_owned())
        .collect()
}

/// Where a program is, if this computer has it.
pub fn which(name: &str) -> Option<PathBuf> {
    let endings = crate::os::endings();
    let found = |p: PathBuf| {
        endings.iter().find_map(|end| {
            let mut whole = p.clone().into_os_string();
            whole.push(end);
            Some(PathBuf::from(whole)).filter(|p| crate::os::may_run(p))
        })
    };
    if Path::new(name).components().count() > 1 {
        return found(name.into());
    }
    std::env::split_paths(&std::env::var_os("PATH")?).find_map(|d| found(d.join(name)))
}

/// For use inside a shell command.
pub fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

pub fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub fn decode(text: &str) -> String {
    let (raw, mut out, mut i) = (text.as_bytes(), Vec::new(), 0);
    while i < raw.len() {
        let hex = (raw[i] == b'%')
            .then(|| raw.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(raw[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The parts of an address. The user name and password are kept exactly as they are written.
#[derive(Clone)]
pub struct Url {
    pub scheme: String,
    pub netloc: String,
    pub path: String,
    pub rest: String,
}

// The address may hold a password.
impl std::fmt::Debug for Url {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Url")
            .field("scheme", &self.scheme)
            .field("place", &self.place())
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Url {
    pub fn parse(text: &str) -> Url {
        let (scheme, after) = text.split_once("://").unwrap_or(("", text));
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        let (netloc, tail) = after.split_at(end);
        let (path, rest) = tail.split_at(tail.find(['?', '#']).unwrap_or(tail.len()));
        Url {
            scheme: scheme.into(),
            netloc: netloc.into(),
            path: path.into(),
            rest: rest.into(),
        }
    }
    pub fn with_path(&self, path: &str) -> String {
        format!("{}://{}{}{}", self.scheme, self.netloc, path, self.rest)
    }
    fn place(&self) -> &str {
        self.netloc.rsplit_once('@').map_or(&self.netloc, |x| x.1)
    }
    pub fn host(&self) -> String {
        let place = self.place();
        match place.strip_prefix('[') {
            Some(v6) => v6.split(']').next().unwrap_or("").into(),
            None => place.split(':').next().unwrap_or("").to_lowercase(),
        }
    }
    pub fn port(&self) -> Option<u16> {
        self.place().rsplit_once(':')?.1.parse().ok()
    }
    pub fn login(&self) -> (String, String) {
        let user = self.netloc.rsplit_once('@').map_or("", |x| x.0);
        let (name, word) = user.split_once(':').unwrap_or((user, ""));
        (decode(name), decode(word))
    }
}

/// Bytes as lowercase hexadecimal text.
pub fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
            let _ = write!(out, "{b:02x}"); // writing to a String cannot fail
            out
        })
}

/// The first `n` characters of a text's fingerprint.
pub fn short_hash(text: &str, n: usize) -> String {
    use sha1::Digest;
    head(&hex(&sha1::Sha1::digest(text.as_bytes())), n).into()
}

/// Random text for tokens and ids.
///
/// # Panics
/// If the system has no random numbers: a token that can be guessed would be worse.
#[expect(clippy::expect_used, reason = "there is no safe way to go on")]
pub fn random_hex(bytes: usize) -> String {
    let mut b = vec![0; bytes];
    getrandom::fill(&mut b).expect("the system has no random numbers");
    hex(&b)
}

/// Fills `{name}` in a prompt. `{{` and `}}` stand for the braces themselves.
pub fn fill(template: &str, values: &[(&str, String)]) -> Result<String, String> {
    let (mut out, mut left) = (String::with_capacity(template.len() * 2), template);
    while let Some(i) = left.find(['{', '}']) {
        let (before, from) = left.split_at(i);
        let (mark, after) = from.split_at(1); // both braces are one byte
        out.push_str(before);
        left = after;
        if let Some(rest) = left.strip_prefix(mark) {
            out.push_str(mark);
            left = rest;
        } else {
            let (name, rest) = (mark == "{")
                .then(|| left.split_once('}'))
                .flatten()
                .ok_or("a brace in the prompt has no partner")?;
            out.push_str(
                &values
                    .iter()
                    .rfind(|(k, _)| *k == name)
                    .ok_or_else(|| format!("the prompt asks for {{{name}}}, which is not known"))?
                    .1,
            );
            left = rest;
        }
    }
    out.push_str(left);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_keep_doubled_braces_and_do_not_fill_values_again() {
        let v = [("a", "{b}".to_string()), ("b", "x".to_string())];
        assert_eq!(fill(r#"{{"k": {a}}} {b}"#, &v).unwrap(), r#"{"k": {b}} x"#);
        assert!(fill("{nope}", &v).is_err());
    }

    #[test]
    fn slices_count_characters() {
        assert_eq!(
            (
                head("naïve", 3),
                tail("naïve", 3),
                tail("ab", 9),
                tail("ab", 0)
            ),
            ("naï", "ïve", "ab", "")
        );
    }

    #[test]
    fn a_brief_text_keeps_its_first_line() {
        assert_eq!(brief("Web ended.", 3), "Web ended.");
        assert_eq!(brief("Web ended.\nabc\ndef", 3), "Web ended.\ndef");
    }

    #[test]
    fn log_lines_have_no_colours() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.log");
        std::fs::write(&file, "one\n\x1b[31mtwo\x1b[0m\nthree\n").unwrap();
        assert_eq!(log_lines(&file, 2).unwrap(), ["two", "three"]);
    }

    #[test]
    fn addresses() {
        let u = Url::parse("postgresql+asyncpg://me:p%40ss@localhost:5433/db?x=1");
        assert_eq!(
            (u.host().as_str(), u.port(), u.login()),
            ("localhost", Some(5433), ("me".into(), "p@ss".into()))
        );
        assert_eq!(
            u.with_path("/other"),
            "postgresql+asyncpg://me:p%40ss@localhost:5433/other?x=1"
        );
        assert_eq!(encode("a[b] c"), "a%5Bb%5D+c");
    }

    #[test]
    fn real_paths_follow_links_and_allow_missing_ends() {
        let d = tempfile::tempdir().unwrap();
        let base = d.path().canonicalize().unwrap();
        std::fs::create_dir(base.join("in")).unwrap();
        crate::os::link(&base.join("in"), &base.join("link")).unwrap();
        assert_eq!(
            realpath(&base.join("link/../in/new/file")),
            base.join("in/new/file")
        );
        assert_eq!(realpath(&base.join("link/new")), base.join("in/new"));
    }
}
