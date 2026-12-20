# DockLyrics

DockLyrics shows the current and next lines of a song on the [rustyfiles](https://github.com/gelenmedya/rustyfiles) Dock for Windows. It reads playback information from Windows media sessions (SMTC) and looks up synchronized lyrics on [LRCLIB](https://lrclib.net).

![Current and next lines](docs/lyrics.png) ![Playback controls on hover](docs/controls.png)

## Using DockLyrics

Open **DockLyrics** from the rustyfiles Add-ons page if available, or run `docklyrics.exe` directly. Closing Settings keeps the add-on running. Use **Quit DockLyrics** to exit, or launch with `--background` to skip Settings.

- **Placement** — The island prefers the gap on the left of the primary monitor's bottom Dock. If the player fills that gap, it tries the space between the middle and right islands. It hides when neither gap fits, while a Dock panel is open, or when the Dock is hidden.
- **Controls** — Hover for Previous, Play/Pause and Next. Click the island to toggle playback, middle-click to skip, or right-click to open Settings.
- **Timing** — In Settings, use **−** to show lines earlier or **+** to show them later, in 0.25 second steps up to 5 seconds either way. Click the time to reset. The adjustment applies to all songs and is saved in `%APPDATA%\docklyrics\config.json`.
- **Appearance** — The island follows the Dock's height, corners, theme and opaque or HyperGlass backdrop. Both lines scroll when the rendered text exceeds the available width.

DockLyrics runs in its own process. If a custom rustyfiles build has built-in lyrics enabled (`dock_lyrics = true`), the add-on waits in standby to avoid showing a second copy. Turning off built-in lyrics lets the add-on take over.

![DockLyrics settings with a sample track](docs/settings.png)

## Playback and privacy

DockLyrics follows supported players such as Spotify, Apple Music, YouTube Music, Tidal and Deezer. Browser sessions need album metadata. When lyrics or playback timing are unavailable, the island shows the title and artist.

Lookups send the song title, artist and available duration to LRCLIB. Results for the last 20 tracks are kept in memory until you quit. Skip events are debounced before lookup. With Settings closed and no track, the add-on stops polling the Dock. While a track is paused it still checks Dock visibility, but stops the lyric timer and scrolling.

## Building on Windows

```powershell
cargo test --locked
cargo build --release --locked
```

The executable is written to `target\release\docklyrics.exe`.

## License

MIT
