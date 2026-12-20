# DockLyrics

Synchronized music lyrics island for the [rustyfiles](https://github.com/gelenmedya/rustyfiles) Dock on Windows.

Built with Rust, `gpui-kit`, and `rf-glass` (HyperGlass), so it matches your rustyfiles Dock's glass backdrop, corner roundness, adaptive light/dark tone, and size automatically.

## Features

- **Real-time synchronized lyrics** via Windows SMTC + [LRCLIB](https://lrclib.net) (no API key required).
- **Music-only filtering:** follows Spotify, Apple Music, YouTube Music (desktop/PWA and web tabs with album metadata), Tidal, Deezer, and dedicated music players — ignoring regular YouTube videos, Twitch, VLC, or chat apps.
- **Fluid animations:** 300 ms cubic ease-out slide+fade line transitions, smooth horizontal marquee scrolling for long verses (never cuts off with `...`), and 60 fps hover-expanded media controls (Previous, Play/Pause, Next).
- **Smart Dock integration:** sits right beside the Dock's left island, hides automatically when the Start panel opens or when the Dock hides for full-screen apps, and uses 0% CPU while paused or idle.

## Usage

Install **DockLyrics** from the **Add-ons** page in rustyfiles and click **Open** to launch it and configure settings (enable/disable, Start with Windows, or right-click the lyrics island on the Dock anytime to reopen Settings).

## Building

```powershell
cargo build --release
```

## License

MIT
