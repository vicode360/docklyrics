//! LRCLIB synchronized lyrics fetcher (WinHTTP) and LRC timestamp parser.

use std::time::Duration;

use serde::Deserialize;

pub const TIMEOUT_MS: u32 = 8_000;
const MAX_BODY: usize = 256 * 1024;
const LRCLIB_GET: &str = "https://lrclib.net/api/get";
const LRCLIB_SEARCH: &str = "https://lrclib.net/api/search";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LyricLine {
    pub time_ms: u64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackLyrics {
    pub lines: Vec<LyricLine>,
    pub instrumental: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActiveLyrics<'a> {
    pub current: &'a str,
    pub next: Option<&'a str>,
    pub start_ms: u64,
    pub end_ms: Option<u64>,
}

impl TrackLyrics {
    pub fn at(&self, position_ms: u64, delay_ms: i64) -> Option<ActiveLyrics<'_>> {
        if self.lines.is_empty() {
            return None;
        }
        let time = |line: &LyricLine| line.time_ms.saturating_add_signed(delay_ms);
        let idx = self.lines.partition_point(|l| time(l) <= position_ms);
        let current = idx.checked_sub(1).map(|i| &self.lines[i]);
        Some(ActiveLyrics {
            current: current.map_or("", |l| l.text.as_str()),
            next: self.lines[idx..].iter().find(|l| !l.text.is_empty()).map(|l| l.text.as_str()),
            start_ms: current.map_or(0, time),
            end_ms: self.lines.get(idx).map(time),
        })
    }
}
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn split_https(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("https://")?;
    Some(rest.split_once('/').map_or((rest, "/"), |(h, p)| (h, &rest[h.len()..][..p.len() + 1])))
}

struct WinHttpHandle(*mut std::ffi::c_void);
impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = windows::Win32::Networking::WinHttp::WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn nonnull(h: *mut std::ffi::c_void, what: &str) -> anyhow::Result<WinHttpHandle> {
    if h.is_null() {
        anyhow::bail!("{what}: {}", windows::core::Error::from_thread());
    }
    Ok(WinHttpHandle(h))
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn http_get(url: &str, timeout_ms: u32) -> anyhow::Result<String> {
    use windows::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER,
        WINHTTP_QUERY_STATUS_CODE, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders,
        WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    };
    use windows::core::{PCWSTR, w};

    let (host, path) = split_https(url).ok_or_else(|| anyhow::anyhow!("not an https URL: {url}"))?;
    let (host_w, path_w) = (wide_null(host), wide_null(path));
    let started = std::time::Instant::now();
    unsafe {
        let agent = wide_null(concat!("docklyrics/", env!("CARGO_PKG_VERSION"), " (https://github.com/vicode360/docklyrics)"));
        let agent = PCWSTR(agent.as_ptr());
        let mut session = WinHttpOpen(agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0);
        if session.is_null() {
            session = WinHttpOpen(agent, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, PCWSTR::null(), PCWSTR::null(), 0);
        }
        let session = nonnull(session, "WinHttpOpen")?;
        let t = timeout_ms.min(i32::MAX as u32) as i32;
        WinHttpSetTimeouts(session.0, t, t, t, t)?;
        let conn = nonnull(WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), 443, 0), "WinHttpConnect")?;
        let req = nonnull(
            WinHttpOpenRequest(conn.0, w!("GET"), PCWSTR(path_w.as_ptr()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE),
            "WinHttpOpenRequest",
        )?;
        WinHttpSendRequest(req.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut())?;
        let mut status = 0u32;
        let mut len = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut _),
            &mut len,
            std::ptr::null_mut(),
        )?;
        anyhow::ensure!(status == 200, "{host} answered {status}");
        let mut body = Vec::new();
        let total_limit = Duration::from_millis(timeout_ms as u64 * 3);
        loop {
            anyhow::ensure!(started.elapsed() < total_limit, "{host} answered too slowly");
            let mut avail = 0u32;
            WinHttpQueryDataAvailable(req.0, &mut avail)?;
            if avail == 0 {
                break;
            }
            let at = body.len();
            anyhow::ensure!(at + avail as usize <= MAX_BODY, "response too large");
            body.resize(at + avail as usize, 0);
            let mut got = 0u32;
            WinHttpReadData(req.0, body[at..].as_mut_ptr() as *mut _, avail, &mut got)?;
            body.truncate(at + got as usize);
            if got == 0 {
                break;
            }
        }
        Ok(String::from_utf8(body)?)
    }
}

