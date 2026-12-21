# X never loads outside WARP

The window opens before the tunnel works. Until then it shows a local "connecting" page with the last error, and the WARP route retries by itself. We don't fall back to the normal network: someone who opens this app expects X to go through WARP, and a silent fallback would break that without them noticing.

The proxy is therefore always in place, and requests made while the tunnel is down wait for it and then fail. Registering the WARP identity and looking for updates do use the normal network; neither talks to X.
