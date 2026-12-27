# Twitter / X WARP Launcher (`twitter-rust`)

> **Disclaimer:** This is an independent, unofficial open-source desktop wrapper. It is not affiliated with, endorsed by, or associated with X Corp., Cloudflare, Inc., or the Control Panel for Twitter project. All trademarks belong to their respective owners.

Desktop launcher for X (`https://x.com`) built with **Rust + Tauri v2**, routing **only** this app window through a **userspace Cloudflare WARP WireGuard tunnel** (`boringtun` + `smoltcp`) — with **zero changes to Windows network adapters, routing tables, DNS, or corporate VPNs (e.g. Tailscale)**.

## Features
- **Userspace WireGuard (`boringtun` + `smoltcp`):** no virtual NIC, no admin privileges required, zero impact on the rest of your system.
- **Automatic WARP registration & endpoint failover:** registers a free local WARP key on first launch (stored locally in `%APPDATA%`) and automatically fails over across official Cloudflare WARP endpoints/ports (`2408`, `4500`, `500`, `1701`).
- **Opens without a network:** the window shows that it is connecting, retries by itself, and goes to X when WARP answers. X never loads outside the tunnel.
- **Internal DNS over tunnel:** resolves DNS via `1.1.1.1:53` / `1.0.0.1:53` inside the WireGuard tunnel, bypassing ISP DNS/SNI/routing issues.
- **Embedded Control Panel for Twitter (v4.99.9):** disabled by default; press **`Ctrl+,`** (or right-click the tray icon -> **Control Panel**) to open the full settings UI and customize X live.
- **Updates from the tray:** the download is checked against the release's SHA-256 before it replaces the app.
- **Links in the right place:** outside links open in your default browser, with X's `t.co` redirects resolved inside the tunnel.
- **Opens links from other apps:** `twitter-rust.exe <x.com address>` shows it in the running window. The app lists itself in the user's Windows *App Paths*, which is how WhatsApp Lite finds it.
- **Clean window:** no top menu bar, system tray icon, standalone Windows `.exe`.

## Download
Download the standalone `twitter-rust.exe` from the **Releases** page (Windows 10/11 with WebView2).

## Build from source
```powershell
# Self-test WARP tunnel & x.com connectivity via CLI
cargo run -- --test-warp

# Run in dev mode
cargo run

# Run the tests (no network needed)
cargo test
node --test tests/js/*.test.mjs

# Build optimized standalone executable
cargo build --release
```

The project's vocabulary is in [CONTEXT.md](CONTEXT.md) and its main decisions in [docs/adr](docs/adr).

## License & Credits
- Licensed under the [MIT License](LICENSE).
- Bundles [Control Panel for Twitter](https://github.com/insin/control-panel-for-twitter) (MIT License) — see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
