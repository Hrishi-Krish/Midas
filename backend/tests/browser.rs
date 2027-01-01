//! The browser helper for test scripts, with a real Chrome. Skipped where Chrome or node is missing.
#![cfg(unix)] // it looks for and stops processes the Unix way
#![expect(
    clippy::unwrap_used,
    reason = "a test should stop at the first surprise"
)]
mod common;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use common::{Scripted, ctx};
use midas::runner::Runner;
use midas::state::Feature;

const LIMIT: Duration = Duration::from_secs(30);

/// Answers like Chrome, but does not shut down after `Browser.close`.
const SLOW_CHROME: &str = r"#!/usr/bin/env node
const net = require('net')
const i = new net.Socket({ fd: 3 }), o = new net.Socket({ fd: 4 })
let rest = ''
i.on('data', (d) => {
  rest += d
  const all = rest.split('\0')
  rest = all.pop()
  for (const x of all) {
    const m = JSON.parse(x)
    let result = {}
    if (m.method === 'Target.getTargets') result = { targetInfos: [{ type: 'page', targetId: 't' }] }
    if (m.method === 'Target.attachToTarget') result = { sessionId: 's' }
    if (m.method === 'Runtime.evaluate') result = { result: { value: true } }
    o.write(JSON.stringify({ id: m.id, result }) + '\0')
  }
})
setInterval(() => {}, 1000)
";

/// A folder for one test's scripts and Chrome profiles.
struct Bench {
    dir: tempfile::TempDir,
    chrome: PathBuf,
}

impl Bench {
    fn new() -> Option<Bench> {
        let node = Command::new("node").arg("--version").output();
        let chrome = midas::os::chrome().filter(|_| node.is_ok_and(|x| x.status.success()));
        let Some(chrome) = chrome else {
            println!("skipped: Chrome or node is missing");
            return None;
        };
        Some(Bench {
            dir: tempfile::tempdir().unwrap(),
            chrome,
        })
    }

