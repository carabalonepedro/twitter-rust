//! The Control Panel config: the single owner of what is stored, how changes
//! merge, what the X page may see and write, and who hears about a change.
//!
//! The tray, the options window and the X page all go through [`Change`]. The
//! JavaScript next to this file only translates between Control Panel for
//! Twitter's extension calls and the commands below.

use crate::{app_files, windows};
use serde::Serialize;
use serde_json::{Map, Value};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};
use tauri::{AppHandle, Manager, State};
use tracing::error;

const PAGE_BRIDGE: &str = include_str!("page_bridge.js");
const OPTIONS_SHIM: &str = include_str!("options_shim.js");
const PAGE_SCRIPT: &str = include_str!("../../dist/cpft/script.js");

/// Keys the page script reads. Mirrors `PAGE_SCRIPT_CONFIG_KEYS` in
/// `dist/cpft/content.js`; review it when updating Control Panel for Twitter.
const PAGE_KEYS: [&str; 5] = [
    "debug",
    "debugLogGetElementStats",
    "debugLogTimelineStats",
    "enabled",
    "settings",
];

pub enum Change {
    /// Replace whole top-level entries.
    Items(Map<String, Value>),
    /// Change user settings, or replace all of them.
    Settings {
        changes: Map<String, Value>,
        replace: bool,
    },
    Remove(Vec<String>),
    /// What the page asks for. Anything it isn't allowed to write is dropped.
    FromPage(Map<String, Value>),
    ToggleEnabled,
}

/// A config and its position in the sequence of changes. Windows are notified
/// asynchronously, so receivers ignore anything older than what they have.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Versioned {
    revision: u64,
    config: Value,
}

struct Config {
    revision: u64,
    /// `enabled` is always a boolean and `settings` is always an object.
    entries: Map<String, Value>,
}

pub struct ControlPanel {
    path: PathBuf,
    config: Mutex<Config>,
}

