import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'

const source = readFileSync(new URL('../../src/control_panel/page_bridge.js', import.meta.url), 'utf8')
const tick = () => new Promise((resolve) => setImmediate(resolve))

function load({ hostname = 'x.com', invoke }) {
  const listeners = {}
  const posted = []
  const calls = []
  let fromPage
  const window = {
    location: { hostname },
    addEventListener: (type, listener) => (listeners[type] = listener),
    __TAURI_INTERNALS__: {
      invoke: (command, args) => {
        calls.push([command, args])
        return invoke(command, args)
      },
    },
  }
  class BroadcastChannel {
    postMessage(message) {
      posted.push(message)
    }
    addEventListener(_type, listener) {
      fromPage = listener
    }
  }
  const quiet = { error() {} }
  new Function('window', 'BroadcastChannel', 'console', source)(window, BroadcastChannel, quiet)
  return {
    window,
    listeners,
    posted,
    calls,
    start: () => listeners.message({ source: window, data: { type: 'init', channelName: 'c' } }),
    write: (data) => fromPage({ data }),
  }
}

const config = (revision, config) => ({ revision, config })

test('does nothing outside X', () => {
  const page = load({ hostname: 'notx.com', invoke: async () => {} })
  assert.deepEqual(page.listeners, {})
})

test('asks for the current config on every load', async () => {
  const page = load({ invoke: async () => config(7, { enabled: true, settings: { a: 1 } }) })
  await page.start()
  assert.deepEqual(page.posted, [{ type: 'initial', config: { enabled: true, settings: { a: 1 } } }])
})

test('a change that arrives during the initial read wins', async () => {
  let answer
  const page = load({ invoke: () => new Promise((resolve) => (answer = resolve)) })
  const started = page.start()
  page.window.__cpftReceive(config(2, { enabled: true, settings: {} }))
  answer(config(1, { enabled: false, settings: {} }))
  await started
  assert.deepEqual(page.posted, [{ type: 'initial', config: { enabled: true, settings: {} } }])
})

test('forwards only what changed and ignores old updates', async () => {
  const page = load({ invoke: async () => config(1, { enabled: false, settings: { a: [] } }) })
  await page.start()
  page.posted.length = 0
  page.window.__cpftReceive(config(3, { enabled: true, settings: { a: [] } }))
  page.window.__cpftReceive(config(2, { enabled: false, settings: { a: [] } }))
  page.window.__cpftReceive(config(4, { enabled: true, settings: { a: [] } }))
  assert.deepEqual(page.posted, [{ type: 'change', config: { enabled: true } }])
})

test('saves what the page script writes', async () => {
  const page = load({ invoke: async () => config(1, { enabled: true, settings: {} }) })
  await page.start()
  page.write({ settings: { hideListRetweets: true } })
  assert.deepEqual(page.calls.at(-1), [
    'cpft_page_store',
    { changes: { settings: { hideListRetweets: true } } },
  ])
})

test('starts disabled when the config cannot be read', async () => {
  const page = load({ invoke: async () => Promise.reject(new Error('denied')) })
  await page.start()
  await tick()
  assert.deepEqual(page.posted, [{ type: 'initial', config: { enabled: false, settings: {} } }])
})
