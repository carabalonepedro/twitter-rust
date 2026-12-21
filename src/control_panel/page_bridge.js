// Stands in for Control Panel for Twitter's content.js on x.com. This is the
// start of a function body: control_panel/mod.rs appends the page script to it,
// so an early return also skips the page script.
if (!/(^|\.)(x|twitter)\.com$/i.test(window.location.hostname)) return;
if (window.__cpftBootstrapped) return;
window.__cpftBootstrapped = true;

const invoke = (command, args) => window.__TAURI_INTERNALS__.invoke(command, args || {});
const report = (what) => (error) => console.error(`[control-panel] ${what}:`, error);

window.addEventListener('keydown', (event) => {
  if ((event.ctrlKey || event.metaKey) && !event.altKey && !event.shiftKey && event.key === ',') {
    event.preventDefault();
    invoke('cpft_open_options').catch(report('could not open the options window'));
  }
}, true);

let latest = null;
let pageChannel = null;
let initialSent = false;

// The app calls this after every change
window.__cpftReceive = (update) => {
  if (latest && update.revision <= latest.revision) return;
  const previous = latest;
  latest = update;
  if (!initialSent) return;

  const config = {};
  for (const key of new Set([...Object.keys(previous.config), ...Object.keys(update.config)])) {
    if (JSON.stringify(previous.config[key]) !== JSON.stringify(update.config[key])) {
      config[key] = update.config[key];
    }
  }
  if (Object.keys(config).length > 0) pageChannel.postMessage({ type: 'change', config });
};

window.addEventListener('message', async (event) => {
  if (event.source !== window) return;
  if (event.data?.type !== 'init' || !event.data.channelName) return;
  if (pageChannel) return;
  pageChannel = new BroadcastChannel(event.data.channelName);
  pageChannel.addEventListener('message', ({ data: changes }) => {
    invoke('cpft_page_store', { changes }).catch(report('a change made on the page was not saved'));
  });
  try {
    window.__cpftReceive(await invoke('cpft_page_config'));
  } catch (error) {
    report('could not read the config')(error);
  }
  initialSent = true;
  latest ??= { revision: 0, config: { enabled: false, settings: {} } };
  pageChannel.postMessage({ type: 'initial', config: latest.config });
});