fn parse_timestamp(tag: &str) -> Option<u64> {
    let (mins_s, rest) = tag.split_once(':')?;
    let mins: u64 = mins_s.parse().ok()?;
    let (secs_s, frac_ms) = match rest.split_once(['.', ':']) {
        Some((s, f)) if !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()) => {
            let ms = match f.len() {
                1 => f.parse::<u64>().ok()? * 100,
                2 => f.parse::<u64>().ok()? * 10,
                _ => f[..3].parse::<u64>().ok()?,
            };
            (s, ms)
        }
        Some(_) => return None,
        None => (rest, 0),
    };
    let secs: u64 = secs_s.parse().ok()?;
    if secs >= 60 {
        return None;
    }
    mins.checked_mul(60_000)?.checked_add(secs * 1_000 + frac_ms)
}

pub fn parse_lrc(raw: &str) -> Vec<LyricLine> {
    let mut offset_ms: i64 = 0;
    let mut entries = Vec::new();
    for mut s in raw.trim_start_matches('\u{feff}').lines().map(str::trim) {
        let mut times = Vec::new();
        while let Some((tag, rest)) = s.strip_prefix('[').and_then(|r| r.split_once(']')) {
            if let Some(ts) = parse_timestamp(tag) {
                times.push(ts);
            } else if let Some((key, value)) = tag.split_once(':')
                && key.trim().eq_ignore_ascii_case("offset")
                && let Ok(off) = value.trim().parse::<i64>()
            {
                offset_ms = off;
            } else if !times.is_empty() {
                // Preserve sung text such as "[Chorus]" after a timestamp.
                break;
            }
            s = rest.trim_start();
        }
        for time_ms in times {
            entries.push(LyricLine { time_ms, text: s.to_owned() });
        }
    }

    for line in &mut entries {
        line.time_ms = line.time_ms.saturating_add_signed(offset_ms.saturating_neg());
    }
    entries.sort_by_key(|line| line.time_ms);
    entries
}
pub fn get_url(title: &str, artist: &str, duration_ms: Option<u64>) -> String {
    let mut url = format!("{LRCLIB_GET}?track_name={}&artist_name={}", percent_encode(title.trim()), percent_encode(artist.trim()));
    if let Some(ms) = duration_ms.filter(|&d| d > 0) {
        url.push_str(&format!("&duration={}", (ms + 500) / 1000));
    }
    url
}

