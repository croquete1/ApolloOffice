use jiff::{tz::TimeZone, Timestamp, ZonedDateTime};
use regex::Regex;
use std::sync::LazyLock;

// Preserve sub-millisecond ordering and keep a leap second after :59 but
// before the following minute, including when comparing mixed UTC offsets.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct RemoteTime {
    second: i64,
    nanos: u32,
}

impl RemoteTime {
    pub(crate) fn timestamp_millis(self) -> i64 {
        self.second * 1000 + i64::from(self.nanos / 1_000_000)
    }
}

pub(crate) fn remote_time(input: &str) -> Result<RemoteTime, ()> {
    // The general Temporal parser also accepts annotations and compact forms.
    // GitHub evidence must be a complete RFC3339 instant with an explicit offset.
    static SHAPE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A[0-9]{4}-[0-9]{2}-[0-9]{2}[Tt ][0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]+)?(?:[Zz]|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])\z").unwrap()
    });
    if !SHAPE.is_match(input) {
        return Err(());
    }
    let leap = &input[17..19] == "60";
    let offset = input.len() - if input.ends_with(['Z', 'z']) { 1 } else { 6 };
    let normalized;
    let value = if leap || offset > 29 {
        let mut text = input[..offset.min(29)].to_owned();
        if leap {
            text.replace_range(17..19, "59");
        }
        text.push_str(&input[offset..]);
        normalized = text;
        &normalized
    } else {
        input
    };
    let nanos = value.parse::<Timestamp>().map_err(|_| ())?.as_nanosecond();
    Ok(RemoteTime {
        second: nanos.div_euclid(1_000_000_000) as i64,
        nanos: nanos.rem_euclid(1_000_000_000) as u32 + if leap { 1_000_000_000 } else { 0 },
    })
}

pub(crate) fn midnight(now: &ZonedDateTime) -> Option<i64> {
    now.time_zone()
        .to_ambiguous_timestamp(now.date().at(0, 0, 0, 0))
        .unambiguous()
        .ok()
        .map(|t| t.as_millisecond())
}

pub(crate) fn local_label(ms: i64, format: &str) -> String {
    Timestamp::from_millisecond(ms)
        .map(|t| {
            t.to_zoned_datetime(TimeZone::system())
                .strftime(format)
                .to_string()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_order_and_precision() {
        let parse = |s| remote_time(s).unwrap();
        assert_eq!(
            parse("1969-12-31T23:59:59.999999999Z").timestamp_millis(),
            -1
        );
        assert_eq!(
            parse("2024-01-01t00:00:00z"),
            parse("2023-12-31 19:00:00-05:00")
        );
        let last = parse("2016-12-31T23:59:59.999999999Z");
        assert_eq!(last, parse("2016-12-31T23:59:59.9999999991Z"));
        let leap = parse("2016-12-31T23:59:60.5Z");
        assert!(last < leap && leap < parse("2017-01-01T01:00:00+01:00"));
        assert!(last > parse("2016-12-31T23:59:59.999999998Z"));
    }

    #[test]
    fn reject_invalid_or_incomplete_evidence() {
        for s in [
            "2025-02-29T00:00:00Z",
            "2024-02-29T24:00:00Z",
            "2024-01-01T00:00:00+24:00",
            "2024-01-01T00:00:00",
            "2024-01-01T00:00:00Z[UTC]",
            "2024-01-01T00:00:00Z\n",
        ] {
            assert!(remote_time(s).is_err(), "{s}");
        }
        for ms in [i64::MAX, i64::MIN] {
            assert_eq!(local_label(ms, "%H:%M"), "");
        }
    }

    #[test]
    fn midnight_must_be_unique() {
        let zone = TimeZone::get("America/Havana").unwrap();
        for day in ["2024-11-03", "2024-03-10"] {
            let at = format!("{day}T12:00:00Z").parse::<Timestamp>().unwrap();
            assert_eq!(midnight(&at.to_zoned_datetime(zone.clone())), None);
            assert_eq!(
                midnight(&at.to_zoned_datetime(TimeZone::UTC)),
                Some(at.as_millisecond() - 43_200_000)
            );
        }
    }
}
