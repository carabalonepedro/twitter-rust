# The X page may write only known Control Panel keys

The page script runs inside x.com, so anything x.com runs can call what we expose to it. The X page can therefore read the Control Panel config and save only the keys the page script writes today (`page_may_set` and `page_may_store` in `src/control_panel/mod.rs`). It gets no other command, not even Tauri's core ones.

We considered letting it write any key, which would survive Control Panel upgrades untouched but let the site change every setting, and letting it write nothing, which loses muted quotes and the custom theme on reload.

When upgrading the Control Panel, check whether `script.js` stores a new key. If it does and the list isn't updated, that key won't be saved.