pub fn search_url(title: &str, artist: &str) -> String {
    let (t, a) = (title.trim(), artist.trim());
    if a.is_empty() {
        format!("{LRCLIB_SEARCH}?q={}", percent_encode(t))
    } else {
        format!("{LRCLIB_SEARCH}?track_name={}&artist_name={}", percent_encode(t), percent_encode(a))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrcLibRecord {
    duration: Option<f64>,
    #[serde(default)]
    instrumental: bool,
    synced_lyrics: Option<String>,
}

fn record_to_lyrics(rec: &LrcLibRecord) -> Option<TrackLyrics> {
    if let Some(synced) = rec.synced_lyrics.as_deref().filter(|s| !s.trim().is_empty()) {
        let lines = parse_lrc(synced);
        if lines.iter().any(|line| !line.text.is_empty()) {
            return Some(TrackLyrics { lines, instrumental: false });
        }
    }
    rec.instrumental.then(|| TrackLyrics { lines: Vec::new(), instrumental: true })
}

pub fn parse_get_response(body: &str) -> anyhow::Result<Option<TrackLyrics>> {
    Ok(record_to_lyrics(&serde_json::from_str::<LrcLibRecord>(body)?))
}

pub fn parse_search_response(body: &str, duration_ms: Option<u64>) -> anyhow::Result<Option<TrackLyrics>> {
    let mut list: Vec<LrcLibRecord> = serde_json::from_str(body)?;
    // Rank the metadata first. Usually only one LRC file needs to be parsed.
    if let Some(ms) = duration_ms.filter(|&d| d > 0) {
        let target = ms as f64 / 1000.;
        let distance = |r: &LrcLibRecord| r.duration.map_or(f64::INFINITY, |d| (target - d).abs());
        list.sort_by(|a, b| distance(a).total_cmp(&distance(b)));
    }
    let mut instrumental = None;
    for track in list.iter().filter_map(record_to_lyrics) {
        if !track.instrumental {
            return Ok(Some(track));
        }
        instrumental = Some(track);
    }
    Ok(instrumental)
}

pub fn fetch(title: &str, artist: &str, duration_ms: Option<u64>) -> Option<TrackLyrics> {
    let (title, artist) = (title.trim(), artist.trim());
    if title.is_empty() {
        return None;
    }
    if !artist.is_empty()
        && let Ok(body) = http_get(&get_url(title, artist, duration_ms), TIMEOUT_MS)
        && let Ok(Some(tl)) = parse_get_response(&body)
    {
        return Some(tl);
    }
    http_get(&search_url(title, artist), TIMEOUT_MS).ok().and_then(|b| parse_search_response(&b, duration_ms).ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lrc_and_looks_up_active_lines() {
        let lines = parse_lrc("[offset:500]\n[00:10.00][01:00.00]Chorus\n[00:05.10]Verse\n");
        assert_eq!(lines[0], LyricLine { time_ms: 4_600, text: "Verse".into() });
        assert_eq!(lines[1], LyricLine { time_ms: 9_500, text: "Chorus".into() });
        let tl = TrackLyrics { lines, instrumental: false };
        let intro = tl.at(1_000, 0).unwrap();
        assert_eq!((intro.current, intro.next, intro.end_ms), ("", Some("Verse"), Some(4_600)));
        let verse = tl.at(5_000, 0).unwrap();
        assert_eq!((verse.current, verse.next, verse.start_ms), ("Verse", Some("Chorus"), 4_600));
    }

    #[test]
    fn delay_moves_the_first_and_last_cue_and_preserves_breaks() {
        let lines = parse_lrc("\u{feff}[00:00]One\n[00:01]\n[00:02] [Outro]");
        let tl = TrackLyrics { lines, instrumental: false };
        assert_eq!(tl.at(249, 250).unwrap().current, "");
        assert_eq!(tl.at(250, 250).unwrap().current, "One");
        let gap = tl.at(750, -250).unwrap();
        assert_eq!((gap.current, gap.next, gap.end_ms), ("", Some("[Outro]"), Some(1750)));
        assert_eq!(tl.at(1750, -250).unwrap().end_ms, None);
        assert_eq!(tl.at(0, -250).unwrap().current, "One");
    }

    #[test]
    fn malformed_timestamps_and_extreme_offsets_do_not_wrap() {
        assert!(parse_lrc("[00:61]bad\n[18446744073709551615:00]bad").is_empty());
        assert_eq!(parse_lrc("[00:01]Text\n[offset:2000]")[0].time_ms, 0);
        assert!(parse_lrc("[offset:-9223372036854775808]\n[00:01]Text")[0].time_ms > 1000);
    }

    #[test]
    fn search_skips_invalid_candidates_and_keeps_source_order_on_ties() {
        let json = r#"[
            {"duration": 200, "instrumental": true},
            {"duration": 200, "syncedLyrics": "invalid"},
            {"duration": 200, "syncedLyrics": "[00:02] "},
            {"duration": 201, "syncedLyrics": "[00:01]First"},
            {"duration": 199, "syncedLyrics": "[00:01]Second"}
        ]"#;
        for target in [Some(200_000), None] {
            assert_eq!(parse_search_response(json, target).unwrap().unwrap().lines[0].text, "First");
        }
    }

    #[test]
    fn search_response_picks_closest_duration() {
        let json = r#"[
            {"syncedLyrics": "[00:01.00]Unknown"},
            {"duration": 240.0, "instrumental": false, "syncedLyrics": "[00:01.00]Far"},
            {"duration": 201.0, "instrumental": false, "syncedLyrics": "[00:01.00]Close"}
        ]"#;
        assert_eq!(parse_search_response(json, Some(200_000)).unwrap().unwrap().lines[0].text, "Close");
    }
}
