//! YouTube player cross-check and explicit playback fallback for stale SMTC.
//! Reads the window caption and known player controls/metadata only, never URLs, search
//! values, comments, page text, cookies, history, audio, or account information.
use super::MediaSnapshot;
use std::time::{Duration, Instant};
use windows::{
    Win32::{
        Foundation::*,
        System::{Com::*, Variant::*},
        UI::{Accessibility::*, WindowsAndMessaging::*},
    },
    core::*,
};

pub fn video_title(caption: &str) -> Option<String> {
    let mut caption = caption.trim();
    for suffix in [
        " - Brave",
        " - Google Chrome",
        " - Chromium",
        " - Microsoft Edge",
        " — Mozilla Firefox",
        " - Mozilla Firefox",
        " - Opera",
        " - Vivaldi",
    ] {
        if let Some(value) = caption.strip_suffix(suffix) {
            caption = value;
            break;
        }
    }
    caption = caption
        .strip_suffix(" - YouTube")
        .or_else(|| caption.strip_suffix(" - YouTube Music"))
        .or_else(|| caption.strip_suffix(" | YouTube Music"))
        .or_else(|| caption.strip_suffix(" | YouTube"))?;
    if let Some((prefix, tail)) = caption.strip_prefix('(').and_then(|v| v.split_once(") "))
        && !prefix.is_empty()
        && prefix.chars().all(|c| c.is_ascii_digit())
    {
        caption = tail;
    }
    let title = caption.trim();
    (!title.is_empty()).then(|| title.chars().take(256).collect())
}
fn normalized(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
fn caption_source(caption: &str) -> Option<&'static str> {
    [
        (" - Brave", "Brave"),
        (" - Google Chrome", "Chrome"),
        (" - Chromium", "Chromium"),
        (" - Microsoft Edge", "Microsoft Edge"),
        (" — Mozilla Firefox", "Firefox"),
        (" - Mozilla Firefox", "Firefox"),
        (" - Opera", "Opera"),
        (" - Vivaldi", "Vivaldi"),
    ]
    .into_iter()
    .find_map(|(suffix, source)| caption.ends_with(suffix).then_some(source))
}
fn button_playing(name: &str) -> Option<bool> {
    match name.to_lowercase().trim() {
        "pause" | "pause (k)" | "jeda" | "jeda (k)" => Some(true),
        "play" | "play (k)" | "putar" | "putar (k)" | "replay (k)" | "putar ulang (k)" => {
            Some(false)
        }
        _ => None,
    }
}
pub fn correct_identity(media: &mut MediaSnapshot, title: &str) {
    let native_title = normalized(&media.title);
    let matches = !native_title.is_empty() && normalized(title).contains(&native_title);
    if !matches {
        media.title = title.into();
        media.artist = [" - ", " – ", " — "]
            .iter()
            .find_map(|s| title.split_once(s).map(|v| v.0.trim().to_owned()))
            .unwrap_or_default();
        media.album.clear();
        media.artwork = None;
        // Never apply the old advertisement/video's clock to the corrected song.
        media.timeline_available = false;
        media.position_ms = 0;
        media.duration_ms = 0;
    }
}

