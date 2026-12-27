# X never loads outside WARP

The window opens before the tunnel works. Until then it shows a local "connecting" page with the last error, and the WARP route retries by itself. We don't fall back to the normal network: someone who opens this app expects X to go through WARP, and a silent fallback would break that without them noticing.

The proxy is therefore always in place, and requests made while the tunnel is down wait for it and then fail. Registering the WARP identity and looking for updates do use the normal network; neither talks to X.

Outside links open in the default browser, on the normal network. X wraps them in `t.co`, so the app asks `t.co` for the destination through WARP and gives the browser only that. If `t.co` doesn't answer, the browser gets the `t.co` address itself: it is a redirector, not X, and a click that does nothing would be worse.
