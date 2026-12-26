// Tiny headless-Chrome driver for test scripts (Node 22, no packages).
// import { open } from '<this file>'; const p = await open('http://localhost:3100'); ... await p.close()
import { spawn } from 'node:child_process'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

export async function open(url, { width = 1400, height = 900 } = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'autobuild-chrome-'))
  const chrome = spawn(process.env.MIDAS_CHROME || 'google-chrome', ['--headless=new', '--remote-debugging-port=0', `--user-data-dir=${dir}`,
    `--window-size=${width},${height}`, '--no-first-run', 'about:blank'], { stdio: ['ignore', 'ignore', 'pipe'] })
  const reap = () => chrome.kill('SIGKILL') // the script crashed: don't leave Chrome behind
  process.on('exit', reap)
  const ws0 = await new Promise((ok, no) => {
    let buf = ''
    chrome.stderr.on('data', (d) => { buf += d; const m = buf.match(/ws:\/\/\S+/); if (m) ok(m[0]) })
    chrome.on('exit', () => no(new Error('Chrome exited: ' + buf.slice(-300))))
  })
  const targets = await (await fetch(`http://${new URL(ws0).host}/json`)).json()
  const ws = new WebSocket(targets.find((t) => t.type === 'page').webSocketDebuggerUrl)
  await new Promise((ok) => { ws.onopen = ok })
  let id = 0
  const waiting = new Map()
  const errors = []
  const dialogs = [] // alert/confirm texts; they are accepted automatically
  ws.onmessage = (e) => {
    const m = JSON.parse(e.data)
    if (m.id) { const w = waiting.get(m.id); waiting.delete(m.id); m.error ? w.no(new Error(m.error.message)) : w.ok(m.result) }
    if (m.method === 'Runtime.exceptionThrown') errors.push(m.params.exceptionDetails.exception?.description ?? 'error')
    if (m.method === 'Page.javascriptDialogOpening') { dialogs.push(m.params.message); cdp('Page.handleJavaScriptDialog', { accept: true }).catch(() => {}) }
  }
  const cdp = (method, params = {}) => new Promise((ok, no) => {
    const timer = setTimeout(() => no(new Error(method + ' timed out')), 30000)
    waiting.set(++id, { ok: (v) => { clearTimeout(timer); ok(v) }, no: (e) => { clearTimeout(timer); no(e) } }); ws.send(JSON.stringify({ id, method, params })) })
  await cdp('Page.enable'); await cdp('Runtime.enable')
  const evaluate = async (expression) => {
    const r = await cdp('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true })
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text)
    return r.result.value
  }
  const sleep = (ms) => new Promise((ok) => setTimeout(ok, ms))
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
      const gone = new Promise((ok) => { chrome.once('exit', ok); setTimeout(() => { chrome.kill('SIGKILL'); ok() }, 4000).unref() })
      cdp('Browser.close').catch(() => {})
      await gone
      ws.close(); chrome.stderr.destroy(); process.off('exit', reap)
      try { rmSync(dir, { recursive: true, force: true, maxRetries: 3 }) } catch { /* temp files only */ }
    },
  }
  await page.goto(url)
  return page
}
