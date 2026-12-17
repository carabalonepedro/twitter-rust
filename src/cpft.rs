use directories::ProjectDirs;
use serde_json::{Map, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::{AppHandle, Manager, State};

const CPFT_PAGE_SCRIPT: &str = include_str!("../dist/cpft/script.js");

pub struct CpftState {
    pub data: Mutex<Map<String, Value>>,
    path: PathBuf,
}

impl CpftState {
    pub fn load() -> Self {
        let path = config_path();
        let mut map = if path.exists() {
            fs::read_to_string(&path)
                .ok()
                .and_then(|s| serde_json::from_str::<Map<String, Value>>(&s).ok())
                .unwrap_or_default()
        } else {
            Map::new()
        };

        if !map.contains_key("enabled") {
            map.insert("enabled".to_string(), Value::Bool(false));
        }
        if !map.contains_key("settings") {
            map.insert("settings".to_string(), Value::Object(Map::new()));
        }

        Self {
            data: Mutex::new(map),
            path,
        }
    }

    fn save_locked(&self, map: &Map<String, Value>) {
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(map) {
            let _ = fs::write(&self.path, json);
        }
    }

    pub fn snapshot(&self) -> Value {
        let map = self.data.lock().unwrap();
        Value::Object(map.clone())
    }

    pub fn toggle_enabled(&self, app: &AppHandle) -> bool {
        let (next, snapshot) = {
            let mut map = self.data.lock().unwrap();
            let current = map
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let next = !current;
            map.insert("enabled".to_string(), Value::Bool(next));
            self.save_locked(&map);
            (next, Value::Object(map.clone()))
        };
        push_config_to_main_window(app, &snapshot);
        next
    }
}

fn config_path() -> PathBuf {
    if let Some(proj) = ProjectDirs::from("dev", "pedro", "twitter-rust") {
        let dir = proj.config_dir();
        let _ = fs::create_dir_all(dir);
        return dir.join("cpft_config.json");
    }
    PathBuf::from("cpft_config.json")
}

fn page_script_config(full: &Value) -> Value {
    let allowed = [
        "debug",
        "debugLogGetElementStats",
        "debugLogTimelineStats",
        "enabled",
        "settings",
    ];
    let mut out = Map::new();
    if let Some(obj) = full.as_object() {
        for k in allowed {
            if let Some(v) = obj.get(k) {
                out.insert(k.to_string(), v.clone());
            }
        }
    }
    Value::Object(out)
}

pub fn push_config_to_main_window(app: &AppHandle, full_config: &Value) {
    if let Some(win) = app.get_webview_window("main") {
        let filtered = page_script_config(full_config);
        if let Ok(json) = serde_json::to_string(&filtered) {
            let js = format!("window.__cpftPushUpdate && window.__cpftPushUpdate({});", json);
            let _ = win.eval(&js);
        }
    }
}

pub fn build_init_script(initial_config: &Value) -> String {
    let filtered = page_script_config(initial_config);
    let json = serde_json::to_string(&filtered).unwrap_or_else(|_| r#"{"enabled":false,"settings":{}}"#.to_string());

    format!(
        r#"(function() {{
  const host = window.location.hostname || '';
  if (!/(^|\.)(x|twitter)\.com$/i.test(host)) return;
  if (window.__cpftBootstrapped) return;
  window.__cpftBootstrapped = true;

  // Ctrl+, shortcut to open Control Panel for Twitter settings without a top menu bar
  window.addEventListener('keydown', function(e) {{
    if ((e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey && e.key === ',') {{
      e.preventDefault();
      if (window.__TAURI_INTERNALS__ && typeof window.__TAURI_INTERNALS__.invoke === 'function') {{
        window.__TAURI_INTERNALS__.invoke('cpft_open_options').catch(function() {{}});
      }}
    }}
  }}, true);

  let currentConfig = {json};
  let channel = null;

  window.__cpftPushUpdate = function(newConfig) {{
    currentConfig = Object.assign({{}}, currentConfig, newConfig);
    if (channel) {{
      channel.postMessage({{ type: 'change', config: newConfig }});
    }}
  }};

  window.addEventListener('message', function(event) {{
    if (event.source !== window) return;
    if (!event.data || event.data.type !== 'init' || !event.data.channelName) return;
    if (channel) return;
    channel = new BroadcastChannel(event.data.channelName);
    channel.postMessage({{ type: 'initial', config: currentConfig }});
  }});

  {script}
}})();"#,
        json = json,
        script = CPFT_PAGE_SCRIPT
    )
}

#[tauri::command]
pub fn cpft_storage_get(state: State<'_, CpftState>) -> Value {
    state.snapshot()
}

#[tauri::command]
pub fn cpft_storage_set(
    app: AppHandle,
    state: State<'_, CpftState>,
    items: Map<String, Value>,
) -> Value {
    let snapshot = {
        let mut map = state.data.lock().unwrap();
        for (k, v) in items {
            map.insert(k, v);
        }
        state.save_locked(&map);
        Value::Object(map.clone())
    };
    push_config_to_main_window(&app, &snapshot);
    snapshot
}

#[tauri::command]
pub fn cpft_storage_remove(
    app: AppHandle,
    state: State<'_, CpftState>,
    keys: Vec<String>,
) -> Value {
    let snapshot = {
        let mut map = state.data.lock().unwrap();
        for k in keys {
            map.remove(&k);
        }
        state.save_locked(&map);
        Value::Object(map.clone())
    };
    push_config_to_main_window(&app, &snapshot);
    snapshot
}
