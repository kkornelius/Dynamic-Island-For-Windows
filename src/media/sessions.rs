use crate::{
    event::{Bus, Event},
    media::{Artwork, MediaSnapshot, Playback},
    platform::Apartment,
    wait_operation,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, SyncSender},
    },
    thread::{self, JoinHandle},
};
use windows::{
    Foundation::TypedEventHandler,
    Media::Control::*,
    Storage::Streams::*,
    Win32::{Graphics::Imaging::*, System::Com::*, UI::Shell::SHCreateMemStream},
    core::*,
};

pub enum Command {
    Refresh,
    StateChanged,
    Playback(Playback),
    Stop,
}
pub struct MediaWorker {
    pub tx: SyncSender<Command>,
    recover: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    spotify_lyrics: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}
#[derive(Clone)]
struct Updates {
    tx: SyncSender<Command>,
    metadata: Arc<AtomicBool>,
    pending: Arc<AtomicBool>,
}
#[derive(Default)]
struct RecoveryGrace {
    confirmed: Option<(MediaSnapshot, u64)>,
}
impl RecoveryGrace {
    fn confirm(&mut self, snapshot: &MediaSnapshot, now: u64) {
        self.confirmed = snapshot.available.then(|| (snapshot.clone(), now));
    }
    fn interrupted(&self, now: u64) -> MediaSnapshot {
        let Some((previous, at)) = self
            .confirmed
            .as_ref()
            .filter(|(_, at)| now.saturating_sub(*at) <= 2500)
        else {
            return MediaSnapshot::default();
        };
        let mut held = previous.clone();
        held.position_ms = previous.position(now.min(at.saturating_add(2500)));
        held.sampled_at_ms = now;
        held.playback_rate = 0.0;
        held
    }
}
impl Updates {
    fn signal(&self, metadata: bool) {
        if metadata {
            self.metadata.store(true, Ordering::Release);
        }
        if !self.pending.swap(true, Ordering::AcqRel)
            && self.tx.try_send(Command::StateChanged).is_err()
        {
            self.pending.store(false, Ordering::Release);
        }
    }
}
impl MediaWorker {
    pub fn start(bus: Bus, stop: Arc<AtomicBool>) -> Self {
        let (tx, rx) = mpsc::sync_channel(16);
        let updates = Updates {
            tx: tx.clone(),
            metadata: Arc::new(AtomicBool::new(true)),
            pending: Arc::new(AtomicBool::new(false)),
        };
        let recover = Arc::new(AtomicBool::new(false));
        let reconnect = recover.clone();
        let generation = Arc::new(AtomicU64::new(0));
        let connected = generation.clone();
        let spotify_lyrics = Arc::new(AtomicBool::new(false));
        let read_spotify_lyrics = spotify_lyrics.clone();
        let join = thread::spawn(move || {
            let result = (|| -> Result<()> {
                let _apartment = Apartment::new()?;
                let mut connection: Option<Connection> = None;
                let mut latest = MediaSnapshot::default();
                let mut grace = RecoveryGrace::default();
                let mut browser = super::browser::Reader::new().ok();
                let mut last_error = None;
                let mut spotify_reader = None;
                let mut live_lyrics: Option<super::spotify_lyrics::LiveLyrics> = None;
                let mut live_emitted = std::time::Instant::now();
                updates.signal(true);
                while !stop.load(Ordering::Relaxed) {
                    // Native sources also need a heartbeat: games/service
                    // transitions can lose SMTC callbacks without closing COM.
                    let received = rx.recv_timeout(std::time::Duration::from_millis(
                        if latest.spotify()
                            && latest.playing
                            && read_spotify_lyrics.load(Ordering::Relaxed)
                        {
                            300
                        } else if latest.browser() && latest.playing {
                            400
                        } else {
                            1000
                        },
                    ));
                    let command = match received {
                        Ok(c) => c,
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Command::StateChanged,
                        Err(_) => break,
                    };
                    if matches!(command, Command::Stop) {
                        break;
                    }
                    if matches!(command, Command::StateChanged) {
                        updates.pending.store(false, Ordering::Release);
                    }
                    if reconnect.swap(false, Ordering::AcqRel) {
                        connection = None;
                    }
                    let metadata = updates.metadata.swap(false, Ordering::AcqRel)
                        || matches!(command, Command::Refresh);
                    let rebinding = connection.is_none();
                    let mut dispatched = false;
                    let update = (|| -> Result<MediaSnapshot> {
                        if connection.is_none() {
                            connection = Some(Connection::new(&updates, &stop)?);
                        }
                        let active = connection.as_mut().unwrap();
                        // Resolve the current playing source BEFORE dispatching
                        // a click, including when the previous session vanished.
                        let mut snapshot = active.poll(metadata, &updates, &stop)?;
                        if let Command::Playback(action) = command
                            && let Some(watched) = &active.watched
                            && match action {
                                Playback::Toggle => {
                                    if snapshot.playing {
                                        snapshot.can_pause
                                    } else {
                                        snapshot.can_play
                                    }
                                }
                                Playback::Next => snapshot.can_next,
                                Playback::Previous => snapshot.can_previous,
                            }
                        {
                            dispatched = true;
                            control(&watched.session, action, &stop)?;
                            snapshot = active.poll(
                                matches!(action, Playback::Next | Playback::Previous),
                                &updates,
                                &stop,
                            )?;
                        }
                        Ok(snapshot)
                    })();
                    let succeeded = update.is_ok();
                    let mut snapshot = match update {
                        Ok(snapshot) => {
                            if rebinding {
                                connected.fetch_add(1, Ordering::AcqRel);
                            }
                            last_error = None;
                            snapshot
                        }
                        Err(error) => {
                            connection = None;
                            // Rebind next heartbeat. Never retry an uncertain
                            // toggle: a timed-out command may already have run.
                            if last_error != Some(error.code()) {
                                bus.send(Event::Diagnostic(format!(
                                    "Reconnecting Windows media: {}",
                                    error.code()
                                )));
                                last_error = Some(error.code());
                            }
                            grace.interrupted(crate::platform::now_ms())
                        }
                    };
                    if let Some(browser) = &mut browser {
                        browser.refresh(&mut snapshot);
                        if !dispatched
                            && matches!(command, Command::Playback(Playback::Toggle))
                            && snapshot.available
                            && snapshot.browser()
                        {
                            match browser.set_playing(!latest.playing) {
                                Ok(()) => browser.refresh(&mut snapshot),
                                Err(error) => bus.send(Event::Diagnostic(format!(
                                    "Browser transport unavailable: {}",
                                    error.code()
                                ))),
                            }
                        }
                    }
                    if succeeded {
                        grace.confirm(&snapshot, crate::platform::now_ms());
                    }
                    if (rebinding && connection.is_some()) || !same_snapshot(&latest, &snapshot) {
                        bus.send(Event::Media(snapshot.clone()));
                    }
                    let observation = if read_spotify_lyrics.load(Ordering::Relaxed)
                        && snapshot.spotify()
                        && snapshot.available
                    {
                        if spotify_reader.is_none() {
                            spotify_reader = super::spotify_lyrics::Reader::new().ok();
                        }
                        spotify_reader
                            .as_mut()
                            .and_then(|reader| reader.read(&snapshot))
                    } else {
                        spotify_reader = None;
                        None
                    };
                    if let Some(observation) = observation {
                        if live_lyrics
                            .as_ref()
                            .is_none_or(|previous| !previous.same_content(&observation))
                            || live_emitted.elapsed() >= std::time::Duration::from_secs(1)
                        {
                            bus.send(Event::SpotifyLyrics(
                                observation.key.clone(),
                                Some(observation.clone()),
                            ));
                            live_emitted = std::time::Instant::now();
                        }
                        live_lyrics = Some(observation);
                    } else if live_lyrics.as_ref().is_some_and(|previous| {
                        !previous.matches(&snapshot, crate::platform::now_ms())
                            || !read_spotify_lyrics.load(Ordering::Relaxed)
                    }) {
                        let previous = live_lyrics.take().unwrap();
                        bus.send(Event::SpotifyLyrics(previous.key, None));
                    }
                    latest = snapshot;
                }
                Ok(())
            })();
            if let Err(e) = result
                && !stop.load(Ordering::Relaxed)
            {
                bus.send(Event::Diagnostic(format!(
                    "Windows media unavailable: {}",
                    e.code()
                )));
            }
        });
        Self {
            tx,
            recover,
            generation,
            spotify_lyrics,
            join: Some(join),
        }
    }
    pub fn recover(&self) {
        self.recover.store(true, Ordering::Release);
        let _ = self.tx.try_send(Command::Refresh);
    }
    pub fn set_spotify_lyrics(&self, enabled: bool) {
        if self.spotify_lyrics.swap(enabled, Ordering::AcqRel) != enabled {
            let _ = self.tx.try_send(Command::StateChanged);
        }
    }
    pub fn shutdown(&mut self) {
        let _ = self.tx.try_send(Command::Stop);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}
struct Connection {
    manager: GlobalSystemMediaTransportControlsSessionManager,
    tokens: [i64; 2],
    watched: Option<Watched>,
    transports: Vec<TransportWatch>,
    latest: MediaSnapshot,
    metadata_at: std::time::Instant,
}
impl Connection {
    fn new(updates: &Updates, stop: &AtomicBool) -> Result<Self> {
        let manager = wait_operation!(
            GlobalSystemMediaTransportControlsSessionManager::RequestAsync(),
            stop
        )?;
        let mut connection = Self {
            manager,
            tokens: [0; 2],
            watched: None,
            transports: Vec::new(),
            latest: MediaSnapshot::default(),
            metadata_at: std::time::Instant::now(),
        };
        let current = updates.clone();
        connection.tokens[0] =
            connection
                .manager
                .CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
                    current.signal(true);
                    Ok(())
                }))?;
        let sessions = updates.clone();
        connection.tokens[1] =
            connection
                .manager
                .SessionsChanged(&TypedEventHandler::new(move |_, _| {
                    sessions.signal(true);
                    Ok(())
                }))?;
        Ok(connection)
    }
    fn poll(
        &mut self,
        metadata: bool,
        updates: &Updates,
        stop: &AtomicBool,
    ) -> Result<MediaSnapshot> {
        let metadata_due = self.metadata_at.elapsed() >= std::time::Duration::from_secs(2);
        if metadata || metadata_due || self.watched.is_none() {
            sync_transport_watchers(&self.manager, &mut self.transports, updates);
        }
        let current = resolve_session(
            &self.manager,
            self.watched.as_ref().map(|watched| &watched.session),
        )?;
        if current.as_ref().map(Interface::as_raw)
            != self.watched.as_ref().map(|w| w.session.as_raw())
        {
            self.watched = None;
            self.latest = MediaSnapshot::default();
            if let Some(session) = current {
                self.watched = Some(Watched::new(session, updates.clone())?);
            }
        }
        if let Some(watched) = &self.watched {
            if metadata || metadata_due || !self.latest.available {
                self.latest =
                    snapshot_cached(&watched.session, stop, Some(&self.latest), metadata)?;
                self.metadata_at = std::time::Instant::now();
            } else {
                refresh_state(&watched.session, &mut self.latest)?;
            }
        } else {
            self.latest = MediaSnapshot::default();
            self.metadata_at = std::time::Instant::now();
        }
        Ok(self.latest.clone())
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.manager.RemoveCurrentSessionChanged(self.tokens[0]);
        let _ = self.manager.RemoveSessionsChanged(self.tokens[1]);
    }
}
fn same_snapshot(a: &MediaSnapshot, b: &MediaSnapshot) -> bool {
    a.available == b.available
        && a.title == b.title
        && a.artist == b.artist
        && a.album == b.album
        && a.source == b.source
        && a.playing == b.playing
        && a.can_play == b.can_play
        && a.can_pause == b.can_pause
        && a.can_next == b.can_next
        && a.can_previous == b.can_previous
        && a.position_ms == b.position_ms
        && a.duration_ms == b.duration_ms
        && a.timeline_available == b.timeline_available
        && a.playback_rate == b.playback_rate
        && match (&a.artwork, &b.artwork) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
}
fn choose_session(
    current: Option<usize>,
    previous: Option<usize>,
    playing: &[bool],
) -> Option<usize> {
    current
        .filter(|i| playing.get(*i) == Some(&true))
        .or_else(|| playing.iter().position(|p| *p))
        .or(previous.filter(|i| *i < playing.len()))
        .or(current)
        .or_else(|| (!playing.is_empty()).then_some(0))
}
fn preferred_session(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
) -> Option<GlobalSystemMediaTransportControlsSession> {
    resolve_session(manager, None).ok().flatten()
}
fn resolve_session(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
    previous: Option<&GlobalSystemMediaTransportControlsSession>,
) -> Result<Option<GlobalSystemMediaTransportControlsSession>> {
    let current = manager.GetCurrentSession().ok();
    let sessions = manager.GetSessions()?;
    let candidates: Vec<_> = (0..sessions.Size()?.min(24))
        .map(|i| sessions.GetAt(i))
        .collect::<Result<_>>()?;
    let selected = current.as_ref().and_then(|current| {
        candidates
            .iter()
            .position(|candidate| candidate.as_raw() == current.as_raw())
    });
    let playing: Vec<_> = candidates
        .iter()
        .map(|s| {
            s.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()).ok()
                == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing)
        })
        .collect();
    // A current handle absent from the enumerated list can be a dead provider
    // left behind by game/service teardown. Never fall back to that zombie.
    let previous = previous.and_then(|previous| {
        candidates
            .iter()
            .position(|candidate| candidate.as_raw() == previous.as_raw())
    });
    Ok(choose_session(selected, previous, &playing).map(|i| candidates[i].clone()))
}
struct TransportWatch {
    session: GlobalSystemMediaTransportControlsSession,
    token: i64,
}
impl Drop for TransportWatch {
    fn drop(&mut self) {
        let _ = self.session.RemovePlaybackInfoChanged(self.token);
    }
}
fn sync_transport_watchers(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
    watched: &mut Vec<TransportWatch>,
    updates: &Updates,
) {
    let Ok(sessions) = manager.GetSessions() else {
        return;
    };
    let candidates: Vec<_> = (0..sessions.Size().unwrap_or(0).min(24))
        .filter_map(|i| sessions.GetAt(i).ok())
        .collect();
    watched.retain(|w| candidates.iter().any(|s| s.as_raw() == w.session.as_raw()));
    for session in candidates {
        if watched
            .iter()
            .any(|w| w.session.as_raw() == session.as_raw())
        {
            continue;
        }
        let updates = updates.clone();
        if let Ok(token) = session.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
            updates.signal(false);
            Ok(())
        })) {
            watched.push(TransportWatch { session, token });
        }
    }
}
struct Watched {
    session: GlobalSystemMediaTransportControlsSession,
    tokens: [i64; 3],
}
impl Watched {
    fn new(session: GlobalSystemMediaTransportControlsSession, updates: Updates) -> Result<Self> {
        let mut watched = Self {
            session,
            tokens: [0; 3],
        };
        let metadata = updates.clone();
        watched.tokens[0] = watched
            .session
            .MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
                metadata.signal(true);
                Ok(())
            }))?;
        let state = updates.clone();
        watched.tokens[1] = watched
            .session
            .PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
                state.signal(false);
                Ok(())
            }))?;
        watched.tokens[2] = watched
            .session
            .TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| {
                updates.signal(false);
                Ok(())
            }))?;
        Ok(watched)
    }
}
impl Drop for Watched {
    fn drop(&mut self) {
        let _ = self.session.RemoveMediaPropertiesChanged(self.tokens[0]);
        let _ = self.session.RemovePlaybackInfoChanged(self.tokens[1]);
        let _ = self.session.RemoveTimelinePropertiesChanged(self.tokens[2]);
    }
}
fn control(
    session: &GlobalSystemMediaTransportControlsSession,
    action: Playback,
    stop: &AtomicBool,
) -> Result<()> {
    let info = session.GetPlaybackInfo()?;
    let c = info.Controls()?;
    let op = match action {
        Playback::Toggle
            if info.PlaybackStatus()?
                == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing
                && c.IsPauseEnabled()? =>
        {
            session.TryPauseAsync()
        }
        Playback::Toggle if c.IsPlayEnabled()? => session.TryPlayAsync(),
        Playback::Next if c.IsNextEnabled()? => session.TrySkipNextAsync(),
        Playback::Previous if c.IsPreviousEnabled()? => session.TrySkipPreviousAsync(),
        _ => {
            return Err(Error::new(
                HRESULT(0x80004001u32 as i32),
                "Control unavailable",
            ));
        }
    };
    if wait_operation!(op, stop)? {
        Ok(())
    } else {
        Err(Error::new(
            HRESULT(0x80004005u32 as i32),
            "Source rejected control",
        ))
    }
}
fn snapshot(
    session: &GlobalSystemMediaTransportControlsSession,
    stop: &AtomicBool,
) -> Result<MediaSnapshot> {
    snapshot_cached(session, stop, None, true)
}
fn snapshot_cached(
    session: &GlobalSystemMediaTransportControlsSession,
    stop: &AtomicBool,
    previous: Option<&MediaSnapshot>,
    refresh_artwork: bool,
) -> Result<MediaSnapshot> {
    let source = session.SourceAppUserModelId()?.to_string();
    let source = if source.to_lowercase().contains("spotify") {
        "Spotify".into()
    } else if source.contains("Chrome") {
        "Chrome".into()
    } else if source.contains("MSEdge") {
        "Microsoft Edge".into()
    } else if source.to_lowercase().contains("brave") {
        "Brave".into()
    } else {
        source
    };
    let properties = match wait_operation!(session.TryGetMediaPropertiesAsync(), stop) {
        Ok(properties) => properties,
        Err(error) => {
            let mut retained = previous
                .filter(|previous| previous.available && previous.source == source)
                .cloned()
                .unwrap_or_else(|| MediaSnapshot {
                    source: source.clone(),
                    ..Default::default()
                });
            refresh_state(session, &mut retained)?;
            // A paused, still-enumerated session can temporarily stop publishing
            // metadata. Its playback controls remain valid, so keep its card.
            if retained.browser() {
                retained.available = false;
                if retained.playing {
                    retained.title.clear();
                    retained.artist.clear();
                    retained.album.clear();
                    retained.artwork = None;
                }
                return Ok(retained); // Re-read the verified browser player controls.
            }
            if retained.available && !retained.playing {
                return Ok(retained);
            }
            return Err(error);
        }
    };
    let mut result = MediaSnapshot {
        available: true,
        title: properties.Title()?.to_string(),
        artist: properties.Artist()?.to_string(),
        album: properties
            .AlbumTitle()
            .map(|s| s.to_string())
            .unwrap_or_default(),
        source,
        ..Default::default()
    };
    let cached = previous.filter(|p| {
        p.available
            && p.title == result.title
            && p.artist == result.artist
            && p.album == result.album
            && p.source == result.source
    });
    result.artwork = if !refresh_artwork && let Some(cached) = cached {
        cached.artwork.clone()
    } else {
        read_artwork(&properties, stop).ok().map(Arc::new)
    };
    refresh_state(session, &mut result)?;
    Ok(result)
}
fn refresh_state(
    session: &GlobalSystemMediaTransportControlsSession,
    result: &mut MediaSnapshot,
) -> Result<()> {
    let info = session.GetPlaybackInfo()?;
    let controls = info.Controls()?;
    let timeline = session.GetTimelineProperties().ok();
    let position = timeline
        .as_ref()
        .and_then(|t| {
            Some((t.Position().ok()?.Duration - t.StartTime().ok()?.Duration).max(0) as u64 / 10000)
        })
        .unwrap_or(0);
    let duration = timeline
        .as_ref()
        .and_then(|t| {
            Some((t.EndTime().ok()?.Duration - t.StartTime().ok()?.Duration).max(0) as u64 / 10000)
        })
        .unwrap_or(0);
    let status = info.PlaybackStatus()?;
    if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Closed {
        result.available = false;
    }
    result.playing = status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
    result.can_play = controls.IsPlayEnabled()?;
    result.can_pause = controls.IsPauseEnabled()?;
    result.can_next = controls.IsNextEnabled()?;
    result.can_previous = controls.IsPreviousEnabled()?;
    result.position_ms = position;
    result.duration_ms = duration;
    result.playback_rate = info
        .PlaybackRate()
        .and_then(|r| r.Value())
        .ok()
        .filter(|r| r.is_finite() && *r > 0.0 && *r <= 16.0)
        .unwrap_or(1.0);
    result.sampled_at_ms = crate::platform::now_ms();
    let updated = timeline
        .as_ref()
        .and_then(|t| t.LastUpdatedTime().ok())
        .map(|t| t.UniversalTime)
        .unwrap_or(0);
    result.timeline_available = timeline.is_some() && updated > 0;
    if result.playing && result.timeline_available {
        let age = crate::platform::utc_ticks().saturating_sub(updated as u64) / 10000;
        result.position_ms = result
            .position_ms
            .saturating_add((age as f64 * result.playback_rate) as u64);
        if duration > 0 {
            result.position_ms = result.position_ms.min(duration);
        }
    }
    Ok(())
}
fn read_artwork(
    properties: &GlobalSystemMediaTransportControlsSessionMediaProperties,
    stop: &AtomicBool,
) -> Result<Artwork> {
    let stream = wait_operation!(properties.Thumbnail()?.OpenReadAsync(), stop)?;
    let size = stream.Size()?;
    if size == 0 || size > 4 * 1024 * 1024 {
        return Err(Error::empty());
    }
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
    let loaded = wait_operation!(reader.LoadAsync(size as u32), stop)?;
    let mut bytes = vec![0; loaded as usize];
    reader.ReadBytes(&mut bytes)?;
    decode_artwork(&bytes)
}
pub fn decode_artwork(bytes: &[u8]) -> Result<Artwork> {
    unsafe {
        let stream = SHCreateMemStream(Some(bytes)).ok_or_else(Error::empty)?;
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let decoder = factory.CreateDecoderFromStream(
            &stream,
            std::ptr::null(),
            WICDecodeMetadataCacheOnLoad,
        )?;
        let frame = decoder.GetFrame(0)?;
        let mut width = 0;
        let mut height = 0;
        frame.GetSize(&mut width, &mut height)?;
        if width == 0 || height == 0 || width > 8192 || height > 8192 {
            return Err(Error::empty());
        }
        let scaler = factory.CreateBitmapScaler()?;
        scaler.Initialize(&frame, 160, 160, WICBitmapInterpolationModeFant)?;
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(
            &scaler,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let mut pixels = vec![0; 160 * 160 * 4];
        converter.CopyPixels(std::ptr::null(), 160 * 4, &mut pixels)?;
        Ok(Artwork {
            width: 160,
            height: 160,
            pixels,
        })
    }
}

pub fn probe_snapshot() -> Result<MediaSnapshot> {
    let _a = Apartment::new()?;
    let stop = AtomicBool::new(false);
    let manager = wait_operation!(
        GlobalSystemMediaTransportControlsSessionManager::RequestAsync(),
        stop
    )?;
    let Some(session) = preferred_session(&manager) else {
        return Ok(MediaSnapshot::default());
    };
    let mut media = snapshot(&session, &stop)?;
    if let Ok(mut browser) = super::browser::Reader::new() {
        browser.refresh(&mut media);
    }
    Ok(media)
}
/// Exercise the actual worker/rebind path against the currently selected source.
/// Transport testing is opt-in and restores the initial playing state.
pub fn verify_recovery() -> Result<()> {
    use crate::event::{AudioFrame, Bus};
    use std::{
        sync::{Mutex, atomic::AtomicIsize},
        time::{Duration, Instant},
    };
    let (tx, rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let bus = Bus {
        tx,
        hwnd: Arc::new(AtomicIsize::new(0)),
        audio: Arc::new(Mutex::new(AudioFrame::default())),
        audio_pending: Arc::new(AtomicBool::new(false)),
    };
    let mut worker = MediaWorker::start(bus, stop.clone());
    let next = |wanted: Option<bool>, after: Option<u64>| -> Result<MediaSnapshot> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(7) {
            if let Ok(Event::Media(media)) = rx.recv_timeout(Duration::from_millis(100))
                && wanted.is_none_or(|p| media.playing == p)
                && media.available
                && after.is_none_or(|old| worker.generation.load(Ordering::Acquire) > old)
            {
                return Ok(media);
            }
        }
        Err(Error::new(
            HRESULT(0x800705b4u32 as i32),
            "Timed out waiting for the media worker",
        ))
    };
    let check = (|| -> Result<serde_json::Value> {
        let initial = next(None, None)?;
        let generation = worker.generation.load(Ordering::Acquire);
        while rx.try_recv().is_ok() {}
        worker.recover();
        let rebound = next(None, Some(generation))?;
        let reference = probe_snapshot()?;
        let matches_live = rebound.title == reference.title
            && rebound.artist == reference.artist
            && rebound.source == reference.source;
        let mut control_test = serde_json::Value::Null;
        if std::env::args().any(|a| a == "--exercise-media-controls") {
            let manager = wait_operation!(
                GlobalSystemMediaTransportControlsSessionManager::RequestAsync(),
                stop
            )?;
            let original = preferred_session(&manager).ok_or_else(Error::empty)?;
            let before = snapshot(&original, &stop)?;
            worker
                .tx
                .send(Command::Playback(Playback::Toggle))
                .map_err(|_| Error::empty())?;
            let changed = next(Some(!before.playing), None);
            // Check the provider even if an event was missed, so a diagnostic
            // timeout never leaves a successfully toggled source paused.
            let actual = snapshot(&original, &stop)?;
            let identity_same = actual.title == before.title && actual.source == before.source;
            let mut restored = actual.playing == before.playing;
            if !restored {
                // Restore this exact provider even if pausing it made another
                // background session become Windows' preferred playing source.
                let accepted = control(&original, Playback::Toggle, &stop).is_ok();
                let start = Instant::now();
                while accepted && start.elapsed() < Duration::from_secs(3) {
                    if snapshot(&original, &stop)?.playing == before.playing {
                        restored = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            control_test = serde_json::json!({"playing_state_changed":changed.is_ok(),"initial_playing_state_restored":restored,"same_track":identity_same});
        }
        Ok(
            serde_json::json!({"source":rebound.source,"initial_track":initial.title,"rebound_track":rebound.title,"connection_recreated":worker.generation.load(Ordering::Acquire)>generation,"matches_live_provider":matches_live,"transport":control_test}),
        )
    })();
    stop.store(true, Ordering::Relaxed);
    worker.shutdown();
    let report = check?;
    let output = std::path::Path::new("artifacts/media-recovery-verification.json");
    std::fs::create_dir_all("artifacts").ok();
    std::fs::write(output, serde_json::to_vec_pretty(&report).unwrap())
        .map_err(|e| Error::new(HRESULT(0x80004005u32 as i32), e.to_string()))?;
    if report["matches_live_provider"] != true
        || (std::env::args().any(|a| a == "--exercise-media-controls")
            && (report["transport"]["playing_state_changed"] != true
                || report["transport"]["initial_playing_state_restored"] != true))
    {
        return Err(Error::new(
            HRESULT(0x80004005u32 as i32),
            "Media recovery verification failed",
        ));
    }
    Ok(())
}
/// Read-only playback diagnostics. No lyrics, URLs, cookies or audio are saved.
pub fn probe_timeline() -> Result<()> {
    let _a = Apartment::new()?;
    let stop = AtomicBool::new(false);
    let manager = wait_operation!(
        GlobalSystemMediaTransportControlsSessionManager::RequestAsync(),
        stop
    )?;
    let Some(session) = preferred_session(&manager) else {
        return Ok(());
    };
    let mut rows = Vec::new();
    let mut browser = super::browser::Reader::new().ok();
    for _ in 0..12 {
        let mut s = snapshot(&session, &stop)?;
        let native_key = crate::media::lyrics::TrackKey::from_media(&s);
        let native_position = s.position_ms;
        if let Some(browser) = &mut browser {
            browser.refresh(&mut s);
        }
        let raw = session.GetTimelineProperties()?;
        rows.push(serde_json::json!({"source":s.source,"native_key":native_key,"native_position_ms":native_position,"key":crate::media::lyrics::TrackKey::from_media(&s),"playing":s.playing,"raw_position_ticks":raw.Position()?.Duration,"start_ticks":raw.StartTime()?.Duration,"end_ticks":raw.EndTime()?.Duration,"max_seek_ticks":raw.MaxSeekTime()?.Duration,"last_updated_ticks":raw.LastUpdatedTime()?.UniversalTime,"utc_ticks":crate::platform::utc_ticks(),"derived_position_ms":s.position_ms,"duration_ms":s.duration_ms,"timeline_available":s.timeline_available}));
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    std::fs::create_dir_all("artifacts").ok();
    std::fs::write(
        "artifacts/timeline-probe.json",
        serde_json::to_vec_pretty(&rows).unwrap(),
    )
    .map_err(|e| Error::new(HRESULT(0x80004005u32 as i32), e.to_string()))?;
    Ok(())
}

/// Exercise play/pause on the same session and restore its initial playback state.
pub fn probe_controls() -> Result<()> {
    use std::time::{Duration, Instant};
    let _a = Apartment::new()?;
    let stop = AtomicBool::new(false);
    let manager = wait_operation!(
        GlobalSystemMediaTransportControlsSessionManager::RequestAsync(),
        stop
    )?;
    let session = manager.GetCurrentSession()?;
    let playing = || -> Result<bool> {
        Ok(session.GetPlaybackInfo()?.PlaybackStatus()?
            == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing)
    };
    let original = playing()?;
    let accepted = control(&session, Playback::Toggle, &stop).is_ok();
    let start = Instant::now();
    while playing()? == original && start.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let changed = playing()? != original;
    let restored = if changed {
        control(&session, Playback::Toggle, &stop).is_ok()
    } else {
        true
    };
    let start = Instant::now();
    while playing()? != original && start.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let report = serde_json::json!({"initially_playing":original,"command_accepted":accepted,"playback_state_changed":changed,"restore_accepted":restored,"initial_state_restored":playing()?==original});
    let _ = std::fs::create_dir_all("artifacts");
    std::fs::write(
        "artifacts/media-controls.json",
        serde_json::to_vec_pretty(&report).unwrap(),
    )
    .map_err(|e| Error::new(HRESULT(0x80004005u32 as i32), e.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    #[test]
    fn a_paused_owner_is_retained_until_removed_or_another_source_starts_playing() {
        assert_eq!(choose_session(Some(0), Some(1), &[false, false]), Some(1));
        assert_eq!(choose_session(None, Some(1), &[false, false]), Some(1));
        assert_eq!(choose_session(Some(0), Some(1), &[true, false]), Some(0));
        assert_eq!(choose_session(Some(0), None, &[false]), Some(0));
        assert_eq!(choose_session(None, Some(1), &[]), None);
    }
    #[test]
    fn provider_hiccup_keeps_media_briefly_but_cannot_leave_a_stale_session_forever() {
        let mut grace = RecoveryGrace::default();
        let snapshot = MediaSnapshot {
            available: true,
            title: "Fixture".into(),
            playing: true,
            timeline_available: true,
            position_ms: 10_000,
            sampled_at_ms: 1000,
            playback_rate: 1.0,
            ..Default::default()
        };
        grace.confirm(&snapshot, 1000);
        let held = grace.interrupted(2000);
        assert!(held.available);
        assert_eq!(held.title, "Fixture");
        assert_eq!(held.position(2400), 11_000);
        assert!(!grace.interrupted(3501).available);
        grace.confirm(&MediaSnapshot::default(), 4000);
        assert!(!grace.interrupted(4100).available);
    }
    #[test]
    fn a_playing_browser_takes_over_from_a_paused_spotify_session() {
        assert_eq!(choose_session(Some(0), None, &[false, true]), Some(1));
        assert_eq!(choose_session(Some(1), None, &[true, true]), Some(1));
        assert_eq!(choose_session(Some(1), None, &[false, false]), Some(1));
        assert_eq!(choose_session(None, None, &[]), None);
        assert_eq!(choose_session(None, None, &[false, true]), Some(1));
    }
    #[test]
    fn callback_bursts_coalesce_but_preserve_metadata_even_with_a_full_queue() {
        let (tx, rx) = mpsc::sync_channel(1);
        let updates = Updates {
            tx: tx.clone(),
            metadata: Arc::new(AtomicBool::new(false)),
            pending: Arc::new(AtomicBool::new(false)),
        };
        for _ in 0..100 {
            updates.signal(false);
        }
        updates.signal(true);
        assert!(matches!(rx.try_recv(), Ok(Command::StateChanged)));
        assert!(rx.try_recv().is_err());
        assert!(updates.metadata.swap(false, Ordering::AcqRel));
        updates.pending.store(false, Ordering::Release);
        tx.try_send(Command::Playback(Playback::Toggle))
            .unwrap_or_else(|_| panic!("queue"));
        updates.signal(true);
        assert!(updates.metadata.load(Ordering::Acquire));
        assert!(!updates.pending.load(Ordering::Acquire));
        assert!(matches!(rx.try_recv(), Ok(Command::Playback(_))));
        updates.signal(false);
        assert!(matches!(rx.try_recv(), Ok(Command::StateChanged)));
    }
    #[test]
    fn idle_heartbeats_do_not_repaint_but_track_and_control_changes_do() {
        let a = MediaSnapshot {
            available: true,
            title: "First".into(),
            can_play: true,
            ..Default::default()
        };
        let mut b = a.clone();
        b.sampled_at_ms = 1000;
        assert!(same_snapshot(&a, &b));
        b.title = "Next".into();
        assert!(!same_snapshot(&a, &b));
        b = a.clone();
        b.can_play = false;
        assert!(!same_snapshot(&a, &b));
        b = a.clone();
        b.position_ms = 1;
        assert!(!same_snapshot(&a, &b));
    }
}
