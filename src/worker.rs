//! Keep playback independent of the renderer. Closing Settings releases GPUI and D3D.
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, mpsc::{self, Sender}};
use std::time::{Duration, Instant};
use rf_win::single_instance;
use crate::{Cue, Request, Status, UserConfig, dock::{Link, INTERVAL}, load_config, save_config};
use crate::playback::{LyricsCache, TrackKey};
use crate::media::{self, Media, MediaSnapshot, Transport};
use crate::lyrics::{self, TrackLyrics};

enum Event {
    Command(String),
    Settings(Request),
    Closed(u32),
    Snapshot(u64, MediaSnapshot),
    Fetched(u64, Option<Arc<TrackLyrics>>),
}

struct Settings {
    child: Child,
    lines: Sender<String>,
    cover: Option<u64>,
}

impl Settings {
    fn launch(tx: Sender<Event>) -> std::io::Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .arg("--settings-ui").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let mut input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let pid = child.id();
        let (lines, rx) = mpsc::channel::<String>();
        // A slow window must never delay a lyric boundary.
        std::thread::spawn(move || {
            for line in rx {
                if writeln!(input, "{line}").is_err() { break; }
            }
        });
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if let Ok(req) = serde_json::from_str(&line) {
                    let _ = tx.send(Event::Settings(req));
                }
            }
            let _ = tx.send(Event::Closed(pid));
        });
        Ok(Self { child, lines, cover: None })
    }
}

struct Worker {
    tx: Sender<Event>,
    cfg: UserConfig,
    dock: Link,
    settings: Option<Settings>,
    media: Option<Media>,
    subscription: u64,
    snap: MediaSnapshot,
    track_key: Option<TrackKey>,
    generation: u64,
    cache: LyricsCache,
    lyrics: Option<Arc<TrackLyrics>>,
    track_started: Instant,
    paused_at: Option<Instant>,
    loading: bool,
    lookup: Option<Instant>,
    cue: Option<Instant>,
    hello: Option<Instant>,
}

pub fn run() {
    let background = std::env::args().skip(1).any(|a| a == "--background" || a == "-b");
    let app = format!("docklyrics-{}", single_instance::session_id());
    let single_instance::Role::Primary(_guard) = single_instance::acquire_app(&app, "settings") else { return };
    let (tx, rx) = mpsc::channel();
    let commands = tx.clone();
    single_instance::serve_app(&app, move |cmd| { let _ = commands.send(Event::Command(cmd)); });
    let cfg = load_config();
    let mut w = Worker {
        tx, hello: cfg.enabled.then(Instant::now), cfg, dock: Link::default(), settings: None,
        media: None, subscription: 0, snap: MediaSnapshot::default(), track_key: None, generation: 0,
        cache: LyricsCache::default(), lyrics: None, track_started: Instant::now(), paused_at: None,
        loading: false, lookup: None, cue: None,
    };
    if !background { w.open(); }
    loop {
        w.tick(Instant::now());
        if w.dock.failed { w.disconnect(); }
        let next = [w.hello, w.lookup, w.cue].into_iter().flatten().min();
        let event = match next {
            Some(at) => match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                Ok(e) => e,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => break,
            },
            None => match rx.recv() { Ok(e) => e, Err(_) => break },
        };
        match event {
            Event::Command(cmd) => w.command(&cmd),
            Event::Closed(id) if w.settings.as_ref().is_some_and(|s| s.child.id() == id) => {
                w.settings = None;
            }
            Event::Settings(Request::Quit) => break,
            Event::Settings(Request::Configure(cfg)) => {
                let changed = cfg.enabled != w.cfg.enabled;
                w.cfg = cfg;
                save_config(&w.cfg);
                if changed {
                    w.hello = w.cfg.enabled.then(Instant::now);
                    if !w.cfg.enabled {
                        if w.dock.connected() { w.dock.send("bye"); }
                        w.disconnect();
                    }
                }
                w.sync_cue();
                w.notify();
            }
            Event::Snapshot(id, snap) if id == w.subscription && w.media.is_some() => snapshot(&mut w, snap),
            Event::Fetched(id, result) if id == w.generation => {
                w.loading = false;
                if let (Some(key), Some(tl)) = (w.track_key.clone(), result) {
                    w.cache.insert(key, tl.clone());
                    w.lyrics = Some(tl);
                }
                w.sync_cue();
                w.notify();
            }
            _ => {}
        }
    }
    if w.dock.connected() { w.dock.send("bye"); }
}

