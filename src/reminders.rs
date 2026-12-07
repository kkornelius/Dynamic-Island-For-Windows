use crate::storage::WaterConfig;

pub fn parse_interval_minutes(text: &str) -> Option<u16> {
    let text = text.trim();
    if text.is_empty() || text.len() > 5 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(text.parse::<u32>().ok()?.clamp(1, 240) as u16)
}

/// Half-open hour range; equal endpoints mean all day. Overnight ranges work.
pub fn in_hours(hour: u16, start: u16, end: u16) -> bool {
    if start == end {
        true
    } else if start < end {
        hour >= start && hour < end
    } else {
        hour >= start || hour < end
    }
}
pub fn allowed(config: &WaterConfig, hour: u16) -> bool {
    config.enabled
        && in_hours(hour, config.active_start, config.active_end)
        && !(config.quiet_enabled && in_hours(hour, config.quiet_start, config.quiet_end))
}
pub struct WaterReminder {
    pub next_due: u64,
    pub pending: bool,
    repeat_at: u64,
    pub count: u32,
    pub day: u32,
}
impl WaterReminder {
    pub fn new(now: u64, config: &WaterConfig, day: u32, count: u32) -> Self {
        Self {
            next_due: now + config.interval_minutes as u64 * 60_000,
            pending: false,
            repeat_at: now + config.interval_minutes as u64 * 60_000,
            day,
            count,
        }
    }
    pub fn reschedule(&mut self, now: u64, config: &WaterConfig) {
        self.next_due = now + config.interval_minutes as u64 * 60_000;
        self.pending = false;
        self.repeat_at = self.next_due;
    }
    pub fn tick(&mut self, now: u64, hour: u16, day: u32, config: &WaterConfig) -> bool {
        if self.day != day {
            self.day = day;
            self.count = 0;
        }
        if now >= self.wake_due() && allowed(config, hour) {
            self.pending = true;
            self.repeat_at = now + config.interval_minutes as u64 * 60_000;
            true
        } else {
            false
        }
    }
    pub fn wake_due(&self) -> u64 {
        if self.pending {
            self.repeat_at
        } else {
            self.next_due
        }
    }
    pub fn confirm(&mut self, now: u64, config: &WaterConfig) {
        self.count = self.count.saturating_add(1);
        self.reschedule(now, config);
    }
    pub fn snooze(&mut self, now: u64) {
        self.pending = false;
        self.next_due = now + 10 * 60_000;
        self.repeat_at = self.next_due;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unacknowledged_reminders_repeat_at_the_interval_and_respect_snooze() {
        let config = WaterConfig {
            enabled: true,
            interval_minutes: 1,
            quiet_enabled: false,
            ..Default::default()
        };
        let mut water = WaterReminder::new(0, &config, 1, 0);
        assert!(water.tick(60_000, 12, 1, &config));
        assert!(water.pending);
        assert!(!water.tick(60_001, 12, 1, &config));
        assert_eq!(water.wake_due(), 120_000);
        assert!(water.tick(120_000, 12, 1, &config));
        assert_eq!(water.count, 0);
        water.snooze(120_000);
        assert!(!water.tick(180_000, 12, 1, &config));
        assert!(water.tick(720_000, 12, 1, &config));
        water.confirm(720_000, &config);
        assert!(!water.pending);
        assert_eq!(water.count, 1);
        assert_eq!(water.wake_due(), 780_000);
    }
    #[test]
    fn typed_interval_is_bounded_and_rejects_invalid_or_empty_input() {
        assert_eq!(parse_interval_minutes(" 35 "), Some(35));
        assert_eq!(parse_interval_minutes("0"), Some(1));
        assert_eq!(parse_interval_minutes("99999"), Some(240));
        for text in ["", " ", "3.5", "-10", "20min", "１２", "123456"] {
            assert_eq!(parse_interval_minutes(text), None);
        }
    }
    #[test]
    fn overnight_quiet_hours() {
        let c = WaterConfig {
            enabled: true,
            active_start: 0,
            active_end: 0,
            ..Default::default()
        };
        assert!(!allowed(&c, 23));
        assert!(!allowed(&c, 6));
        assert!(allowed(&c, 12));
    }
    #[test]
    fn schedule_deduplicates_and_snoozes() {
        let c = WaterConfig {
            enabled: true,
            ..Default::default()
        };
        let mut w = WaterReminder::new(0, &c, 1, 0);
        let due = w.next_due;
        assert!(w.tick(due, 12, 1, &c));
        assert!(!w.tick(due + 1, 12, 1, &c));
        w.snooze(due);
        assert!(!w.tick(due + 599999, 12, 1, &c));
        assert!(w.tick(due + 600000, 12, 1, &c));
        w.confirm(due + 600000, &c);
        assert_eq!(w.count, 1);
        w.tick(due + 600001, 12, 2, &c);
        assert_eq!(w.count, 0);
    }
    #[test]
    fn suppressed_reminder_can_fire_after_quiet_hours() {
        let c = WaterConfig {
            enabled: true,
            ..Default::default()
        };
        let mut w = WaterReminder::new(0, &c, 1, 0);
        assert!(!w.tick(w.next_due, 23, 1, &c));
        assert!(w.tick(w.next_due + 3600000, 10, 1, &c));
    }
}
