//! 按哪个时区划分"每一天"(默认北京时间)。一轮算在它开盘那一刻所在的那一天。

use jiff::{civil::Date, tz::TimeZone, Timestamp};

#[derive(Clone, Debug)]
pub struct Clock {
    pub tz: TimeZone,
    pub name: String,
}

impl Clock {
    pub fn new(name: &str) -> Result<Clock, String> {
        let tz = TimeZone::get(name).map_err(|e| format!("不认识的时区 \"{name}\" ({e}); 例如 Asia/Shanghai、UTC、America/New_York"))?;
        Ok(Clock { tz, name: name.to_string() })
    }

    pub fn now() -> i64 {
        Timestamp::now().as_second()
    }

    /// 某个时刻是哪一天(YYYY-MM-DD)
    pub fn day_of(&self, ts: i64) -> String {
        match Timestamp::from_second(ts) {
            Ok(t) => t.to_zoned_datetime(self.tz.clone()).date().to_string(),
            Err(_) => String::new(),
        }
    }

    /// 某个时刻是几点(0–23)
    pub fn hour_of(&self, ts: i64) -> u8 {
        Timestamp::from_second(ts).map(|t| t.to_zoned_datetime(self.tz.clone()).hour() as u8).unwrap_or(0)
    }

    pub fn today(&self) -> String {
        self.day_of(Clock::now())
    }

    /// 一天的 [开始, 结束) Unix 秒
    pub fn bounds(&self, day: &str) -> Option<(i64, i64)> {
        let d: Date = day.parse().ok()?;
        let start = d.to_zoned_datetime(self.tz.clone()).ok()?.timestamp().as_second();
        let next = d.tomorrow().ok()?.to_zoned_datetime(self.tz.clone()).ok()?.timestamp().as_second();
        Some((start, next))
    }

    /// 从 `end` 往前数 `days` 天(含 end), 返回最早的那一天
    pub fn first_day(end: &str, days: u32) -> Option<String> {
        let d: Date = end.parse().ok()?;
        let back = jiff::Span::new().try_days(days.saturating_sub(1) as i64).ok()?;
        Some(d.checked_sub(back).ok()?.to_string())
    }

    /// [first, last] 之间的每一天
    pub fn days_between(first: &str, last: &str) -> Vec<String> {
        let (Ok(mut d), Ok(end)) = (first.parse::<Date>(), last.parse::<Date>()) else { return Vec::new() };
        let mut out = Vec::new();
        while d <= end && out.len() < 400 {
            out.push(d.to_string());
            match d.tomorrow() {
                Ok(n) => d = n,
                Err(_) => break,
            }
        }
        out
    }

    pub fn valid_day(day: &str) -> bool {
        day.len() == 10 && day.parse::<Date>().is_ok()
    }

    /// 本地时间 "12-06 22:15"
    pub fn short(&self, ts: i64) -> String {
        Timestamp::from_second(ts)
            .map(|t| t.to_zoned_datetime(self.tz.clone()).strftime("%m-%d %H:%M").to_string())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shanghai_days() {
        let c = Clock::new("Asia/Shanghai").unwrap();
        // 2026-12-07T03:15:00Z = 北京时间 12-07 11:15
        assert_eq!(c.day_of(1796613300), "2026-12-07");
        assert_eq!(c.hour_of(1796613300), 11);
        let (s, e) = c.bounds("2026-12-07").unwrap();
        assert_eq!(e - s, 86_400);
        assert_eq!(c.day_of(s), "2026-12-07");
        assert_eq!(c.day_of(s - 1), "2026-12-06");
    }

    #[test]
    fn spans() {
        assert_eq!(Clock::first_day("2026-12-07", 7).unwrap(), "2026-12-01");
        assert_eq!(Clock::first_day("2026-03-01", 2).unwrap(), "2026-02-28");
        assert_eq!(Clock::days_between("2026-12-30", "2027-01-02").len(), 4);
        assert!(Clock::valid_day("2026-12-07"));
        assert!(!Clock::valid_day("2026-13-07"));
    }

    #[test]
    fn dst_day_is_23_hours() {
        let c = Clock::new("America/New_York").unwrap();
        let (s, e) = c.bounds("2026-03-08").unwrap();
        assert_eq!(e - s, 23 * 3600);
    }
}
