// Asks the app to bring up Midas. On success this page is replaced, so only a failure is shown.
const $ = id => document.getElementById(id)
async function connect() {
  $('title').textContent = 'Starting Midas…'
  $('why').hidden = $('again').hidden = true
  try {
    await window.__TAURI__.core.invoke('connect')
  } catch (why) {
    $('title').textContent = 'Midas did not start'
    $('why').textContent = String(why)
    $('why').hidden = $('again').hidden = false
  }
}
$('again').onclick = connect
connect()
