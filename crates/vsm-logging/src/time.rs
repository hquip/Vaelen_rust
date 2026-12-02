//! Port of `internal/logging/time.go` (piece 1).

use chrono::{DateTime, Local, SecondsFormat, TimeZone, Utc};

pub(crate) fn utc_now() -> String {
    let stamp = Utc::now();
    let raw = stamp.to_rfc3339_opts(SecondsFormat::Nanos, true);
    let (seconds, fraction) = raw.split_once('.').unwrap();
    let fraction = fraction.trim_end_matches('Z').trim_end_matches('0');
    if fraction.is_empty() {
        format!("{seconds}Z")
    } else {
        format!("{seconds}.{fraction}Z")
    }
}

pub fn local_time(value: &str) -> String {
    time_in(value, &Local)
}

fn time_in<T: TimeZone>(value: &str, zone: &T) -> String
where
    T::Offset: std::fmt::Display,
{
    DateTime::parse_from_rfc3339(value).map_or_else(
        |_| value.to_owned(),
        |stamp| {
            stamp
                .with_timezone(zone)
                .format("%Y-%m-%d %H:%M:%S%.3f %:z")
                .to_string()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    #[test]
    fn local_time_keeps_instant_and_shows_offset() {
        for (hours, expected) in [
            (8, "2026-10-19 20:47:39.506 +08:00"),
            (-7, "2026-10-19 05:47:39.506 -07:00"),
            (0, "2026-10-19 12:47:39.506 +00:00"),
        ] {
            let zone = FixedOffset::east_opt(hours * 3600).unwrap();
            assert_eq!(time_in("2026-10-19T12:47:39.506233Z", &zone), expected);
        }
        assert_eq!(local_time("invalid timestamp"), "invalid timestamp");
    }
}
