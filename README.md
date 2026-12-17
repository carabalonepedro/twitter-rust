# Twitter WARP (`twitter-rust`)

Launcher desktop em **Rust + Tauri v2** para abrir o Twitter/X (`https://x.com`) roteado exclusivamente através de um túnel **Cloudflare WARP em userspace** (`boringtun` + `smoltcp`).

## Como funciona
- **Zero impacto na rede do Windows:** não cria adaptador virtual, não altera rotas nem DNS do sistema e não pede privilégio de Administrador. Ideal para usar sem interferir em sistemas/VPNs de trabalho.
- **Auto-registro WARP:** na primeira execução, registra automaticamente uma chave gratuita na API da Cloudflare WARP e salva localmente em `%APPDATA%\pedro\twitter-rust\config\warp_config.json`.
- **DNS interno:** resolve DNS via `1.1.1.1:53` por dentro do túnel WireGuard, ignorando bloqueios de DNS/SNI/rota da provedora.
- **Proxy isolado:** sobe um proxy HTTP CONNECT em `127.0.0.1:<porta-livre>` usado apenas pela janela WebView2 do app.

## Download
Baixe o executável standalone `twitter-rust.exe` na aba **Releases** deste repositório — não precisa instalar nada, basta executar em qualquer Windows 10/11.

## Build local
```powershell
# Testar túnel WARP via CLI
cargo run -- --test-warp

# Rodar em modo dev
cargo run

# Compilar executável release
cargo build --release
```
