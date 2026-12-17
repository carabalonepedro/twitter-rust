// Chrome Extension API shim for running Control Panel for Twitter options inside Tauri
(function () {
  const invoke = (cmd, args) => window.__TAURI_INTERNALS__.invoke(cmd, args || {});

  // Load English locale messages synchronously so chrome.i18n.getMessage works before options.js runs
  let messages = {};
  try {
    const xhr = new XMLHttpRequest();
    xhr.open('GET', './_locales/en/messages.json', false);
    xhr.send(null);
    if (xhr.status === 200 || xhr.status === 0) {
      messages = JSON.parse(xhr.responseText);
    }
  } catch (e) {
    console.warn('[cpft-shim] failed to load locale messages:', e);
  }

  const storageListeners = new Set();

  function pickKeys(all, keys) {
    if (keys == null) return { ...all };
    if (typeof keys === 'string') {
      return keys in all ? { [keys]: all[keys] } : {};
    }
    if (Array.isArray(keys)) {
      const out = {};
      for (const k of keys) {
        if (k in all) out[k] = all[k];
      }
      return out;
    }
    if (typeof keys === 'object') {
      const out = {};
      for (const [k, def] of Object.entries(keys)) {
        out[k] = k in all ? all[k] : def;
      }
      return out;
    }
    return { ...all };
  }

  function emitStorageChange(oldStore, newStore) {
    const changes = {};
    const keys = new Set([...Object.keys(oldStore), ...Object.keys(newStore)]);
    for (const k of keys) {
      const o = oldStore[k];
      const n = newStore[k];
      if (JSON.stringify(o) !== JSON.stringify(n)) {
        changes[k] = { oldValue: o, newValue: n };
      }
    }
    if (Object.keys(changes).length > 0) {
      for (const fn of storageListeners) {
        try {
          fn(changes, 'local');
        } catch (e) {
          console.error('[cpft-shim] storage listener error:', e);
        }
      }
    }
  }

  window.chrome = {
    runtime: {
      id: 'cpft-tauri',
      lastError: null,
      getManifest() {
        return {
          manifest_version: 3,
          version: '4.99.9',
          name: 'Control Panel for Twitter',
          host_permissions: [],
        };
      },
      getURL(path) {
        return './' + String(path || '').replace(/^\/+/, '');
      },
      onMessage: {
        addListener() {},
        removeListener() {},
      },
      sendMessage(message, callback) {
        const done = (resp) => {
          if (typeof callback === 'function') callback(resp);
        };
        if (message && message.type === 'SET_SETTINGS') {
          invoke('cpft_storage_get')
            .then((oldStore) => {
              const prevSettings =
                oldStore && typeof oldStore.settings === 'object' && oldStore.settings
                  ? oldStore.settings
                  : {};
              const nextSettings = message.replace
                ? { ...(message.settings || {}) }
                : { ...prevSettings, ...(message.settings || {}) };
              return invoke('cpft_storage_set', { items: { settings: nextSettings } }).then(
                (newStore) => {
                  emitStorageChange(oldStore || {}, newStore || {});
                  done({ ok: true });
                },
              );
            })
            .catch((err) => {
              done({ error: String(err) });
            });
          return true;
        }
        done({});
        return false;
      },
    },
    i18n: {
      getMessage(key, substitutions) {
        const entry = messages[key];
        if (!entry || typeof entry.message !== 'string') return '';
        let msg = entry.message;
        if (substitutions != null) {
          const list = Array.isArray(substitutions) ? substitutions : [substitutions];
          list.forEach((val, idx) => {
            msg = msg.replace(new RegExp('\\$' + (idx + 1), 'g'), String(val));
          });
        }
        return msg;
      },
      getUILanguage() {
        return navigator.language || 'en';
      },
    },
    storage: {
      local: {
        get(keys, callback) {
          const p = invoke('cpft_storage_get').then((all) => pickKeys(all || {}, keys));
          if (typeof callback === 'function') {
            p.then((res) => callback(res)).catch(() => callback({}));
            return;
          }
          return p;
        },
        set(items, callback) {
          const p = invoke('cpft_storage_get').then((oldStore) =>
            invoke('cpft_storage_set', { items: items || {} }).then((newStore) => {
              emitStorageChange(oldStore || {}, newStore || {});
            }),
          );
          if (typeof callback === 'function') {
            p.then(() => callback()).catch(() => callback());
            return;
          }
          return p;
        },
        remove(keys, callback) {
          const arr = Array.isArray(keys) ? keys : [keys];
          const p = invoke('cpft_storage_get').then((oldStore) =>
            invoke('cpft_storage_remove', { keys: arr }).then((newStore) => {
              emitStorageChange(oldStore || {}, newStore || {});
            }),
          );
          if (typeof callback === 'function') {
            p.then(() => callback()).catch(() => callback());
            return;
          }
          return p;
        },
        onChanged: {
          addListener(fn) {
            storageListeners.add(fn);
          },
          removeListener(fn) {
            storageListeners.delete(fn);
          },
        },
      },
      onChanged: {
        addListener(fn) {
          storageListeners.add(fn);
        },
        removeListener(fn) {
          storageListeners.delete(fn);
        },
      },
    },
    tabs: {
      query(_q, cb) {
        if (typeof cb === 'function') cb([]);
        return Promise.resolve([]);
      },
      sendMessage(_id, _msg, cb) {
        if (typeof cb === 'function') cb(null);
        return Promise.resolve(null);
      },
      create({ url }) {
        if (url) window.open(url, '_blank');
      },
    },
  };
})();
