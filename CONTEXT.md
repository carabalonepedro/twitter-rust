# Twitter WARP

A desktop window for X whose traffic goes through Cloudflare WARP without touching the rest of the system, with Control Panel for Twitter built in.

## Language

### Getting to X

**WARP route**:
The way from the app's windows to the internet: the local proxy, the WARP identity and the tunnel, kept working as one. It is either connecting or ready.
_Avoid_: VPN, connection

**WARP identity**:
The keys and addresses Cloudflare gave this installation when it registered.
_Avoid_: Config, account, profile

**Endpoint**:
One address and port where WARP answers. There are several, and any of them will do.
_Avoid_: Server, peer

**Link**:
The WireGuard conversation with one endpoint.
_Avoid_: Session, connection

**Tunnel**:
The network that runs inside the link: DNS lookups and flows. It outlives a link, moving to another endpoint when one stalls.
_Avoid_: VPN, WARP connection

**Flow**:
One TCP connection carried by the tunnel.
_Avoid_: Stream, socket

**Stalled**:
Said of a link whose endpoint no longer answers handshakes. Silence alone is not a stall.
_Avoid_: Idle, quiet

### Links

**Outside link**:
A link on X to any other site. It opens in the default browser, never in the app.
_Avoid_: External URL

**Handed-over link**:
An X address another program passes to the app as an argument. The running X page shows it, once the WARP route is ready.
_Avoid_: Deep link

### Control Panel

**Control Panel**:
The bundled Control Panel for Twitter, which changes how X looks and works.
_Avoid_: CPFT (except in file and command names), extension

**Control Panel config**:
The user's choices for the Control Panel. There is one, owned by the app; windows hold copies.
_Avoid_: Settings, storage

**X page**:
The window showing x.com. Its content is remote and not trusted.
_Avoid_: Main window, webview

**Page bridge**:
What lets the page script on the X page read the config and save the few keys it may write.

**Options window**:
The Control Panel's own settings page. It ships with the app and is trusted.
_Avoid_: Settings window

## Relationships

- The **WARP route** has one **WARP identity** and one **tunnel**
- The **tunnel** uses one **link** at a time and carries many **flows**
- The **X page** and the **options window** each hold a copy of the one **Control Panel config**

## Example dialogue

> **Dev:** "Nothing arrived from the **endpoint** for a minute. Is the **link** **stalled**?"
> **Domain expert:** "Not necessarily. If you sent nothing, or only reset a **flow**, WARP has nothing to say. It is **stalled** when handshakes go unanswered."
> **Dev:** "And then the **WARP route** starts over?"
> **Domain expert:** "No, the **tunnel** moves to a **link** with another **endpoint**. The **identity** stays the same."

## Flagged ambiguities

- "Config" meant both the **WARP identity** and the **Control Panel config**. The file on disk is still called `warp_config.json`, so that installations keep their identity.
