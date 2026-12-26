//! Running other programs: once with their output, or as a long-running child that can be ended with everything it started.
use std::io::{PipeReader, Read, Write};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use crate::os;

/// Something outside the program did not work: git, the database, a file. The text is for the user.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct EnvError(pub String);

impl From<std::io::Error> for EnvError {
    fn from(e: std::io::Error) -> Self {
        EnvError(e.to_string())
    }
}
impl From<String> for EnvError {
    fn from(e: String) -> Self {
        EnvError(e)
    }
}
pub type Res<T> = Result<T, EnvError>;

/// A panic elsewhere must not take the whole program down with it.
pub fn hold<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Debug)]
pub struct Out {
    pub ok: bool,
    pub out: String,
    pub err: String,
}

fn name(cmd: &Command) -> String {
    cmd.get_program().to_string_lossy().into_owned()
}

fn plain(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw)
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

/// Run a command to its end. `merge`: errors come with the output, in order.
pub fn capture(mut cmd: Command, input: Option<&str>, merge: bool, limit: Duration) -> Res<Out> {
    let name = name(&cmd);
    let late = || {
        EnvError(format!(
            "{name} timed out after {} seconds",
            limit.as_secs()
        ))
    };
    let (out, w) = std::io::pipe()?;
    let (err, e) = if merge {
        (None, w.try_clone()?)
    } else {
        std::io::pipe().map(|(r, w)| (Some(r), w))?
    };
    cmd.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(w)
    .stderr(e);
    let mut child = cmd.spawn().map_err(|e| EnvError(format!("{name}: {e}")))?;
    drop(cmd); // it holds the writing ends, which would keep the readers waiting
    if let (Some(text), Some(mut pipe)) = (input, child.stdin.take()) {
        let text = text.to_string();
        std::thread::spawn(move || pipe.write_all(text.as_bytes()));
    }
    let end = Instant::now() + limit;
    let read = |pipe: Option<PipeReader>| {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut raw = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut raw);
            }
            let _ = tx.send(raw);
        });
        rx
    };
    let (out, err) = (read(Some(out)), read(err));
    let mut take = |rx: mpsc::Receiver<Vec<u8>>| {
        rx.recv_timeout(end.saturating_duration_since(Instant::now()))
            .map_err(|_| {
                let _ = child.kill();
                let _ = child.wait();
                late()
            })
    };
    let (out, err) = (take(out)?, take(err)?);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Out {
                ok: status.success(),
                out: plain(&out),
                err: plain(&err),
            });
        }
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            return Err(late());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Claude as the agents run it: without the `CLAUDE*` variables, so that it sees the same sign-in.
pub fn claude(program: &str) -> Command {
    let mut c = Command::new(os::program(program));
    for (k, _) in std::env::vars_os().filter(|(k, _)| k.to_string_lossy().starts_with("CLAUDE")) {
        c.env_remove(k);
    }
    c
}

/// Start something that outlives the call and has nothing to say to us, such as a browser.
pub fn detach(mut cmd: Command) -> std::io::Result<Child> {
    os::group(&mut cmd);
    cmd.stdin(Stdio::null()).spawn()
}

/// A child in a session of its own.
pub struct Proc {
    pid: u32,
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
}

impl std::fmt::Debug for Proc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Proc")
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

impl Proc {
    pub fn spawn(mut cmd: Command) -> std::io::Result<Arc<Proc>> {
        os::group(&mut cmd);
        let mut child = cmd.spawn()?;
        Ok(Arc::new(Proc {
            pid: child.id(),
            stdin: Mutex::new(child.stdin.take()),
            child: Mutex::new(child),
        }))
    }

    /// With its output and errors in one pipe.
    pub fn piped(mut cmd: Command) -> Res<(Arc<Proc>, PipeReader)> {
        let name = name(&cmd);
        let (r, w) = std::io::pipe()?;
        cmd.stdout(w.try_clone()?).stderr(w);
        Ok((
            Proc::spawn(cmd).map_err(|e| EnvError(format!("{name}: {e}")))?,
            r,
        ))
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn poll(&self) -> Option<ExitStatus> {
        hold(&self.child).try_wait().ok().flatten()
    }

    pub fn wait_for(&self, limit: Duration) -> Option<ExitStatus> {
        let end = Instant::now() + limit;
        loop {
            match self.poll() {
                None if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
                x => return x,
            }
        }
    }

    pub fn wait(&self) -> bool {
        loop {
            if let Some(s) = self.wait_for(Duration::from_secs(3600)) {
                return s.success();
            }
        }
    }

    /// False if it no longer listens.
    pub fn write(&self, line: &str) -> bool {
        hold(&self.stdin)
            .as_mut()
            .is_some_and(|p| writeln!(p, "{line}").and_then(|()| p.flush()).is_ok())
    }

    pub fn close(&self) {
        hold(&self.stdin).take();
    }

    /// End it and what it started: politely, then for good after 8 seconds.
    pub fn kill(&self) {
        for at_once in [false, true] {
            {
                let mut child = hold(&self.child);
                if !matches!(child.try_wait(), Ok(None)) {
                    return;
                }
                // The child is not reaped yet, so its number cannot belong to anything else.
                os::end_group(self.pid, at_once);
            }
            if self.wait_for(Duration::from_secs(8)).is_some() {
                return;
            }
        }
    }

    /// Ends it after `limit`, unless the returned guard is dropped first.
    pub fn end_after(self: &Arc<Self>, limit: Duration) -> mpsc::Sender<()> {
        let (tx, rx) = mpsc::channel();
        let p = self.clone();
        std::thread::spawn(move || {
            if rx.recv_timeout(limit) == Err(mpsc::RecvTimeoutError::Timeout) {
                p.kill();
            }
        });
        tx
    }
}
