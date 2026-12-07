# Changelog

## 0.7.4-preview.9 — Public preview

- Mirror the active line from Spotify's displayed lyrics panel when LRCLIB has no timed lyrics, in both compact and expanded views.
- Verify the Spotify process and current track; discard stale, ambiguous, closed or minimized-panel observations without guessing timestamps.
- Read locally on the existing media worker, cache text ranges and share lyric text in memory; no credentials, new network service or disk lyric copy.
- Spotify's accessibility highlight stops updating while its lyrics panel is minimized; this portable build leaves Spotify unchanged, so mirrored line updates resume when the panel is accessible again.

## 0.7.4-preview.8 — Local testing, not published

- Keep fresh Windows media metadata and timing when YouTube Music is playing in an inactive tab; stale cached accessibility controls cannot replace the next song.
- Retain matching player-control fallback for temporary missing native timing or paused-provider recovery.

## 0.7.4-preview.7 — Local testing, not published

- Play a short embedded chime once when a water reminder becomes visible, including alerts deferred during fullscreen or browser overlap.
- Rename Timer sound to Alert sound to cover timers and water reminders; preserve the separate drinking sound on check-in.

## 0.7.4-preview.6 — Local testing, not published

- Keep paused media visible with a Play control and retain the previously selected paused session while its provider remains registered.
- Recover paused browser metadata and recognize YouTube Music titles, player-bar controls and progress indicators.
- Defer capsule notification expiry while hidden and give queued alerts their full display time when the island returns.
- Repeat unacknowledged water reminders at the configured interval while respecting active hours, quiet hours and snooze.

## 0.7.4-preview.5 — Local testing, not published

- Click Water Reminder minutes to type an interval; support Enter, Escape, Tab, paste and focus-loss commits within the existing 1–240 minute range.
- Keep YouTube timed lyrics stable through stale player controls using a matching Windows playback clock, then a bounded hold if both clocks are temporarily unavailable.
- Keep lyric lookups across browser duration rounding and temporary missing duration, while resetting for a different recording.
- Retain the last confirmed media briefly through a provider reconnection, without retaining it indefinitely or replaying failed controls.

## 0.7.4-preview.4 — Local testing, not published

- Keep background media reconnection and availability diagnostics in the local log instead of displaying them in Settings.
- Remove Bluetooth watcher status text and avoid redraws for internal worker-status changes.
- Keep actionable settings feedback and remove diagnostic placeholder text from design previews.

## 0.7.4-preview.3 — Local testing, not published

- Smooth the Notch shoulders into the top lip and floor with continuous curvature and a shorter flat bottom; retain the slim 248 × 44 px size.
- Move compact artwork slightly inward to keep it clear of the softer shoulders.

## 0.7.4-preview.2 — Local testing, not published

- Add a third appearance mode, Notch, with a curved phone-style top edge and centered animated idle eyes.
- Use a slim 248 × 44 px silhouette, with scaled animated eyes and a compact music layout.
- Keep separate saved positions for Floating, Anchored and Notch; animate transitions and retain full expanded menus, music, lyrics, timers and capsule alerts.
- Match pointer hit testing to the notch silhouette so transparent shoulders pass through to the window behind it.

## 0.7.4-preview.1 — Local testing, not published

- Rebind Windows media after fullscreen/display/resume changes and resolve the current playing session before transport commands.
- Recover from disconnected media providers and missed callbacks with a bounded heartbeat and periodic metadata reconciliation.
- Coalesce callbacks without losing metadata refresh requests; reuse artwork and suppress unchanged idle updates.

## 0.7.3-beta.1 — 2026-11-24

- Smoother spring opening, collapse and capsule notifications, with high-resolution timing and one coalesced frame clock.
- Animated floating/anchored switching with continuous position, width and border shape.
- Direct minute/second timer input, a monochrome vector hourglass and reliable countdown redraw deadlines.
- Capsule-only alerts, improved fullscreen recovery and hiding while a browser address/search field overlaps the island.
- Sharper cached Icons8 icons; source credits live in the tray About menu.
- Ctrl+Backspace/Ctrl+Delete word deletion in Notes.
- Improved browser music/lyrics lookup and YouTube player cross-checking when Windows media metadata or timing is stale.
- Refreshed documentation, native screenshots and demo media.

## 0.7.3-preview.4 — Local testing, not published

- Redraw the timer hourglass as a minimal monochrome vector illustration.
- Click minutes/seconds to type a duration, with Enter, Tab, Escape, paste and focus-loss handling; keep the existing steppers and presets.
- Animate position, width and border attachment together when switching floating/anchored modes, including reversing an in-progress switch.
- Preserve the earliest scheduled redraw so media/status updates cannot postpone a countdown tick.

## 0.7.3-preview.3 — Local testing, not published

- Advance animation timestamps with a high-resolution monotonic clock to avoid coarse uptime-clock jumps between evenly paced frames.
- Give collapse its own softer spring while keeping the existing opening response.
- Fade panel content into a centered compact layout instead of switching layouts immediately.
- Keep the backdrop fitted to the animated body and the glass stroke independent of content fades.

## 0.7.3-preview.2 — Local testing, not published

- Resample icons to the actual display pixels before drawing, with pixel-aligned placement.
- Move source/icon credits into the tray About menu.
- Notes support Ctrl+Backspace and Ctrl+Delete word deletion with undo.
- Cross-check YouTube title and seek/play/pause controls when browser SMTC metadata or timestamps are stale.
- Retry previously cached plain/unavailable lyrics with the updated resolver.

## 0.7.3-preview.1 — Local testing, not published

- Bouncy spring transitions for closing/opening and capsule notifications, including queued alerts.
- One high-resolution, coalesced frame clock and batched rendering.
- App notifications appear only in the capsule; no duplicate Windows tray balloons.
- Restore after a destroyed/cloaked fullscreen blocker and rescan on display/resume changes.
- Step aside while a browser address/search field is focused and overlaps the capsule, without reading its value.
- Browser music metadata normalization for LRCLIB, plus playing-session selection across players.
- Icons8 SF Regular app icons with cached decoding and an attribution link.
- Preview builds leave the stable startup executable untouched.

## 0.7.2-beta.1 — First public beta

- Native media controls, optional timed lyrics and system-output visualizer.
- Weather, timer, water reminders and local quick notes.
- Eyes, hover/pin interaction, floating/anchored positions and customizable glow.
- Fullscreen/browser hiding and Bluetooth connection notices.
- Opt-in per-user startup with a stable EXE copy.
- Single-file x64 EXE with static CRT, embedded font/sound/license notices.
- Release diagnostics remap builder-specific source paths.
- Original sample-data screenshots/GIF and reproducible native media tools.
- Curated build/privacy/architecture docs, file audit and Windows CI.
- Compact weather-source info link for attribution.

Unsigned portable beta; no installer or automatic updater. Integration depends on Windows sessions, drivers and provider catalogs.
