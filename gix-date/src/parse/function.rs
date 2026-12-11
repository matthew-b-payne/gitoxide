use gix_error::{OptionExt, Result, ResultExt, bail, validation};
use jiff::{Timestamp, ZonedDateTime};

use crate::{OffsetInSeconds, SecondsSinceUnixEpoch, Time};

use super::{git, raw, relative};

/// Parse a Git-style date, using the supplied `now` when a clock, calendar field, or timezone
/// needs to be inferred. Unknown formats and absolute date errors retain the original input
/// bytes as [metadata](gix_error::Error::metadata()).
///
/// # Absolute dates
///
/// This parser follows the component grammar in Git's `date.c`. For example, it accepts
/// `Thu, 18 Aug 2022 12:45:06 +0800`, `20:30:45 -0500 02/14/2008`, and
/// `20080214T2030-04:00`. Names and named timezone abbreviations are case-insensitive.
/// The first named offset is used unless a numeric offset is given. `UT` is accepted as
/// UTC according to RFC 2822, and parenthesized comments in textual dates are ignored.
/// Fractional seconds are discarded. ISO end-of-day clocks such as `24:00` move to
/// midnight on the next day.
///
/// Short dates such as `2008-02-14`, `14.02.2008`, and `02/14/08` use the reference
/// clock or midnight when `now` is absent. Numeric dates prefer month/day with slashes
/// and day/month with dots when the year comes last. Two-digit years use the 70 pivot
/// and four-digit years are literal. A textual month with a year and clock defaults
/// to the first day if the day is absent.
///
/// A missing timezone uses the reference timezone or UTC. Jiff resolves the target
/// date's offset, including historical rules, and selects the earlier occurrence
/// during a fold. In a gap, a date with an explicit clock keeps the entered clock and
/// the offset before the transition. A date that inherits the clock moves forward
/// through the gap.
///
/// # Epoch timestamps
///
/// Bare numbers of at least `100000000` are epoch seconds. Prefix a smaller or signed
/// timestamp with `@` to select epoch seconds explicitly, as in `@0` and `@-1000`.
/// A signed timestamp followed by a raw offset such as `1745582210 +0200` also names an
/// exact instant, with or without `@`. This includes small timestamps.
/// Epoch timestamps without an offset use UTC.
/// See [`parse_header()`] for parsing an existing commit signature.
///
/// # Relative dates
///
/// With `now`, incomplete dates and expressions such as `last Friday at noon`,
/// `6am yesterday`, and `2 days 3 hours ago` use the reference timezone. `today`
/// keeps an explicitly assigned clock or selects midnight. `never` resets to the Unix
/// epoch and can be used by itself without a reference. A named clock selects its
/// latest occurrence if the day is still unspecified. An explicit clock can be later
/// today. A dot after a clock may introduce a count, as in `12:34:56.3.days.ago`.
///
/// Two-component numeric dates infer a year. When both orderings are possible,
/// an ordering within ten days of the reference date can take precedence over a later one.
/// Git's approximate `2008-02` spelling supplies a year and day in the reference month.
/// Counts apply in input order and can touch their units, as in `2days3hours`.
/// Seconds through weeks are fixed durations. Months and years constrain the day to
/// the target month. Weekdays select a strictly previous occurrence on the local
/// calendar and retain the local clock across DST. Expressions like `1 hour from now`
/// that use `from now` to request future time are rejected.
///
/// # Compatibility
///
/// Civil dates and offsets use Jiff's range, which includes dates before 1970 and
/// offsets with seconds. Invalid calendar dates, malformed offsets and clocks, and
/// leap seconds are rejected. Calendar dates with an explicit year and clock are
/// independent of the wall clock. See the crate documentation for further differences.
pub fn parse(input: &str, now: Option<ZonedDateTime>) -> Result<Time> {
    let original = input;
    let input = input.trim();
    let invalid = || validation("Invalid Git date").with_input(original.as_bytes());

    if let Some(time) = raw::parse_raw(input.strip_prefix('@').unwrap_or(input))
        .transpose()
        .or_raise(invalid)?
    {
        return Ok(time);
    }
    if let Some(epoch) = input.strip_prefix('@') {
        let seconds = epoch.parse::<SecondsSinceUnixEpoch>().or_raise(invalid)?;
        return Ok(Time::new(seconds, 0));
    }
    if let Ok(seconds) = input.parse::<SecondsSinceUnixEpoch>()
        && seconds >= 100_000_000
    {
        return Ok(Time::new(seconds, 0));
    }
    if input.eq_ignore_ascii_case("never") {
        let offset = now
            .as_ref()
            .map_or(0, |now| now.time_zone().to_offset(Timestamp::UNIX_EPOCH).seconds());
        return Ok(Time::new(0, offset));
    }
    if input.contains(['\n', '\r', '\0', '[', ']']) {
        bail!(invalid());
    }
    if let Some(time) = git::absolute(input, now.as_ref()).or_raise(invalid)? {
        return Ok(time);
    }
    relative::parse(input, now)?.ok_or_raise(|| validation("Unknown date format").with_input(original.as_bytes()))
}

/// Parse the date from a commit header, such as `1745582210 +0200`.
///
/// Only the first timestamp and timezone are used; trailing fields are ignored, as in Git's identity reader.
/// A missing or malformed timezone defaults to `0`. To detect noncanonical input, serialize the return
/// value and compare it with `input`.
pub fn parse_header(input: &str) -> Option<Time> {
    pub enum Sign {
        Plus,
        Minus,
    }
    fn parse_offset(offset: &str) -> Option<OffsetInSeconds> {
        if (offset.len() != 5) && (offset.len() != 7) {
            return None;
        }
        let sign = match offset.get(..1)? {
            "-" => Some(Sign::Minus),
            "+" => Some(Sign::Plus),
            _ => None,
        }?;
        if offset.as_bytes().get(1).is_some_and(|b| !b.is_ascii_digit()) {
            return None;
        }
        let hours: i32 = offset.get(1..3)?.parse().ok()?;
        let minutes: i32 = offset.get(3..5)?.parse().ok()?;
        let offset_seconds: i32 = if offset.len() == 7 {
            offset.get(5..7)?.parse().ok()?
        } else {
            0
        };
        let mut offset_in_seconds = hours * 3600 + minutes * 60 + offset_seconds;
        if matches!(sign, Sign::Minus) {
            offset_in_seconds *= -1;
        }
        Some(offset_in_seconds)
    }

    let mut split = input.split_whitespace();
    let seconds = split.next()?;
    let offset = split.next().unwrap_or_default();
    if seconds.contains(':') || offset.contains(':') {
        return None;
    }
    let seconds = match seconds.parse::<SecondsSinceUnixEpoch>() {
        Ok(s) => s,
        Err(_err) => {
            // Inefficient, but it's not the common case.
            let first_digits: String = seconds.chars().take_while(char::is_ascii_digit).collect();
            first_digits.parse().ok()?
        }
    };
    let offset = parse_offset(offset).unwrap_or_default();
    let time = Time { seconds, offset };
    Some(time)
}
