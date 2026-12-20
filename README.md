# DockLyrics

DockLyrics puts synchronized lyrics **inside the left island of the rustyfiles Dock**, next to Search. The island expands to fit the current and next lines. It returns to its usual width when you switch lyrics off, quit the add-on or stop the media session.

![DockLyrics inside the left island](docs/lyrics.png)

## Install

DockLyrics 0.3 requires a Windows x64 build of rustyfiles with the [left-island integration in PR #4299](https://github.com/gelenmedya/rustyfiles/pull/4299). Older builds do not understand the add-on's messages. On those builds the add-on waits for a compatible Dock.

1. In rustyfiles, enable the bottom Dock on your primary display.
2. Go to **Settings → Add-ons → DockLyrics**. Choose **Install** and then **Open**.
3. Enable **Show lyrics** and play a song in a supported player such as Spotify, Apple Music or YouTube Music. Browser sessions need album metadata.

To try the change before it reaches the main catalog, use the rustyfiles build and `addons.json` from the PR. Set `RUSTYFILES_ADDONS_MANIFEST` to the full path of that file before starting rustyfiles. Install through Add-ons so the Dock can find the installed program.

## Controls

- Hover over the lines to reveal previous, play/pause and next. Click the text to toggle playback, middle-click to skip, or right-click to open DockLyrics.
- In **Lyrics timing**, choose **−** to show lines earlier or **+** to show them later, in 0.25 second steps up to five seconds in either direction. Click the time to reset it.
- **Show lyrics** controls the space inside the island and the media listener. The lines also make room for Start while it is open.
- Closing Settings keeps DockLyrics running. Choose **Quit DockLyrics** to exit. **Start with Windows** is optional.

## How it works

DockLyrics reads Windows media sessions. It sends the title, artist and available duration to [LRCLIB](https://lrclib.net) for timed lyrics. It keeps up to 20 results in memory and falls back to the title and artist when timing or lyrics are unavailable.

The add-on runs as a separate program. It sends the two lines, a small cover image and playback state over the existing local Dock pipe. Rustyfiles draws them as part of the left island and sends playback commands back to the add-on. No extra Dock window is created. The Dock removes stale lyrics if the add-on stops responding.

## Build on Windows

```powershell
cargo test --locked
cargo build --release --locked
```

The x64 release ZIP contains `docklyrics.exe` and `LICENSE` at its root.

## License

MIT
