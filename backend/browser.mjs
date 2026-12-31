// Tiny headless-Chrome driver for test scripts (Node 22, no packages).
// import { open } from '<this file>'; const p = await open('http://localhost:3100'); ...; end with await p.close()
import { spawn } from 'node:child_process'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

// Chrome is talked to through pipes that do not keep Node alive, so a script that forgets close() still ends.
const running = new Map() // each Chrome and its profile folder
const reap = () => {
  for (const [chrome, dir] of running) {
    chrome.kill('SIGKILL')
    try { rmSync(dir, { recursive: true, force: true, maxRetries: 3 }) } catch { /* temp files only */ }
  }
  running.clear()
}
process.on('exit', reap)
for (const s of ['SIGINT', 'SIGTERM', 'SIGHUP']) {
  process.once(s, () => {
    if (process.listenerCount(s) > 0) return // the script handles it itself; Chrome goes when the script ends
    reap()
    process.kill(process.pid, s) // end the way the signal would have
  })
}

export async function open(url, { width = 1400, height = 900 } = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'autobuild-chrome-'))
  const chrome = spawn(process.env.MIDAS_CHROME || 'google-chrome', ['--headless=new', '--remote-debugging-pipe', `--user-data-dir=${dir}`,
    `--window-size=${width},${height}`, '--no-first-run', 'about:blank'], { stdio: ['ignore', 'ignore', 'pipe', 'pipe', 'pipe'] })
  running.set(chrome, dir)
  const [, , err, to, from] = chrome.stdio
  let said = ''
  let gone = null // why Chrome is no longer there
  const end = (why) => { gone ??= new Error(why); waiting.forEach((w) => w.no(gone)); waiting.clear() }
  err.on('data', (d) => { said = (said + d).slice(-300) })
  chrome.on('error', (e) => end('Chrome did not start: ' + e.message))
  chrome.on('exit', () => end('Chrome exited: ' + said))
  to.on('error', () => {}) // Chrome is gone, which 'exit' reports
  let rest = ''
  from.setEncoding('utf8')
  from.on('data', (d) => {
    rest += d
    if (!d.includes('\0')) return
    const all = rest.split('\0')
    rest = all.pop()
    all.forEach(hear)
  })
  let id = 0
  const waiting = new Map()
  const errors = []
  const dialogs = [] // alert/confirm texts; they are accepted automatically
  const hear = (x) => {
    const m = JSON.parse(x)
    if (waiting.has(m.id)) { const w = waiting.get(m.id); waiting.delete(m.id); m.error ? w.no(new Error(m.error.message)) : w.ok(m.result) }
    if (m.method === 'Runtime.exceptionThrown') errors.push(m.params.exceptionDetails.exception?.description ?? 'error')
    if (m.method === 'Page.javascriptDialogOpening') { dialogs.push(m.params.message); cdp('Page.handleJavaScriptDialog', { accept: true }).catch(() => {}) }
  }
  let session
  const cdp = (method, params = {}, sessionId = session) => new Promise((ok, no) => {
    if (gone) return no(gone)
    const timer = setTimeout(() => no(new Error(method + ' timed out')), 30000)
    waiting.set(++id, { ok: (v) => { clearTimeout(timer); ok(v) }, no: (e) => { clearTimeout(timer); no(e) } })
    to.write(JSON.stringify({ id, method, params, sessionId: sessionId ?? undefined }) + '\0')
  })
  for (const x of [chrome, err, to, from]) x.unref?.()
  const sleep = (ms) => new Promise((ok) => setTimeout(ok, ms))
  let first
  for (const last = Date.now() + 15000; !first; await sleep(50)) { // the pipe can answer before the first page is there
    first = (await cdp('Target.getTargets')).targetInfos.find((t) => t.type === 'page')
    if (!first && Date.now() > last) throw new Error('Chrome opened no page')
  }
  session = (await cdp('Target.attachToTarget', { targetId: first.targetId, flatten: true })).sessionId
  await cdp('Page.enable'); await cdp('Runtime.enable')
  const evaluate = async (expression) => {
    const r = await cdp('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true })
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text)
    return r.result.value
  }
  const until = async (js, what, ms = 15000) => {
    const end = Date.now() + ms
    while (Date.now() < end) { try { if (await evaluate(js)) return } catch { /* page is navigating */ } await sleep(200) }
    throw new Error('Timed out waiting for ' + what)
  }
  // A target is a CSS selector, or 'text=Exact visible label'.
  const find = (t) => t.startsWith('text=')
    ? `[...document.querySelectorAll('button,a,label,[role],summary,li,td,span,div,p,h1,h2,h3')].filter(e=>e.innerText?.trim()===${JSON.stringify(t.slice(5))}&&e.offsetParent!==null)[0]`
    : `document.querySelector(${JSON.stringify(t)})`
  const page = {
    errors, dialogs, evaluate, sleep,
    goto: async (u) => { await cdp('Page.navigate', { url: u }); await sleep(300); await until(`document.readyState==='complete'`, u) },
    text: () => evaluate('document.body.innerText'),
    waitText: (s, ms) => until(`document.body.innerText.includes(${JSON.stringify(s)})`, `text "${s}"`, ms),
    waitFor: (t, ms) => until(`!!(${find(t)})`, t, ms),
    click: async (t) => { await until(`!!(${find(t)})`, t); await evaluate(`{const e=${find(t)};e.scrollIntoView({block:'center'});e.click()}`) },
    fill: async (t, value) => {
      await until(`!!(${find(t)})`, t)
      await evaluate(`{const e=${find(t)};e.focus();const p=e.tagName==='TEXTAREA'?HTMLTextAreaElement:e.tagName==='SELECT'?HTMLSelectElement:HTMLInputElement;
        Object.getOwnPropertyDescriptor(p.prototype,'value').set.call(e,${JSON.stringify(value)});
        e.dispatchEvent(new Event('input',{bubbles:true}));e.dispatchEvent(new Event('change',{bubbles:true}))}`)
    },
    screenshot: async (file) => writeFileSync(file, Buffer.from((await cdp('Page.captureScreenshot')).data, 'base64')),
    close: async () => {
      if (!gone) {
        chrome.ref() // Node has to stay until Chrome is gone, also when it has to be killed
        const left = new Promise((ok) => { chrome.once('exit', ok) })
        const timer = setTimeout(() => chrome.kill('SIGKILL'), 4000)
        cdp('Browser.close', {}, null).catch(() => {})
        await left
        clearTimeout(timer)
      }
      running.delete(chrome)
      try { rmSync(dir, { recursive: true, force: true, maxRetries: 3 }) } catch { /* temp files only */ }
    },
  }
  await page.goto(url)
  return page
}