fn use_background_player(media: &MediaSnapshot, title: &str) -> bool {
    // Chromium may freeze an inactive document's accessibility tree. Its old
    // title, artist, buttons and seek value must not overwrite a newer SMTC
    // snapshot. Retain the fallback only when the native provider is missing
    // or its matching track has no usable timeline.
    let native = normalized(&media.title);
    if native.is_empty() {
        return !media.available;
    }
    normalized(title).contains(&native) && (!media.available || !media.timeline_available)
}
#[derive(Default)]
pub struct PlayerClock {
    raw: Option<u64>,
    at: u64,
    playing: bool,
}
impl PlayerClock {
    pub fn sample(&mut self, raw: u64, playing: bool, now: u64) -> Option<u64> {
        if self.raw != Some(raw) || self.playing != playing {
            self.raw = Some(raw);
            self.at = now;
            self.playing = playing;
        }
        if playing && now.saturating_sub(self.at) > 2500 {
            return None;
        }
        Some(raw.saturating_add(if playing {
            now.saturating_sub(self.at)
        } else {
            0
        }))
    }
}
struct Player {
    window: HWND,
    title: String,
    document: IUIAutomationElement,
    slider: IUIAutomationRangeValuePattern,
    play: Option<IUIAutomationElement>,
    info: Option<IUIAutomationElement>,
    clock: PlayerClock,
}
#[derive(Default)]
struct TimelineContinuity {
    confirmed: Option<MediaSnapshot>,
}
impl TimelineContinuity {
    fn update(&mut self, media: &mut MediaSnapshot, now: u64) {
        if !media.available || !media.browser() {
            self.confirmed = None;
            return;
        }
        if media.timeline_available {
            self.confirmed = Some(media.clone());
            return;
        }
        let Some(previous) = self.confirmed.as_ref().filter(|previous| {
            previous.source == media.source
                && match (
                    crate::media::lyrics::TrackKey::from_media(previous),
                    crate::media::lyrics::TrackKey::from_media(media),
                ) {
                    (Some(previous), Some(current)) => previous.can_reuse(&current),
                    _ => false,
                }
                && (media.duration_ms == 0
                    || previous.duration_ms.abs_diff(media.duration_ms) <= 1500)
        }) else {
            self.confirmed = None;
            return;
        };
        // A temporarily stale accessibility control must not turn timed lyrics
        // into an untimed page. Bridge briefly, then hold the last known line
        // until a real clock returns; never extrapolate an unknown clock forever.
        let held_at = now.min(previous.sampled_at_ms.saturating_add(5000));
        media.position_ms = previous.position(held_at);
        if media.duration_ms == 0 {
            media.duration_ms = previous.duration_ms;
        }
        if media.duration_ms > 0 {
            media.position_ms = media.position_ms.min(media.duration_ms);
        }
        media.sampled_at_ms = now;
        media.playback_rate = 0.0;
        media.timeline_available = true;
    }
}