impl ControlPanel {
    pub fn open(path: PathBuf) -> Self {
        let mut entries = app_files::read_json(&path).unwrap_or_default();
        fill_required(&mut entries);
        Self {
            path,
            config: Mutex::new(Config {
                revision: 1,
                entries,
            }),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.lock().entries["enabled"] == Value::Bool(true)
    }

    /// Applies a change, stores it and tells every window about it.
    pub fn change(&self, app: &AppHandle, change: Change) -> Versioned {
        if self.apply(change) {
            notify(app, windows::X, &self.for_page());
            notify(app, windows::OPTIONS, &self.for_options());
        }
        self.for_options()
    }

    /// Returns whether anything changed.
    fn apply(&self, change: Change) -> bool {
        let mut config = self.lock();
        let before = config.entries.clone();
        merge(&mut config.entries, change);
        fill_required(&mut config.entries);
        if config.entries == before {
            return false;
        }
        config.revision += 1;
        if let Err(e) = app_files::write_json(&self.path, &config.entries) {
            error!("Control Panel config was not saved: {:#}", e);
        }
        true
    }

    fn for_options(&self) -> Versioned {
        let config = self.lock();
        Versioned {
            revision: config.revision,
            config: Value::Object(config.entries.clone()),
        }
    }

    fn for_page(&self) -> Versioned {
        let config = self.lock();
        let visible = PAGE_KEYS
            .iter()
            .filter_map(|key| Some((key.to_string(), config.entries.get(*key)?.clone())))
            .collect();
        Versioned {
            revision: config.revision,
            config: Value::Object(visible),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Config> {
        self.config.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn fill_required(entries: &mut Map<String, Value>) {
    if !entries.get("enabled").is_some_and(Value::is_boolean) {
        entries.insert("enabled".into(), Value::Bool(false));
    }
    if !entries.get("settings").is_some_and(Value::is_object) {
        entries.insert("settings".into(), Value::Object(Map::new()));
    }
}

fn merge(entries: &mut Map<String, Value>, change: Change) {
    match change {
        Change::Items(items) => entries.extend(items),
        Change::Settings { changes, replace } => {
            if replace {
                entries.insert("settings".into(), Value::Object(changes));
            } else if let Some(Value::Object(settings)) = entries.get_mut("settings") {
                settings.extend(changes);
            }
        }
        Change::Remove(keys) => {
            for key in keys {
                entries.remove(&key);
            }
        }
        Change::FromPage(mut requested) => {
            if let Some(Value::Object(changes)) = requested.remove("settings") {
                let changes = changes
                    .into_iter()
                    .filter(|(key, value)| page_may_set(key, value))
                    .collect();
                merge(
                    entries,
                    Change::Settings {
                        changes,
                        replace: false,
                    },
                );
            }
            entries.extend(
                requested
                    .into_iter()
                    .filter(|(key, value)| page_may_store(key, value)),
            );
        }
        Change::ToggleEnabled => {
            let enabled = entries.get("enabled") == Some(&Value::Bool(true));
            entries.insert("enabled".into(), Value::Bool(!enabled));
        }
    }
}

// Any script running on x.com can send these, so the lists hold only what the
// page script writes today. See docs/adr/0001.

fn page_may_set(key: &str, value: &Value) -> bool {
    match key {
        "mutedQuotes" | "hideQuotesFrom" => value.is_array(),
        "hideListRetweets" => value.is_boolean(),
        "customTheme" => value.is_string(),
        _ => false,
    }
}

fn page_may_store(key: &str, value: &Value) -> bool {
    match key {
        "lastLayout" => value == "desktop" || value == "mobile",
        "lastSiteVersion" => value == "rweb" || value == "xweb",
        _ => false,
    }
}

fn notify(app: &AppHandle, window: &str, update: &Versioned) {
    let Some(window) = app.get_webview_window(window) else {
        return;
    };
    match serde_json::to_string(update) {
        Ok(json) => {
            let _ = window.eval(format!(
                "window.__cpftReceive && window.__cpftReceive({json});"
            ));
        }
        Err(e) => error!("Control Panel update was not sent: {}", e),
    }
}

/// Runs on every document the X window loads. It carries no config, so a
/// reload can't bring back an old one: the bridge asks for the current one.
pub fn page_init_script() -> String {
    format!("(function () {{\n{PAGE_BRIDGE}\n{PAGE_SCRIPT}\n}})();")
}

/// Gives the options page the extension calls it expects.
pub fn options_init_script() -> &'static str {
    OPTIONS_SHIM
}

#[tauri::command]
pub fn cpft_storage_get(panel: State<'_, ControlPanel>) -> Versioned {
    panel.for_options()
}

#[tauri::command]
pub fn cpft_storage_set(
    app: AppHandle,
    panel: State<'_, ControlPanel>,
    items: Map<String, Value>,
) -> Versioned {
    panel.change(&app, Change::Items(items))
}

#[tauri::command]
pub fn cpft_storage_remove(
    app: AppHandle,
    panel: State<'_, ControlPanel>,
    keys: Vec<String>,
) -> Versioned {
    panel.change(&app, Change::Remove(keys))
}

#[tauri::command]
pub fn cpft_settings_set(
    app: AppHandle,
    panel: State<'_, ControlPanel>,
    changes: Map<String, Value>,
    replace: bool,
) -> Versioned {
    panel.change(&app, Change::Settings { changes, replace })
}

#[tauri::command]
pub fn cpft_page_config(panel: State<'_, ControlPanel>) -> Versioned {
    panel.for_page()
}

#[tauri::command]
pub fn cpft_page_store(
    app: AppHandle,
    panel: State<'_, ControlPanel>,
    changes: Map<String, Value>,
) {
    panel.change(&app, Change::FromPage(changes));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_files::testing::TempDir;
    use serde_json::json;

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn open(dir: &TempDir) -> ControlPanel {
        ControlPanel::open(dir.path().join("cpft_config.json"))
    }

    #[test]
    fn starts_disabled_with_empty_settings() {
        let dir = TempDir::new();
        assert_eq!(
            open(&dir).for_options().config,
            json!({"enabled": false, "settings": {}})
        );
    }

    #[test]
    fn changes_survive_a_restart() {
        let dir = TempDir::new();
        let panel = open(&dir);
        assert!(panel.apply(Change::ToggleEnabled));
        assert!(panel.apply(Change::Settings {
            changes: object(json!({"hideGrok": false})),
            replace: false,
        }));
        assert_eq!(
            open(&dir).for_options().config,
            json!({"enabled": true, "settings": {"hideGrok": false}})
        );
    }

    #[test]
    fn settings_merge_unless_replaced() {
        let dir = TempDir::new();
        let panel = open(&dir);
        for (changes, replace, expected) in [
            (json!({"a": 1}), false, json!({"a": 1})),
            (json!({"b": 2}), false, json!({"a": 1, "b": 2})),
            (json!({"c": 3}), true, json!({"c": 3})),
        ] {
            panel.apply(Change::Settings {
                changes: object(changes),
                replace,
            });
            assert_eq!(panel.for_options().config["settings"], expected);
        }
    }

    #[test]
    fn the_page_writes_only_what_it_is_allowed_to() {
        let dir = TempDir::new();
        let panel = open(&dir);
        panel.apply(Change::FromPage(object(json!({
            "enabled": true,
            "lastLayout": "mobile",
            "lastSiteVersion": "<script>",
            "settings": {
                "mutedQuotes": [{"user": "a"}],
                "hideListRetweets": "yes",
                "customCss": "* { display: none }",
            },
        }))));
        assert_eq!(
            panel.for_options().config,
            json!({
                "enabled": false,
                "lastLayout": "mobile",
                "settings": {"mutedQuotes": [{"user": "a"}]},
            })
        );
    }

    #[test]
    fn the_page_does_not_see_internal_entries() {
        let dir = TempDir::new();
        let panel = open(&dir);
        panel.apply(Change::Items(object(json!({"token": "x", "debug": true}))));
        assert_eq!(
            panel.for_page().config,
            json!({"debug": true, "enabled": false, "settings": {}})
        );
    }

    #[test]
    fn removing_a_required_entry_restores_its_default() {
        let dir = TempDir::new();
        let panel = open(&dir);
        panel.apply(Change::ToggleEnabled);
        panel.apply(Change::Remove(vec!["enabled".into(), "settings".into()]));
        assert!(!panel.is_enabled());
        assert_eq!(panel.for_options().config["settings"], json!({}));
    }

    #[test]
    fn only_real_changes_advance_the_revision() {
        let dir = TempDir::new();
        let panel = open(&dir);
        let before = panel.for_options().revision;
        assert!(!panel.apply(Change::Items(object(json!({"enabled": false})))));
        assert_eq!(panel.for_options().revision, before);
        assert!(panel.apply(Change::ToggleEnabled));
        assert_eq!(panel.for_options().revision, before + 1);
    }
}