    fn path(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    /// Starts a script that has `open` from the helper.
    fn start(&self, body: &str) -> Child {
        let helper = json!(Path::new(env!("CARGO_MANIFEST_DIR")).join("browser.mjs"));
        let file = self.path().join("script.mjs");
        fs::write(&file, format!("import {{ open }} from {helper}\n{body}\n")).unwrap();
        Command::new("node")
            .arg(file)
            .env("MIDAS_CHROME", &self.chrome)
            .env("TMPDIR", self.path())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn chrome_runs(&self) -> bool {
        Command::new("pgrep")
            .arg("-f")
            .arg(format!("user-data-dir={}", self.path().display()))
            .output()
            .unwrap()
            .status
            .success()
    }

    fn no_chrome_is_left(&self) {
        let end = Instant::now() + Duration::from_secs(3);
        while self.chrome_runs() {
            assert!(Instant::now() < end, "Chrome is still running");
            thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Waits for the script to print a line. A script that takes too long is killed.
fn said(child: &mut Child) -> String {
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let (send, got) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        out.read_line(&mut line).ok();
        send.send(line).ok();
    });
    got.recv_timeout(LIMIT).unwrap_or_else(|_| {
        child.kill().ok();
        panic!("the script said nothing")
    })
}

fn ended(child: &mut Child, within: Duration) -> ExitStatus {
    let end = Instant::now() + within;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() > end {
            child.kill().ok();
            panic!("the script did not end");
        }
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_script_that_forgets_to_close_ends_with_its_own_code() {
    let Some(b) = Bench::new() else { return };
    for (more, code) in [("", 0), ("process.exitCode = 3", 3)] {
        let mut child = b.start(&format!(
            "await open('about:blank')\n{more}\nconsole.log('done')"
        ));
        assert_eq!(said(&mut child), "done\n");
        assert_eq!(ended(&mut child, Duration::from_secs(5)).code(), Some(code));
        b.no_chrome_is_left();
    }
}

#[test]
fn a_script_that_throws_leaves_no_chrome() {
    let Some(b) = Bench::new() else { return };
    let mut child = b.start("await open('about:blank')\nthrow new Error('on purpose')");
    assert_eq!(ended(&mut child, LIMIT).code(), Some(1));
    b.no_chrome_is_left();
}

#[test]
fn a_stopped_script_takes_chrome_with_it() {
    let Some(b) = Bench::new() else { return };
    for (name, signal) in [("TERM", libc::SIGTERM), ("INT", libc::SIGINT)] {
        let mut child =
            b.start("const p = await open('about:blank')\nconsole.log('up')\nawait p.sleep(60000)");
        assert_eq!(said(&mut child), "up\n");
        assert!(b.chrome_runs());
        let sent = Command::new("kill")
            .args([format!("-{name}"), child.id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
        assert_eq!(ended(&mut child, LIMIT).signal(), Some(signal));
        b.no_chrome_is_left();
    }
}

#[test]
fn every_function_of_the_helper_works() {
    let Some(b) = Bench::new() else { return };
    let script = r#"
import assert from 'node:assert/strict'
import { statSync } from 'node:fs'
const html = `<input id=i><textarea id=t></textarea><select id=s><option>a</option><option>b</option></select>
<button onclick="alert('hi');document.body.append('clicked')">Go</button>
<script>setTimeout(()=>{throw new Error('boom')},0)</script>`
const p = await open('data:text/html,' + html)
for (const [t, v] of [['#i', 'one'], ['#t', 'two'], ['#s', 'b']]) {
  await p.fill(t, v)
  assert.equal(await p.evaluate(`document.querySelector('${t}').value`), v)
}
await p.click('text=Go')
await p.waitText('clicked')
assert.deepEqual(p.dialogs, ['hi'])
assert.match(p.errors.join(), /boom/)
await p.screenshot(process.env.TMPDIR + '/shot.png')
assert.ok(statSync(process.env.TMPDIR + '/shot.png').size > 0)
await p.goto('data:text/html,<p id=next>second page</p>')
await p.waitFor('#next')
assert.match(await p.text(), /second page/)
await p.close()
console.log('done')"#;
    let mut child = b.start(script);
    assert_eq!(said(&mut child), "done\n");
    assert_eq!(ended(&mut child, Duration::from_secs(5)).code(), Some(0));
    b.no_chrome_is_left();
}

#[test]
fn a_chrome_that_does_not_shut_down_is_stopped_and_the_script_goes_on() {
    let Some(mut b) = Bench::new() else { return };
    b.chrome = b.path().join("slow-chrome");
    fs::write(&b.chrome, SLOW_CHROME).unwrap();
    fs::set_permissions(&b.chrome, fs::Permissions::from_mode(0o755)).unwrap();
    let mut child =
        b.start("const p = await open('about:blank')\nawait p.close()\nconsole.log('after close')");
    assert_eq!(said(&mut child), "after close\n");
    assert_eq!(ended(&mut child, Duration::from_secs(5)).code(), Some(0));
    b.no_chrome_is_left();
}

/// Opens the two built tasks on the real page: MV2-900 has problems, MV2-901 has none.
const REVIEW: &str = r#"
import assert from 'node:assert/strict'
const p = await open(URL)
try {
  const card = '#why-card-MV2-900', label = 'What failed: 2 test cases, 1 check'
  const q = (s) => `document.querySelector('${s}')`
  const shows = async (id) => {
    const fold = await p.evaluate(`${q(id)}.textContent`)
    for (const part of ['TC-1', '<b>x</b>', 'mimir-backend', 'tests (backend)', 'FAILED here', '1 more failed test case']) assert.ok(fold.includes(part), part)
    assert.ok(!fold.includes('[31m'), 'colour codes')
    assert.equal(await p.evaluate(`document.querySelectorAll('${id} b').length`), 0)
  }

  await p.waitFor('#need .ask')
  await p.evaluate(`seeCard('review:MV2-900::')`)
  await p.waitFor(card)
  assert.equal(await p.evaluate(`${q(card)}.open`), false)
  assert.equal(await p.evaluate(`${q(card + '-s')}.textContent`), label)
  await p.click(card + '-s')
  assert.equal(await p.evaluate(`${q(card)}.open`), true)
  await shows(card)

  // a redraw keeps it open and keeps the focus
  await p.evaluate(`${q(card + '-s')}.focus();window.old=${q(card)};S.features.find(f=>f.id==='MV2-900').cost=1;inbox(S)`)
  assert.equal(await p.evaluate(`window.old!==${q(card)}`), true, 'not drawn again')
  assert.equal(await p.evaluate(`${q(card)}.open`), true)
  assert.equal(await p.evaluate(`document.activeElement.id`), 'why-card-MV2-900-s')

  // 375 px wide: Chrome's window does not get that narrow, and the server refuses to be framed
  await p.evaluate(`(async()=>{const html=await(await fetch('/')).text(),f=document.createElement('iframe')
    f.id='narrow';f.style.cssText='position:fixed;left:0;top:0;width:375px;height:800px;border:0;z-index:99'
    f.srcdoc=html.replace('token=location.hash.slice(1)','token='+JSON.stringify(token));document.body.append(f)})()`)
  const inner = `document.getElementById('narrow').contentWindow`
  await p.waitFor('#narrow')
  for (let i = 0; i < 75 && !(await p.evaluate(`!!${inner}.document.querySelector('#need .ask')`)); i++) await p.sleep(200)
  await p.evaluate(`${inner}.eval("seeCard('review:MV2-900::')")`)
  const wide = await p.evaluate(`(()=>{const d=${inner}.document,why=d.querySelector('${card}');why.open=true
    return{width:${inner}.innerWidth,over:[d.documentElement,d.getElementById('main'),...why.querySelectorAll('pre')].filter(e=>e.scrollWidth>e.clientWidth).map(e=>e.id||e.tagName),texts:why.querySelectorAll('pre').length}})()`)
  assert.deepEqual(wide, { width: 375, over: [], texts: 2 })
  await p.evaluate(`document.getElementById('narrow').remove()`)

  // the task's page
  await p.evaluate(`openTask('MV2-900')`)
  await p.waitFor('#t-side #why-task-MV2-900')
  assert.equal(await p.evaluate(`${q('#why-task-MV2-900')}.open`), false)
  assert.equal(await p.evaluate(`${q('#why-task-MV2-900-s')}.textContent`), label)
  await shows('#why-task-MV2-900')

  // a task without problems
  await p.evaluate(`tab('dash');seeCard('review:MV2-901::')`)
  await p.waitFor('#tc' + 'dash-MV2-901')
  assert.equal(await p.evaluate(`document.querySelectorAll('#need .why').length`), 0)
  await p.evaluate(`openTask('MV2-901')`)
  await p.waitText('Test cases: 1 passed')
  assert.equal(await p.evaluate(`document.querySelectorAll('#t-side .why').length`), 0)

  // whatever shape the tester writes
  const text = (r) => p.evaluate(`whyFailed(${JSON.stringify(r)},'w')?.textContent ?? null`)
  const odd = await text({ checks: { a: [], b: null }, test: { failed: '1', failures: 'it broke' } })
  assert.ok(odd.includes('it broke') && odd.includes('It gave no output.'), odd)
  assert.ok((await text({ test: { failures: [null, 5, {}, []] } })).startsWith('What failed: 1 test case'))
  assert.equal(await text({ by: ['checks', 'test'], checks: { a: ['x'] }, test: { failed: 1, failures: ['y'] } }), null)
  assert.deepEqual(p.errors, [])
} finally {
  await p.close()
}
console.log('done')"#;

#[test]
fn the_review_says_what_failed() {
    let Some(b) = Bench::new() else { return };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let runner = Runner::new(Arc::new(ctx(&root)), Scripted::new(&root), true).unwrap();
    let long = "x".repeat(500);
    let bad = json!({
        "checks": {"tests (backend)": [format!("\u{1b}[31mFAILED here\u{1b}[0m {long}")]},
        "test": {"passed": 3, "failed": 2, "manual": 0, "failures": [
            {"repo": "mimir-backend", "case": "TC-1", "detail": format!("<b>x</b> {long}")},
        ]},
    });
    let good =
        json!({"checks": {}, "test": {"passed": 1, "failed": 0, "manual": 0, "failures": []}});
    {
        let mut core = runner.lock();
        for (id, result) in [("MV2-900", bad), ("MV2-901", good)] {
            let mut f = Feature::new(id, "Look at me", "Must have", "text", &[]);
            f.status = "built".into();
            f.result = Some(result);
            f.work = Some(root.display().to_string()); // for the "Test cases" button
            core.s.features.insert(id.into(), f);
            core.s.order.push(id.into());
        }
    }
    let url = midas::server::serve(&runner, 0).unwrap();
    let mut child = b.start(&format!("const URL = {}{REVIEW}", json!(url)));
    assert_eq!(said(&mut child), "done\n");
    assert_eq!(ended(&mut child, Duration::from_secs(5)).code(), Some(0));
    b.no_chrome_is_left();
}
