# <img src="assets/icon.png" alt="" width="44" height="44" align="middle"> DockLyrics

Follow the current and next lines of a song **beside Search in the rustyfiles Dock**. Hover over the lyrics to pause, resume or change tracks. Move the pointer away to see the full lines again.

![Spotify playback in the Dock showing hover controls, pause, resume, previous and next](docs/dock-playback.gif)

**Requires Windows x64 and a compatible Dock.** The [personal fork](https://github.com/vicode360/rustyfiles/tree/personal/docklyrics) includes the integration from [PR #4299](https://github.com/gelenmedya/rustyfiles/pull/4299). The official rustyfiles 1.3.1 release cannot display lyrics.

## Install

1. In rustyfiles, enable the bottom Dock on your primary display.
2. Go to **Settings → Add-ons → DockLyrics**. Choose **Install** and then **Open**.
3. Enable **Show lyrics** and play a song in a supported player such as Spotify, Apple Music or YouTube Music. Browser sessions need album metadata.

If Settings says **Waiting for the Dock**, check that the Dock is running and your build supports DockLyrics. Install through Add-ons so the Dock can find the program.

<details>
<summary>Testing the upstream PR with a local catalog</summary>

Build the PR branch and set `RUSTYFILES_ADDONS_MANIFEST` to the full path of its `addons.json` before starting rustyfiles. The personal branch already uses its own catalog.

</details>

## Opening Start

When Start expands from the Dock, Search slides across the lyrics. Close Start and the lines return in the same place. The recording plays at one-third speed.

<img src="docs/start-transition.gif" width="360" alt="Start expands from the left island as Search pushes the lyrics out, then closes and restores them">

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