fn apply_player_timeline(
    media: &mut MediaSnapshot,
    clock: &mut PlayerClock,
    position: u64,
    duration: u64,
    playing: bool,
    now: u64,
) {
    let native_position = (media.timeline_available
        && media.duration_ms.abs_diff(duration) <= 1500)
        .then(|| media.position(now));
    media.playing = playing;
    media.duration_ms = duration;
    media.sampled_at_ms = now;
    if !media.playback_rate.is_finite() || media.playback_rate <= 0.0 {
        media.playback_rate = 1.0;
    }
    let observed = clock.sample(position, playing, now);
    let expected =
        position.saturating_add((now.saturating_sub(clock.at) as f64 * media.playback_rate) as u64);
    let fallback = native_position.filter(|native| native.abs_diff(expected) <= 5000);
    if let Some(position) = observed.or(fallback) {
        media.position_ms = position.min(duration);
        media.timeline_available = true;
    } else {
        media.timeline_available = false;
    }
}
pub struct Reader {
    automation: IUIAutomation,
    player: Option<Player>,
    next_search: Instant,
    timeline: TimelineContinuity,
    source: String,
    last: Option<MediaSnapshot>,
}
impl Reader {
    pub fn new() -> Result<Self> {
        unsafe {
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            let options: IUIAutomation2 = automation.cast()?;
            options.SetConnectionTimeout(120)?;
            options.SetTransactionTimeout(180)?;
            options.SetAutoSetFocus(false)?;
            Ok(Self {
                automation,
                player: None,
                next_search: Instant::now(),
                timeline: TimelineContinuity::default(),
                source: String::new(),
                last: None,
            })
        }
    }
    fn caption(window: HWND) -> Option<String> {
        unsafe {
            let mut text = [0u16; 1024];
            let n = GetWindowTextW(window, &mut text);
            (n > 0).then(|| String::from_utf16_lossy(&text[..n as usize]))
        }
    }
    fn source_matches(caption: &str, source: &str) -> bool {
        let source = source.to_ascii_lowercase();
        let caption = caption.to_ascii_lowercase();
        [
            ("brave", "brave"),
            ("chrome", "chrome"),
            ("edge", "edge"),
            ("firefox", "firefox"),
            ("opera", "opera"),
            ("vivaldi", "vivaldi"),
            ("chromium", "chromium"),
        ]
        .iter()
        .any(|(s, c)| source.contains(s) && caption.ends_with(c))
    }
    fn window(media: &MediaSnapshot) -> Option<(HWND, String)> {
        unsafe {
            let mut next = GetTopWindow(None).ok();
            let mut first = None;
            for _ in 0..120 {
                let Some(window) = next else {
                    break;
                };
                next = GetWindow(window, GW_HWNDNEXT).ok();
                let Some(caption) = Self::caption(window) else {
                    continue;
                };
                if (!media.source.is_empty() && !Self::source_matches(&caption, &media.source))
                    || (media.source.is_empty() && caption_source(&caption).is_none())
                {
                    continue;
                }
                let Some(title) = video_title(&caption) else {
                    continue;
                };
                if first.is_none() {
                    first = Some((window, title.clone()));
                }
                if !media.title.is_empty() && normalized(&title).contains(&normalized(&media.title))
                {
                    return Some((window, title));
                }
            }
            first
        }
    }
    fn property(&self, id: UIA_PROPERTY_ID, value: &VARIANT) -> Result<IUIAutomationCondition> {
        unsafe { self.automation.CreatePropertyCondition(id, value) }
    }
    fn player(&self, window: HWND, title: String) -> Result<Player> {
        unsafe {
            let root = self.automation.ElementFromHandle(window)?;
            let condition = self.property(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_DocumentControlTypeId.0),
            )?;
            let doc = root.FindFirst(TreeScope_Descendants, &condition)?;
            // Match the currently selected YouTube document to its browser caption.
            if !normalized(&doc.CurrentName()?.to_string()).contains(&normalized(&title)) {
                return Err(Error::empty());
            }
            let toolbar = self.property(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_ToolBarControlTypeId.0),
            )?;
            let toolbar_name = self.property(UIA_NamePropertyId, &VARIANT::from("Player bar"))?;
            let toolbar = self
                .automation
                .CreateAndCondition(&toolbar, &toolbar_name)?;
            let scope = doc
                .FindFirst(TreeScope_Descendants, &toolbar)
                .unwrap_or_else(|_| doc.clone());
            let slider_kind = self.property(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_SliderControlTypeId.0),
            )?;
            let progress_kind = self.property(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_ProgressBarControlTypeId.0),
            )?;
            let slider_kind = self
                .automation
                .CreateOrCondition(&slider_kind, &progress_kind)?;
            let sliders = scope.FindAll(TreeScope_Descendants, &slider_kind)?;
            let mut slider = None;
            for index in 0..sliders.Length()?.min(12) {
                let element = sliders.GetElement(index)?;
                let name = element.CurrentName()?.to_string().to_lowercase();
                if !(name.contains("seek")
                    || name.contains("penggeser")
                    || name.contains("progress")
                    || name.contains("position")
                    || name.contains("pencarian"))
                    || name.contains("volume")
                {
                    continue;
                }
                let Ok(pattern) = element
                    .GetCurrentPattern(UIA_RangeValuePatternId)
                    .and_then(|p| p.cast::<IUIAutomationRangeValuePattern>())
                else {
                    continue;
                };
                let maximum = pattern.CurrentMaximum()?;
                let value = pattern.CurrentValue()?;
                if maximum.is_finite()
                    && value.is_finite()
                    && maximum > 0.0
                    && maximum < 86400.0
                    && value >= 0.0
                    && value <= maximum
                {
                    slider = Some(pattern);
                    break;
                }
            }
            let slider = slider.ok_or_else(Error::empty)?;
            let button_kind = self.property(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_ButtonControlTypeId.0),
            )?;
            let mut names = self.property(UIA_NamePropertyId, &VARIANT::from("Pause (k)"))?;
            for name in [
                "Play (k)",
                "Jeda (k)",
                "Putar (k)",
                "Putar ulang (k)",
                "Replay (k)",
                "Play",
                "Pause",
                "Putar",
                "Jeda",
            ] {
                let name = self.property(UIA_NamePropertyId, &VARIANT::from(name))?;
                names = self.automation.CreateOrCondition(&names, &name)?;
            }
            let controls = self.automation.CreateAndCondition(&button_kind, &names)?;
            let play = scope.FindFirst(TreeScope_Descendants, &controls).ok();
            let group = self.property(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_GroupControlTypeId.0),
            )?;
            let groups = scope.FindAll(TreeScope_Children, &group)?;
            let info = (0..groups.Length()?.min(24))
                .filter_map(|i| groups.GetElement(i).ok())
                .find(|element| {
                    element
                        .CurrentName()
                        .is_ok_and(|name| name.to_string().contains('•'))
                });
            Ok(Player {
                window,
                title,
                document: doc,
                slider,
                play,
                info,
                clock: PlayerClock::default(),
            })
        }
    }
    pub fn refresh(&mut self, media: &mut MediaSnapshot) {
        if media.available
            && media.playing
            && self.last.as_ref().is_some_and(|previous| {
                previous.source != media.source || previous.title != media.title
            })
        {
            self.last = None;
        }
        let mut refreshed = false;
        if !media.available || (!media.playing && !media.browser() && self.last.is_some()) {
            let mut candidate = self.last.clone().unwrap_or_default();
            candidate.available = false;
            candidate.timeline_available = false;
            self.refresh_player(&mut candidate);
            if candidate.available {
                *media = candidate;
                refreshed = true;
            }
        }
        if !refreshed {
            self.refresh_player(media);
        }
        self.timeline.update(media, crate::platform::now_ms());
        if media.available && media.browser() && self.player.is_some() {
            self.last = Some(media.clone());
        } else if !media.available && self.player.is_none() {
            self.last = None;
        }
    }
    pub fn set_playing(&mut self, playing: bool) -> Result<()> {
        let player = self.player.as_ref().ok_or_else(Error::empty)?;
        unsafe {
            if !IsWindow(Some(player.window)).as_bool()
                || video_title(&player.document.CurrentName()?.to_string()).as_deref()
                    != Some(player.title.as_str())
            {
                return Err(Error::empty());
            }
            let button = player.play.as_ref().ok_or_else(Error::empty)?;
            let current =
                button_playing(&button.CurrentName()?.to_string()).ok_or_else(Error::empty)?;
            if current != playing {
                let invoke: IUIAutomationInvokePattern =
                    button.GetCurrentPattern(UIA_InvokePatternId)?.cast()?;
                invoke.Invoke()?;
            }
        }
        Ok(())
    }
    fn refresh_player(&mut self, media: &mut MediaSnapshot) {
        if !media.browser()
            && !media.available
            && let Some((window, _)) = Self::window(&MediaSnapshot::default())
            && let Some(source) = Self::caption(window).as_deref().and_then(caption_source)
        {
            media.source = source.into();
        }
        if !media.browser() {
            self.player = None;
            return;
        }
        if self.source != media.source {
            self.player = None;
            self.source = media.source.clone();
        }
        let visible = Self::window(media);
        // A selected non-music tab must not discard the established YouTube
        // player. Its cached accessibility controls can still supply position.
        let cached = self.player.as_ref().and_then(|p| unsafe {
            if !IsWindow(Some(p.window)).as_bool() {
                return None;
            }
            let title = video_title(&p.document.CurrentName().ok()?.to_string())?;
            Some((p.window, title))
        });
        let background = visible.is_none() && cached.is_some();
        let Some((window, title)) = visible.or(cached) else {
            self.player = None;
            return;
        };
        if background && !use_background_player(media, &title) {
            // Keep the binding for a paused-provider recovery or when the user
            // returns to the tab, but publish the fresh native song unchanged.
            return;
        }
        correct_identity(media, &title);
        if background
            && let Some(player) = &mut self.player
            && player.title != title
        {
            player.title = title.clone();
            player.clock = PlayerClock::default();
        }
        let changed = self
            .player
            .as_ref()
            .is_none_or(|p| p.window != window || p.title != title);
        if changed {
            self.player = None;
            if Instant::now() < self.next_search {
                return;
            }
            self.next_search = Instant::now() + Duration::from_millis(900);
            self.player = self.player(window, title).ok();
        }
        let Some(player) = &mut self.player else {
            return;
        };
        let value = (|| -> Result<(f64, f64, Option<bool>)> {
            unsafe {
                let value = player.slider.CurrentValue()?;
                let maximum = player.slider.CurrentMaximum()?;
                let playing = player
                    .play
                    .as_ref()
                    .and_then(|e| e.CurrentName().ok())
                    .and_then(|s| button_playing(&s.to_string()));
                Ok((value, maximum, playing))
            }
        })();
        let Ok((position, duration, playing)) = value else {
            self.player = None;
            return;
        };
        if !position.is_finite()
            || !duration.is_finite()
            || position < 0.0
            || position > duration
            || duration <= 0.0
            || duration > 86400.0
        {
            self.player = None;
            return;
        }
        let now = crate::platform::now_ms();
        if let Some(info) = player
            .info
            .as_ref()
            .and_then(|element| unsafe { element.CurrentName().ok() })
        {
            let info = info.to_string();
            let mut parts = info.split('•').map(str::trim);
            if let Some(artist) = parts.next().filter(|artist| !artist.is_empty()) {
                media.artist = artist.chars().take(256).collect();
            }
            if let Some(album) = parts.next() {
                media.album = album.chars().take(256).collect();
            }
        }
        if !media.title.is_empty() {
            media.available = true;
        }
        if media.available && player.play.is_some() {
            media.can_play = true;
            media.can_pause = true;
        }
        apply_player_timeline(
            media,
            &mut player.clock,
            (position * 1000.0).round() as u64,
            (duration * 1000.0).round() as u64,
            playing.unwrap_or(media.playing),
            now,
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inactive_document_cannot_replace_the_next_native_track() {
        let mut media = fixture_media();
        media.title = "Fragile".into();
        media.timeline_available = false;
        assert!(!use_background_player(&media, "all the almost"));
        media.timeline_available = true;
        assert!(!use_background_player(&media, "all the almost"));
        media.available = false;
        assert!(!use_background_player(&media, "all the almost"));
    }
    #[test]
    fn inactive_controls_cannot_freeze_a_live_native_clock() {
        let media = fixture_media();
        assert!(!use_background_player(&media, &media.title));
    }
    #[test]
    fn matching_inactive_player_can_recover_missing_provider_data() {
        let mut media = fixture_media();
        media.timeline_available = false;
        assert!(use_background_player(&media, &media.title));
        media.available = false;
        assert!(use_background_player(&media, &media.title));
    }
    #[test]
    fn playback_labels_accept_player_buttons_without_matching_playlist_actions() {
        assert_eq!(button_playing("Pause"), Some(true));
        assert_eq!(button_playing("Play"), Some(false));
        assert_eq!(button_playing("Jeda (k)"), Some(true));
        assert_eq!(button_playing("Play another song"), None);
        assert_eq!(
            caption_source("Promise | YouTube Music - Brave"),
            Some("Brave")
        );
    }
    fn fixture_media() -> MediaSnapshot {
        MediaSnapshot {
            available: true,
            source: "Brave".into(),
            title: "Clock fixture".into(),
            artist: "Fixture".into(),
            playing: true,
            timeline_available: true,
            position_ms: 20_000,
            duration_ms: 120_000,
            playback_rate: 1.0,
            ..Default::default()
        }
    }
    #[test]
    fn stale_youtube_slider_uses_the_matching_windows_clock() {
        let mut clock = PlayerClock::default();
        let mut media = fixture_media();
        apply_player_timeline(&mut media, &mut clock, 20_000, 120_000, true, 0);
        let mut media = fixture_media();
        apply_player_timeline(&mut media, &mut clock, 20_000, 120_000, true, 4000);
        assert!(media.timeline_available);
        assert_eq!(media.position_ms, 24_000);
        assert_eq!(media.position(4500), 24_500);
    }
    #[test]
    fn missing_clocks_hold_timed_lyrics_without_drifting_or_leaking_to_another_song() {
        let mut continuity = TimelineContinuity::default();
        let mut media = fixture_media();
        continuity.update(&mut media, 0);
        let mut missing = fixture_media();
        missing.timeline_available = false;
        missing.position_ms = 0;
        continuity.update(&mut missing, 4000);
        assert!(missing.timeline_available);
        assert_eq!(missing.position_ms, 24_000);
        assert_eq!(missing.position(4500), 24_000);
        missing.timeline_available = false;
        continuity.update(&mut missing, 30_000);
        assert_eq!(missing.position_ms, 25_000);
        let lyrics = crate::media::lyrics::LyricsState {
            key: None,
            live: None,
            scroll: 0,
            status: crate::media::lyrics::Status::Ready(crate::media::lyrics::Document {
                lines: vec![
                    crate::media::lyrics::LyricLine {
                        at_ms: 0,
                        text: "First fixture line".into(),
                    },
                    crate::media::lyrics::LyricLine {
                        at_ms: 24_000,
                        text: "Keep this line visible".into(),
                    },
                ],
                ..Default::default()
            }),
        };
        assert_eq!(
            lyrics.current_line(&missing, 31_000, 0),
            Some("Keep this line visible")
        );
        missing.title = "Next song".into();
        missing.timeline_available = false;
        continuity.update(&mut missing, 31_000);
        assert!(!missing.timeline_available);
        assert_eq!(lyrics.current_line(&missing, 31_000, 0), None);
    }
    #[test]
    fn a_mismatched_native_clock_cannot_replace_a_confirmed_youtube_position() {
        let mut clock = PlayerClock::default();
        let mut media = fixture_media();
        apply_player_timeline(&mut media, &mut clock, 20_000, 120_000, true, 0);
        let mut unrelated = fixture_media();
        unrelated.position_ms = 100_000;
        apply_player_timeline(&mut unrelated, &mut clock, 20_000, 120_000, true, 4000);
        assert!(!unrelated.timeline_available);
        let mut continuity = TimelineContinuity::default();
        continuity.update(&mut media, 0);
        continuity.update(&mut unrelated, 4000);
        assert_eq!(unrelated.position_ms, 24_000);
        assert!(unrelated.timeline_available);
    }
    #[test]
    fn background_title_format_changes_do_not_drop_the_established_clock() {
        let mut continuity = TimelineContinuity::default();
        let mut previous = fixture_media();
        previous.title = "Fixture - Clock fixture (Official Video)".into();
        continuity.update(&mut previous, 0);
        let mut current = fixture_media();
        current.timeline_available = false;
        continuity.update(&mut current, 3000);
        assert!(current.timeline_available);
        assert_eq!(current.position_ms, 23_000);
    }
    #[test]
    fn caption_tracks_the_actual_youtube_tab_instead_of_a_blocked_ad() {
        assert_eq!(
            video_title("Promise | YouTube Music - Brave"),
            Some("Promise".into())
        );
        let title =
            video_title("(5) Bernadya - Terlintas (Official Music Video) - YouTube - Brave")
                .unwrap();
        let mut media = MediaSnapshot {
            title: "Unrelated advertisement".into(),
            artist: "Advertisement uploader".into(),
            timeline_available: true,
            position_ms: 95_000,
            duration_ms: 245_000,
            ..Default::default()
        };
        correct_identity(&mut media, &title);
        assert_eq!(media.title, title);
        assert_eq!(media.artist, "Bernadya");
        assert_eq!(media.position_ms, 0);
        assert!(!media.timeline_available);
        assert!(video_title("Some text - Brave").is_none());
    }
    #[test]
    fn player_clock_reanchors_after_seek_and_freezes_on_pause() {
        let mut c = PlayerClock::default();
        assert_eq!(c.sample(24_000, true, 0), Some(24_000));
        assert_eq!(c.sample(24_000, true, 300), Some(24_300));
        assert_eq!(c.sample(100_000, true, 500), Some(100_000));
        assert_eq!(c.sample(100_000, false, 700), Some(100_000));
        assert_eq!(c.sample(100_000, false, 5000), Some(100_000));
        assert_eq!(c.sample(10_000, true, 5100), Some(10_000));
        assert_eq!(c.sample(10_000, true, 8000), None);
    }
}
