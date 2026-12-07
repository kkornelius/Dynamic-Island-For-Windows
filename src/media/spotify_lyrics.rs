//! Local, read-only access to Spotify's displayed lyrics panel.
//! No account tokens, cookies, URLs, network requests or playback invocation.
use super::{MediaSnapshot, lyrics::TrackKey};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        System::{Com::*, Threading::*, Variant::*},
        UI::{Accessibility::*, WindowsAndMessaging::*},
    },
    core::*,
};

fn normalized(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
fn matches_caption(caption: &str, media: &MediaSnapshot) -> bool {
    let caption = normalized(caption);
    let title = normalized(&media.title);
    let artist = normalized(&media.artist);
    !title.is_empty() && !artist.is_empty() && caption.contains(&title) && caption.contains(&artist)
}
fn spotify_window(media: &MediaSnapshot) -> Option<HWND> {
    unsafe {
        let mut next = GetTopWindow(None).ok();
        for _ in 0..120 {
            let window = next?;
            next = GetWindow(window, GW_HWNDNEXT).ok();
            let mut caption = [0u16; 1024];
            let length = GetWindowTextW(window, &mut caption);
            if length <= 0
                || !matches_caption(
                    &String::from_utf16_lossy(&caption[..length as usize]),
                    media,
                )
            {
                continue;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(window, Some(&mut pid));
            let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                continue;
            };
            let mut path = [0u16; 2048];
            let mut length = path.len() as u32;
            let valid = QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(path.as_mut_ptr()),
                &mut length,
            )
            .is_ok()
                && String::from_utf16_lossy(&path[..length as usize])
                    .to_ascii_lowercase()
                    .ends_with("\\spotify.exe");
            let _ = CloseHandle(process);
            if valid {
                return Some(window);
            }
        }
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveLyrics {
    pub key: TrackKey,
    pub lines: Arc<Vec<String>>,
    pub active: usize,
    pub observed_at: u64,
}
impl LiveLyrics {
    pub fn matches(&self, media: &MediaSnapshot, now: u64) -> bool {
        media.spotify()
            && TrackKey::from_media(media).is_some_and(|key| self.key.can_reuse(&key))
            && now.saturating_sub(self.observed_at) <= 2500
            && self.active < self.lines.len()
    }
    pub fn same_content(&self, other: &Self) -> bool {
        self.key == other.key && self.active == other.active && self.lines == other.lines
    }
}
struct Row {
    range: IUIAutomationTextRange,
}
struct Panel {
    window: HWND,
    heading: IUIAutomationElement,
    key: TrackKey,
    rows: Vec<Row>,
    lines: Arc<Vec<String>>,
    active: Option<usize>,
}
fn active_color(color: u32) -> bool {
    (color & 255) >= 245 && ((color >> 8) & 255) >= 245 && ((color >> 16) & 255) >= 245
}
fn unique_active(colors: &[Option<u32>]) -> Option<usize> {
    let mut indices = colors
        .iter()
        .enumerate()
        .filter_map(|(i, c)| c.filter(|c| active_color(*c)).map(|_| i));
    let active = indices.next()?;
    indices.next().is_none().then_some(active)
}
fn color(range: &IUIAutomationTextRange) -> Result<u32> {
    unsafe { u32::try_from(&range.GetAttributeValue(UIA_ForegroundColorAttributeId)?) }
}
pub struct Reader {
    automation: IUIAutomation,
    panel: Option<Panel>,
    next_search: Instant,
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
                panel: None,
                next_search: Instant::now(),
            })
        }
    }
    fn condition(
        &self,
        property: UIA_PROPERTY_ID,
        value: &VARIANT,
    ) -> Result<IUIAutomationCondition> {
        unsafe { self.automation.CreatePropertyCondition(property, value) }
    }
    fn panel_lines(
        &self,
        media: &MediaSnapshot,
    ) -> Result<(
        HWND,
        IUIAutomationElement,
        IUIAutomationTextPattern,
        Vec<IUIAutomationElement>,
    )> {
        unsafe {
            let window = spotify_window(media)
                .ok_or_else(|| Error::new(E_FAIL, "Matching Spotify window unavailable"))?;
            let root = self.automation.ElementFromHandle(window)?;
            let document_kind = self.condition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_DocumentControlTypeId.0),
            )?;
            let document = root.FindFirst(TreeScope_Descendants, &document_kind)?;
            let text: IUIAutomationTextPattern = document
                .GetCurrentPattern(UIA_TextPatternId)
                .map_err(|e| {
                    Error::new(
                        E_FAIL,
                        format!("Spotify document text pattern: {}", e.code()),
                    )
                })?
                .cast()?;
            let name = self.condition(UIA_NamePropertyId, &VARIANT::from("Lyrics"))?;
            let kind = self.condition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_TextControlTypeId.0),
            )?;
            let condition = self.automation.CreateAndCondition(&name, &kind)?;
            let heading = root
                .FindFirst(TreeScope_Descendants, &condition)
                .map_err(|e| Error::new(E_FAIL, format!("Spotify lyrics heading: {}", e.code())))?;
            let walker = self.automation.ControlViewWalker()?;
            let mut sibling = walker.GetNextSiblingElement(&heading).ok();
            let mut lines = Vec::new();
            for _ in 0..160 {
                let Some(element) = sibling else {
                    break;
                };
                sibling = walker.GetNextSiblingElement(&element).ok();
                let name = element.CurrentName()?.to_string();
                if name == "Show less"
                    || name == "Show more"
                    || name.starts_with("Lyrics provided by")
                    || name == "About the artist"
                {
                    break;
                }
                if element.CurrentControlType()? == UIA_GroupControlTypeId {
                    let children = element.FindAll(TreeScope_Descendants, &kind)?;
                    for index in 0..children.Length()?.min(4) {
                        let child = children.GetElement(index)?;
                        if !child.CurrentName()?.is_empty() {
                            lines.push(child);
                        }
                    }
                }
            }
            if lines.is_empty() {
                return Err(Error::new(
                    E_FAIL,
                    "Spotify lyrics sibling rows unavailable",
                ));
            }
            Ok((window, heading, text, lines))
        }
    }
    pub fn read(&mut self, media: &MediaSnapshot) -> Option<LiveLyrics> {
        let key = TrackKey::from_media(media).filter(|_| media.spotify())?;
        if self.panel.as_ref().is_some_and(|panel| panel.key != key) {
            self.panel = None;
            self.next_search = Instant::now();
        }
        if self.panel.is_none() {
            if Instant::now() < self.next_search {
                return None;
            }
            self.next_search = Instant::now() + Duration::from_secs(1);
            let (window, heading, text, elements) = self.panel_lines(media).ok()?;
            let rows: Option<Vec<_>> = elements
                .iter()
                .take(500)
                .map(|element| unsafe {
                    Some((
                        element
                            .CurrentName()
                            .ok()?
                            .to_string()
                            .chars()
                            .take(600)
                            .collect::<String>(),
                        Row {
                            range: text.RangeFromChild(element).ok()?,
                        },
                    ))
                })
                .collect();
            let (lines, rows): (Vec<_>, Vec<_>) = rows?.into_iter().unzip();
            self.panel = Some(Panel {
                window,
                heading,
                key: key.clone(),
                rows,
                lines: Arc::new(lines),
                active: None,
            });
        }
        let panel = self.panel.as_mut()?;
        unsafe {
            // Spotify freezes accessibility styling while minimized. Returning
            // the cached highlight would falsely present an old line as live.
            if !IsWindow(Some(panel.window)).as_bool()
                || IsIconic(panel.window).as_bool()
                || !IsWindowVisible(panel.window).as_bool()
            {
                return None;
            }
            if panel.heading.CurrentName().is_err()
                || panel.heading.CurrentIsOffscreen().ok()?.as_bool()
            {
                self.panel = None;
                return None;
            }
            let mut caption = [0u16; 1024];
            let length = GetWindowTextW(panel.window, &mut caption);
            if length <= 0
                || !matches_caption(
                    &String::from_utf16_lossy(&caption[..length as usize]),
                    media,
                )
            {
                self.panel = None;
                return None;
            }
        }
        let active = panel
            .active
            .filter(|&index| color(&panel.rows[index].range).is_ok_and(active_color));
        let active = active.or_else(|| {
            let colors: Vec<_> = panel
                .rows
                .iter()
                .map(|row| color(&row.range).ok())
                .collect();
            unique_active(&colors)
        });
        let Some(active) = active else {
            self.panel = None;
            return None;
        };
        panel.active = Some(active);
        Some(LiveLyrics {
            key,
            lines: panel.lines.clone(),
            active,
            observed_at: crate::platform::now_ms(),
        })
    }
}

