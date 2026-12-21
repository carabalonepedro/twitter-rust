// Gives Control Panel for Twitter's options page the extension calls it uses,
// backed by the app. Injected before the page's own scripts run.
(function () {
  if (!window.location.pathname.startsWith('/cpft/')) return;

  const invoke = (command, args) => window.__TAURI_INTERNALS__.invoke(command, args || {});

  // The page calls getMessage() and getManifest() synchronously while loading
  function loadJson(path) {
    try {
      const request = new XMLHttpRequest();
      request.open('GET', path, false);
      request.send(null);
      return JSON.parse(request.responseText);
    } catch (error) {
      console.warn(`[control-panel] could not load ${path}:`, error);
      return {};
    }
  }
  const messages = loadJson('/cpft/_locales/en/messages.json');
  const manifest = { manifest_version: 3, version: '0', ...loadJson('/cpft/manifest.json') };

  let latest = null;
  const storageListeners = new Set();

  // Called with command results and, by the app, after every change
  function receive(update) {
    if (latest && update.revision <= latest.revision) return;
    const previous = latest;
    latest = update;
    if (!previous) return;

    const changes = {};
    for (const key of new Set([...Object.keys(previous.config), ...Object.keys(update.config)])) {
      const oldValue = previous.config[key];
      const newValue = update.config[key];
      if (JSON.stringify(oldValue) !== JSON.stringify(newValue)) changes[key] = { oldValue, newValue };
    }
    if (Object.keys(changes).length === 0) return;
    for (const listener of [...storageListeners]) {
      try {
        listener(changes, 'local');
      } catch (error) {
        console.error('[control-panel] storage listener failed:', error);
      }
    }
  }
  window.__cpftReceive = receive;

  function pick(all, keys) {
    if (keys == null) return { ...all };
    if (typeof keys === 'object' && !Array.isArray(keys)) {
      return Object.fromEntries(
        Object.entries(keys).map(([key, fallback]) => [key, key in all ? all[key] : fallback]),
      );
    }
    return Object.fromEntries([keys].flat().filter((key) => key in all).map((key) => [key, all[key]]));
  }

  // Extension calls report failure through runtime.lastError during the callback
  function settle(promise, callback) {
    if (typeof callback !== 'function') return promise;
    promise.then(
      (result) => callback(result),
      (error) => {
        runtime.lastError = { message: String(error) };
        try {
          callback();
        } finally {
          runtime.lastError = null;
        }
      },
    );
  }

  const onChanged = {
    addListener: (listener) => storageListeners.add(listener),
    removeListener: (listener) => storageListeners.delete(listener),
  };

  const runtime = {
    id: 'cpft-tauri',
    lastError: null,
    getManifest: () => manifest,
    getURL: (path) => './' + String(path || '').replace(/^\/+/, ''),
    onMessage: { addListener() {}, removeListener() {} },
    sendMessage(message, callback) {
      if (message?.type !== 'SET_SETTINGS') return settle(Promise.resolve({}), callback);
      const stored = invoke('cpft_settings_set', {
        changes: message.settings || {},
        replace: Boolean(message.replace),
      }).then(receive);
      return settle(stored.then(() => ({ ok: true }), (error) => ({ error: String(error) })), callback);
    },
  };

  window.chrome = {
    // Tauri sends messages through this when its protocol is unavailable
    webview: window.chrome?.webview,
    runtime,
    i18n: {
      getMessage(key, substitutions) {
        const entry = messages[key];
        if (typeof entry?.message !== 'string') return '';
        const values = substitutions == null ? [] : [substitutions].flat();
        const fill = (text) => text.replace(/\$(\d)/g, (_match, n) => String(values[n - 1] ?? ''));
        // "$COUNT$" names an entry in placeholders, usually "$1"
        const placeholders = Object.fromEntries(
          Object.entries(entry.placeholders || {}).map(([name, { content }]) => [name.toLowerCase(), content]),
        );
        return entry.message.replace(/\$(\w+)\$|\$(\d)/g, (match, name) =>
          name === undefined ? fill(match) : fill(placeholders[name.toLowerCase()] ?? match),
        );
      },
      getUILanguage: () => navigator.language || 'en',
    },
    storage: {
      local: {
        get(keys, callback) {
          const read = invoke('cpft_storage_get').then((current) => {
            receive(current);
            return pick(latest.config, keys);
          });
          return settle(read, callback);
        },
        set: (items, callback) =>
          settle(invoke('cpft_storage_set', { items: items || {} }).then(receive), callback),
        remove: (keys, callback) =>
          settle(invoke('cpft_storage_remove', { keys: [keys].flat() }).then(receive), callback),
        onChanged,
      },
      onChanged,
    },
    tabs: {
      query: (_query, callback) => settle(Promise.resolve([]), callback),
      sendMessage: (_id, _message, callback) => settle(Promise.resolve(null), callback),
      create({ url }) {
        if (url) window.open(url, '_blank');
      },
    },
  };
})();
