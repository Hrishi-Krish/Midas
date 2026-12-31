// Opens every main page of a running Midas at five sizes and in three looks: errors, what is too wide, and pictures.
// node look.mjs <address with its key> <folder for pictures>. Node 22, no packages. Ends with 1 if it found something.
import { spawn } from 'node:child_process'
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

const [url, to] = process.argv.slice(2)
if (!url?.includes('#') || !to) { console.error('Usage: node look.mjs "http://localhost:<port>/#<key>" <folder for pictures>'); process.exit(2) }
if (new URL(url).port === '8800') { console.error("Port 8800 is the user's own Midas. Start a private one with sandbox.sh."); process.exit(2) }
mkdirSync(to, { recursive: true })

const SIZES = [[375, 812], [861, 700], [980, 620], [1400, 900], [2560, 1440]]
const LOOKS = [['midas', 'light'], ['midas', 'dark'], ['contrast', 'light']]
const sleep = (ms) => new Promise((ok) => setTimeout(ok, ms))

const usual = '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
const dir = mkdtempSync(join(tmpdir(), 'midas-look-'))
const chrome = spawn(process.env.MIDAS_CHROME || (existsSync(usual) ? usual : 'google-chrome'),
  ['--headless=new', '--remote-debugging-port=0', `--user-data-dir=${dir}`, '--no-first-run', 'about:blank'], { stdio: ['ignore', 'ignore', 'pipe'] })
process.on('exit', () => { chrome.kill('SIGKILL'); try { rmSync(dir, { recursive: true, force: true, maxRetries: 5 }) } catch { /* temp files */ } })
const at = await new Promise((ok, no) => {
  let said = ''
  chrome.on('error', no)
  chrome.on('exit', () => no(new Error('The browser ended: ' + said.slice(-300))))
  chrome.stderr.on('data', (d) => { said += d; const m = said.match(/ws:\/\/([^/\s]+)\S+/); if (m) ok(m[1]) })
})
// One connection to the browser or to one of its pages.
async function connect(address) {
  const ws = new WebSocket(address), waiting = new Map(), errors = []
  await new Promise((ok, no) => { ws.onopen = ok; ws.onerror = () => no(new Error('No connection to the browser.')) })
  let id = 0
  ws.onmessage = (e) => {
    const m = JSON.parse(e.data)
    if (m.id) { const w = waiting.get(m.id); waiting.delete(m.id); m.error ? w.no(new Error(m.error.message)) : w.ok(m.result) }
    if (m.method === 'Runtime.exceptionThrown') errors.push(m.params.exceptionDetails.exception?.description ?? 'an error')
  }
  const cdp = (method, params = {}) => new Promise((ok, no) => { waiting.set(++id, { ok, no }); ws.send(JSON.stringify({ id, method, params })) })
  const run = async (expression) => {
    const r = await cdp('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true })
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text)
    return r.result.value
  }
  const until = async (js, what) => {
    for (let i = 0; i < 200; i++) { try { if (await run(js)) return } catch { /* it is loading */ } await sleep(100) }
    throw new Error(`Waited 20 seconds for ${what}.`)
  }
  return { cdp, run, until, errors }
}

// In the page, before its own script: every title becomes one long word when asked.
const LONG = `{ const real = window.fetch; window.fetch = async (...a) => { const r = await real(...a)
  if (a[0] !== '/state' || !sessionStorage.long || !r.ok) return r
  const s = await r.json(); for (const x of [...(s.features || []), ...(s.needs || [])]) if (x.title) x.title = 'W'.repeat(100)
  return new Response(JSON.stringify(s)) } }`
// What sticks out to the right, unless a box around it scrolls or cuts it off.
const WIDE = `(() => { const w = innerWidth, m = document.getElementById('main'), out = []
  for (const [n, e] of [['the page', document.documentElement], ['main', m]]) if (e.scrollWidth > e.clientWidth + 1) out.push(n + ' scrolls sideways by ' + (e.scrollWidth - e.clientWidth) + ' px')
  for (const e of m.querySelectorAll('*')) { const r = e.getBoundingClientRect(); if (!r.width || r.right <= w + 1 || e.ownerSVGElement) continue
    let p = e.parentElement; while (p && p !== m && getComputedStyle(p).overflowX === 'visible') p = p.parentElement
    if (p === m) out.push('<' + e.tagName.toLowerCase() + (e.id ? ' id=' + e.id : '') + (e.classList?.length ? ' class="' + [...e.classList].join(' ') + '"' : '') + '> ends at ' + Math.round(r.right) + ' of ' + w) }
  // text can stick out of a box that is itself narrow enough
  if (out.length) for (const e of m.querySelectorAll('button,a,p,h1,h2,h3,h4,span,td,li,b')) if (e.clientWidth && !e.children.length && e.scrollWidth > e.clientWidth + 1 && getComputedStyle(e).overflowX === 'visible') { out.push('<' + e.tagName.toLowerCase() + ' class="' + e.className + '"> holds a word that does not break: ' + e.textContent.slice(0, 20)); break }
  return out.slice(0, 4) })()`

// Everything at one size, in a profile of its own, because the look is kept in the profile.
async function look(browser, width, height) {
  const found = []
  try {
    const { browserContextId } = await browser.cdp('Target.createBrowserContext')
    const { targetId } = await browser.cdp('Target.createTarget', { url: 'about:blank', browserContextId })
    const { cdp, run, until, errors } = await connect(`ws://${at}/devtools/page/${targetId}`)
    await cdp('Page.enable'); await cdp('Runtime.enable')
    await cdp('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false })
    await cdp('Page.addScriptToEvaluateOnNewDocument', { source: LONG })
    await cdp('Page.navigate', { url })
    await until(`typeof S !== 'undefined' && !!S`, 'the page to show the state')
    for (const [theme, mode] of LOOKS) for (const long of ['', '1']) {
      await run(`localStorage.setItem('menu-theme','${theme}');localStorage.setItem('menu-mode','${mode}');localStorage.setItem('menu-motion','calm');sessionStorage.long='${long}';window.old=1;location.reload()`)
      await until(`!window.old && typeof S !== 'undefined' && !!S`, 'the page to load again')
      for (const page of await run('KEYS')) {
        await run(`tab('${page}')`)
        await sleep(long ? 60 : 350)
        const name = `${page}-${width}-${theme}-${mode}`
        for (const x of await run(WIDE)) found.push(`${name}${long && ' with long titles'}: ${x}`)
        for (const x of errors.splice(0)) found.push(`${name}: error in the script: ${x.split('\n')[0]}`)
        if (!long) writeFileSync(join(to, name + '.png'), Buffer.from((await cdp('Page.captureScreenshot')).data, 'base64'))
      }
    }
  } catch (e) { found.push(`${width} px: ${e.message}`) }
  return found
}

const browser = await connect((await (await fetch(`http://${at}/json/version`)).json()).webSocketDebuggerUrl)
const found = (await Promise.all(SIZES.map(([w, h]) => look(browser, w, h)))).flat()
console.log(found.length ? found.join('\n') : `Every page at ${SIZES.length} sizes in ${LOOKS.length} looks: nothing too wide, no errors.`)
console.log(`Pictures: ${to}`)
process.exit(found.length ? 1 : 0)