impl Worker {
    fn tick(&mut self, now: Instant) {
        if self.hello.is_some_and(|t| t <= now) {
            self.hello = Some(now + INTERVAL);
            self.dock.send("hello");
            if self.dock.last_ack.is_some_and(|t| now.saturating_duration_since(t) >= INTERVAL * 2) {
                self.disconnect();
            }
        }
        if self.lookup.is_some_and(|t| t <= now) {
            self.lookup = None;
            if let Some(key) = self.track_key.clone() {
                let id = self.generation;
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let result = lyrics::fetch(&key.title, &key.artist, key.duration_ms).map(Arc::new);
                    let _ = tx.send(Event::Fetched(id, result));
                });
            }
        }
        if self.cue.is_some_and(|t| t <= now) { self.sync_cue(); }
    }

    fn sync_cue(&mut self) {
        self.cue = update_cue(self).map(|delay| Instant::now() + delay);
    }

    fn disconnect(&mut self) {
        if self.dock.last_ack.take().is_some() {
            self.dock.clear();
            self.media = None;
            snapshot(self, MediaSnapshot::default());
            self.notify();
        }
    }

    fn command(&mut self, cmd: &str) {
        if cmd == "settings" { return self.open(); }
        if !self.cfg.enabled { return; }
        let transport = match cmd {
            "ready" | "refresh" => {
                let new = self.dock.last_ack.replace(Instant::now()).is_none();
                if new || cmd == "refresh" {
                    self.dock.clear();
                    if new {
                        self.subscription += 1;
                        let id = self.subscription;
                        let tx = self.tx.clone();
                        self.media = Some(media::subscribe_music(move |s| {
                            let _ = tx.send(Event::Snapshot(id, s.clone()));
                        }));
                    }
                    self.sync_cue();
                    self.notify();
                }
                return;
            }
            "uninstalled" => return self.disconnect(),
            "previous" => Transport::Previous,
            "toggle" => Transport::PlayPause,
            "next" => Transport::Next,
            _ => return,
        };
        if let Some(m) = &self.media { m.transport(transport); }
    }

    fn open(&mut self) {
        if let Some(ui) = &mut self.settings
            && matches!(ui.child.try_wait(), Ok(None))
            && ui.lines.send("focus".into()).is_ok() { return; }
        self.settings = Settings::launch(self.tx.clone()).ok();
        self.notify();
    }

    fn notify(&mut self) {
        let Some(ui) = &mut self.settings else { return };
        if !matches!(ui.child.try_wait(), Ok(None)) {
            self.settings = None;
            return;
        }
        let art = self.snap.session.as_ref().and_then(|s| s.artwork.as_deref());
        let cover = art.map(|a| a.id);
        let info = Status {
            connected: self.dock.connected(),
            session: self.snap.session.clone(),
            timed: self.snap.timeline.is_some(),
            loading: self.loading,
            instrumental: self.lyrics.as_ref().map(|l| l.instrumental),
            cover,
            artwork: art.filter(|_| cover != ui.cover).cloned(),
        };
        if let Ok(line) = serde_json::to_string(&info) {
            let _ = ui.lines.send(line);
            ui.cover = cover;
        }
    }
}

fn snapshot(c: &mut Worker, snap: MediaSnapshot) {
    let now = Instant::now();
    let session_changed = c.snap.session != snap.session;
    let session = snap.session.as_ref();
    if !session_changed
        && let (Some(old), Some(new)) = (c.snap.timeline, snap.timeline)
        && old.duration_ms == new.duration_ms
    {
        // Keep the existing clock for tiny timestamp jitter, without accumulating drift.
        let playing = session.is_some_and(|s| s.playing);
        if old.position_at(now, playing).abs_diff(new.position_at(now, playing)) < 25 {
            return;
        }
    }
    let new_key = session.and_then(|s| TrackKey::new(&s.title, &s.artist, snap.timeline.map(|t| t.duration_ms)));
    let track_changed = new_key != c.track_key;
    if track_changed {
        c.generation += 1;
        c.track_key = new_key;
        c.lyrics = c.track_key.as_ref().and_then(|key| c.cache.get(key));
        c.loading = c.lyrics.is_none() && c.track_key.is_some();
        c.lookup = c.loading.then(|| now + Duration::from_millis(180));
        c.track_started = now;
        c.paused_at = None;
    }
    if session.is_some_and(|s| s.playing) {
        if let Some(paused) = c.paused_at.take() {
            c.track_started += now.saturating_duration_since(paused);
        }
    } else {
        c.paused_at.get_or_insert(now);
    }
    let has_timeline_changed = c.snap.timeline.is_some() != snap.timeline.is_some();
    c.snap = snap;
    c.sync_cue();
    if session_changed || track_changed || has_timeline_changed {
        c.notify();
    }
}

fn update_cue(c: &mut Worker) -> Option<Duration> {
    if !c.cfg.enabled || !c.dock.connected() { return None; }
    if c.track_key.is_none() {
        c.dock.hide();
        return None;
    }
    let now = Instant::now();
    let s = c.snap.session.as_ref()?;
    let timeline = c.snap.timeline;
    let pos = timeline.map_or(0, |t| t.position_at(now, s.playing));
    let lyrics = c.lyrics.as_deref().filter(|tl| timeline.is_some() || tl.instrumental);
    let cue = Cue::new(s, lyrics, pos, c.cfg.delay_ms);
    let fallback = c.paused_at.unwrap_or(now).saturating_duration_since(c.track_started).as_millis() as u64;
    let (elapsed, duration) = cue.scroll_clock(timeline, now, s.playing, fallback);
    c.dock.show(s, &cue, elapsed, duration);
    timeline.and_then(|t| cue.next_change(pos, t.duration_ms, s.playing))
}