pub fn probe() -> Result<()> {
    if let Some(samples) =
        crate::platform::argument("--probe-samples").and_then(|s| s.parse::<usize>().ok())
    {
        let mut reader = Reader::new()?;
        let mut rows = Vec::new();
        for _ in 0..samples.clamp(1, 120) {
            let media = super::sessions::probe_snapshot()?;
            let window = spotify_window(&media);
            let started = Instant::now();
            let live = reader.read(&media);
            rows.push(serde_json::json!({"minimized":window.map(|w|unsafe{IsIconic(w).as_bool()}),"spotify":media.spotify(),"position_ms":media.position_ms,"active":live.as_ref().map(|l|l.active),"lines":live.as_ref().map(|l|l.lines.len()),"read_ms":started.elapsed().as_secs_f64()*1000.0}));
            std::fs::create_dir_all("artifacts").ok();
            let _ = std::fs::write(
                "artifacts/spotify-minimized-probe.json",
                serde_json::to_vec_pretty(&rows).unwrap(),
            );
            std::thread::sleep(Duration::from_millis(500));
        }
        return Ok(());
    }
    let media = super::sessions::probe_snapshot()
        .map_err(|e| Error::new(E_FAIL, format!("Native media: {}", e.code())))?;
    if !media.spotify() {
        return Err(Error::new(E_FAIL, "Spotify is not the current source"));
    }
    let reader = Reader::new()?;
    let (_, _, text, lines) = reader.panel_lines(&media)?;
    let rows: Vec<_> = lines.iter().enumerate().map(|(index, element)| unsafe {
        let range = text.RangeFromChild(element).ok();
        let color = range.as_ref().and_then(|r| r.GetAttributeValue(UIA_ForegroundColorAttributeId).ok()).and_then(|v| u32::try_from(&v).ok());
        let weight = range.as_ref().and_then(|r| r.GetAttributeValue(UIA_FontWeightAttributeId).ok()).and_then(|v| i32::try_from(&v).ok());
        serde_json::json!({"index":index,"color":color,"weight":weight,"aria":element.CurrentAriaProperties().ok().map(|v|v.to_string()),"status":element.CurrentItemStatus().ok().map(|v|v.to_string())})
    }).collect();
    let report = serde_json::json!({"line_count":lines.len(),"rows":rows});
    std::fs::create_dir_all("artifacts").ok();
    std::fs::write(
        "artifacts/spotify-lyrics-probe.json",
        serde_json::to_vec_pretty(&report).unwrap(),
    )
    .map_err(|e| Error::new(E_FAIL, e.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media() -> MediaSnapshot {
        MediaSnapshot {
            available: true,
            source: "Spotify".into(),
            title: "Original song".into(),
            artist: "Original artist".into(),
            duration_ms: 200_000,
            ..Default::default()
        }
    }
    fn live(media: &MediaSnapshot) -> LiveLyrics {
        LiveLyrics {
            key: TrackKey::from_media(media).unwrap(),
            lines: Arc::new(vec![
                "Earlier fixture".into(),
                "Active fixture".into(),
                "Next fixture".into(),
            ]),
            active: 1,
            observed_at: 1000,
        }
    }
    #[test]
    fn track_and_process_caption_must_identify_the_same_recording() {
        let media = media();
        assert!(matches_caption("Original artist - Original song", &media));
        assert!(!matches_caption("Different artist - Original song", &media));
        assert!(!matches_caption("Original artist - Next song", &media));
        assert!(!matches_caption("Spotify", &media));
    }
    #[test]
    fn highlight_requires_a_unique_active_color_without_inventing_timing() {
        assert_eq!(
            unique_active(&[Some(0x777777), Some(0xffffff), Some(0x333333)]),
            Some(1)
        );
        assert_eq!(unique_active(&[Some(0xffffff), Some(0xffffff)]), None);
        assert_eq!(unique_active(&[Some(0x777777), None]), None);
        assert!(!active_color(0x00ff00));
    }
    #[test]
    fn stale_or_other_source_lines_never_leak_to_the_new_song() {
        let mut media = media();
        let live = live(&media);
        assert!(live.matches(&media, 3500));
        assert!(!live.matches(&media, 3501));
        media.title = "Next song".into();
        assert!(!live.matches(&media, 1500));
        media.title = "Original song".into();
        media.source = "Brave".into();
        assert!(!live.matches(&media, 1500));
    }
    #[test]
    fn live_fallback_works_without_lrc_or_a_native_timeline() {
        let media = media();
        let state = super::super::lyrics::LyricsState {
            live: Some(live(&media)),
            ..Default::default()
        };
        assert_eq!(
            state.current_line(&media, 1500, 5000),
            Some("Active fixture")
        );
        assert_eq!(state.active_index(&media, 1500, 5000), Some(1));
        assert_eq!(state.current_line(&media, 3501, 0), None);
    }
    #[test]
    fn downloaded_timing_retains_priority_over_local_fallback() {
        use super::super::lyrics::{Document, LyricLine, LyricsState, Status};
        let mut media = media();
        media.timeline_available = true;
        let state = LyricsState {
            live: Some(live(&media)),
            status: Status::Ready(Document {
                lines: vec![LyricLine {
                    at_ms: 0,
                    text: "Downloaded fixture".into(),
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            state.current_line(&media, 1500, 0),
            Some("Downloaded fixture")
        );
    }
}
