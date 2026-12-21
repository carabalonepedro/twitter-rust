import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'

const root = new URL('../../', import.meta.url)
const source = readFileSync(new URL('src/control_panel/options_shim.js', root), 'utf8')

function load(invoke) {
  const webview = {}
  const window = {
    location: { pathname: '/cpft/options.html' },
    chrome: { webview },
    __TAURI_INTERNALS__: { invoke },
  }
  class XMLHttpRequest {
    open(_method, path) {
      this.path = path
    }
    send() {
      this.responseText = readFileSync(new URL('dist' + this.path, root), 'utf8')
    }
  }
  new Function('window', 'navigator', 'XMLHttpRequest', source)(window, {}, XMLHttpRequest)
  return { window, chrome: window.chrome, webview }
}

const stored = { revision: 1, config: { enabled: false, settings: { a: 1 }, tab: 'x' } }

test('keeps the channel Tauri uses', () => {
  const { chrome, webview } = load()
  assert.equal(chrome.webview, webview)
})

test('reports the bundled version', () => {
  const { version } = JSON.parse(readFileSync(new URL('dist/cpft/manifest.json', root), 'utf8'))
  assert.equal(load().chrome.runtime.getManifest().version, version)
})

test('fills placeholders in messages', () => {
  const { chrome } = load()
  assert.equal(chrome.i18n.getMessage('hideQuotesFromCount', '3'), 'Muted users (3)')
  assert.equal(chrome.i18n.getMessage('missing'), '')
})

test('reads all, one, several, or with defaults', async () => {
  const { chrome } = load(async () => stored)
  assert.deepEqual(await chrome.storage.local.get(), stored.config)
  assert.deepEqual(await chrome.storage.local.get('tab'), { tab: 'x' })
  assert.deepEqual(await chrome.storage.local.get(['tab', 'none']), { tab: 'x' })
  assert.deepEqual(await chrome.storage.local.get({ none: 5 }), { none: 5 })
})

test('hears about changes made elsewhere, once', async () => {
  const { window, chrome } = load(async () => stored)
  await chrome.storage.local.get()
  const heard = []
  chrome.storage.onChanged.addListener((changes) => heard.push(changes))
  const update = { revision: 2, config: { ...stored.config, enabled: true } }
  window.__cpftReceive(update)
  window.__cpftReceive(update)
  assert.deepEqual(heard, [{ enabled: { oldValue: false, newValue: true } }])
})

test('settings changes are merged by the app', async () => {
  const calls = []
  const { chrome } = load(async (...call) => (calls.push(call), stored))
  const response = await new Promise((resolve) =>
    chrome.runtime.sendMessage({ type: 'SET_SETTINGS', settings: { b: 2 } }, resolve),
  )
  assert.deepEqual(response, { ok: true })
  assert.deepEqual(calls, [['cpft_settings_set', { changes: { b: 2 }, replace: false }]])
})

test('a failed write reaches the page as lastError', async () => {
  const { chrome } = load(async () => Promise.reject('denied'))
  const seen = await new Promise((resolve) =>
    chrome.storage.local.set({ a: 1 }, () => resolve(chrome.runtime.lastError)),
  )
  assert.deepEqual(seen, { message: 'denied' })
  assert.equal(chrome.runtime.lastError, null)
})
