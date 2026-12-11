//! The token grammar shared by Git's parse_date_basic() and approxidate() in date.c.

use gix_error::{OptionExt, Result, ResultExt, bail, validation};
use jiff::{
    ZonedDateTime,
    civil::{Date, DateTime, Time as CivilTime},
    fmt::strtime,
    tz::{AmbiguousOffset, Offset, TimeZone},
};

use crate::Time;

pub(super) fn absolute(input: &str, now: Option<&ZonedDateTime>) -> Result<Option<Time>> {
    let (mut year, mut month, mut day) = (None, None, None);
    let (mut clock, mut offset, mut epoch) = (None::<Clock>, None, None);
    let (mut iso_clock, mut compact_date, mut numeric_date) = (false, false, false);
    let mut relative_hint = false;
    let mut tokens = Tokens(input);
    while let Some(token) = tokens.next() {
        match token {
            Token::UnmatchedComment => bail!(validation("Unmatched date comment delimiter")),
            Token::Word(word) => {
                tokens.reject_future_direction(word)?;
                if let Some(value) = month_name(word) {
                    month = Some(value);
                } else if let Some(value) = named_offset(word) {
                    offset.get_or_insert(value);
                } else if let Some(pm) = meridian(word) {
                    let Some(value) = clock else { return Ok(None) };
                    value.check_meridian_hour()?;
                    clock = Some(value.meridian(pm));
                } else if super::relative::is_special(word) {
                    relative_hint = true;
                } else if word.eq_ignore_ascii_case("t") && year.is_some() && month.is_some() && day.is_some() {
                    tokens.require_clock()?;
                    iso_clock = true;
                }
            }
            Token::Offset(value) => offset = Some(parse_offset(value)?),
            Token::Number(digits) => {
                if !iso_clock && let Some(date) = tokens.date(digits, None)? {
                    if date.year.is_none() {
                        return Ok(None);
                    }
                    (year, month, day) = (date.year, date.month, Some(date.day));
                    numeric_date = true;
                    iso_clock = tokens.take_attached_iso_separator()?;
                    continue;
                }
                // A duration takes precedence over an epoch or compact clock guess. A weekday
                // can also follow an ordinary date field, as in `14 Thursday Feb 2008`.
                if !iso_clock
                    && !tokens.0.starts_with(':')
                    && tokens.next_word().is_some_and(|word| {
                        super::relative::is_unit(word) && (weekday(word).is_none() || digits.len() >= 9)
                    })
                {
                    relative_hint = true;
                    continue;
                }
                let compact_clock = iso_clock || digits.len() == 6 || (numeric_date && clock.is_none());
                if let Some((value, count)) = tokens.clock(digits, compact_clock)? {
                    if count.is_some() {
                        return Ok(None);
                    }
                    clock = Some(value);
                    iso_clock = false;
                    continue;
                }
                if iso_clock {
                    bail!(validation("Invalid ISO clock after T"));
                }
                let number = digits
                    .parse::<i64>()
                    .or_raise(|| validation("Date number is out of range"))?;
                if number >= 100_000_000 && year.is_none() && month.is_none() && day.is_none() && clock.is_none() {
                    epoch = Some(number);
                } else if digits.len() == 8 {
                    let date = DateParts::compact(number)?;
                    (year, month, day) = (date.year, date.month, Some(date.day));
                    compact_date = true;
                    numeric_date = true;
                    iso_clock = tokens.take_attached_iso_separator()?;
                } else if digits.len() == 4 {
                    if number <= 1400 && (epoch.is_some() || year.is_some()) {
                        // Git also recognizes unsigned HHMM when a year or an epoch is already known.
                        let minutes = number % 100;
                        if minutes >= 60 {
                            bail!(validation("Invalid timezone minutes"));
                        }
                        offset.get_or_insert(
                            Offset::from_seconds((number / 100 * 3600 + minutes * 60) as i32).or_error()?,
                        );
                    } else if year.replace(number as i16).is_some() {
                        return Ok(None);
                    }
                } else if digits.len() <= 2 && (1..=31).contains(&number) && day.is_none() {
                    day = Some(number as i8);
                } else if digits.len() == 2 && year.is_none() && (day.is_some() || number >= 70) {
                    year = calendar_year(digits);
                } else if digits.len() <= 2 && (1..=12).contains(&number) && month.is_none() {
                    month = Some(number as i8);
                } else {
                    return Ok(None);
                }
            }
        }
    }
    if let Some(seconds) = epoch {
        return Ok(Some(Time::new(seconds, offset.unwrap_or(Offset::UTC).seconds())));
    }
    let (Some(year), Some(month)) = (year, month) else {
        return Ok(None);
    };
    if clock.is_none() && (relative_hint || compact_date || !numeric_date) {
        return Ok(None);
    }
    if numeric_date && input.contains(['(', ')']) {
        bail!(validation("Unsupported annotation on numeric date"));
    }
    // A textual month and year with a clock default to the first, instead of Git's unset day.
    let date = Date::new(year, month, day.unwrap_or(1)).or_raise(|| validation("Invalid calendar date"))?;
    let utc = TimeZone::UTC;
    let zone = now.map_or(&utc, ZonedDateTime::time_zone);
    if let Some(clock) = clock {
        let datetime = clock.on(date)?;
        let offset = offset.unwrap_or_else(|| match zone.to_ambiguous_timestamp(datetime).offset() {
            AmbiguousOffset::Unambiguous { offset } => offset,
            AmbiguousOffset::Gap { before, .. } | AmbiguousOffset::Fold { before, .. } => before,
        });
        // Keep the entered clock and the corresponding offset even in a gap.
        let timestamp = offset.to_timestamp(datetime).or_error()?;
        return Ok(Some(Time::new(timestamp.as_second(), offset.seconds())));
    }
    let clock = now.map_or(CivilTime::MIN, ZonedDateTime::time);
    let datetime = date.at(clock.hour(), clock.minute(), clock.second(), 0);
    let zoned = datetime
        .to_zoned_datetime(offset.map_or_else(|| zone.clone(), Offset::to_time_zone))
        .or_error()?;
    Ok(Some(Time::new(zoned.timestamp().as_second(), zoned.offset().seconds())))
}

pub(super) enum Token<'a> {
    Word(&'a str),
    Number(&'a str),
    Offset(&'a str),
    UnmatchedComment,
}

#[derive(Clone, Copy)]
pub(super) struct Tokens<'a>(pub(super) &'a str);

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            self.0 = self
                .0
                .trim_start_matches(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '+' | '-' | '(' | ')'));
            match *self.0.as_bytes().first()? {
                b'0'..=b'9' => return Some(Token::Number(self.take(u8::is_ascii_digit))),
                b'a'..=b'z' | b'A'..=b'Z' => return Some(Token::Word(self.take(u8::is_ascii_alphabetic))),
                b'(' if self.skip_comment() => {}
                b'(' => return Some(Token::UnmatchedComment),
                b')' => {
                    self.0 = &self.0[1..];
                    return Some(Token::UnmatchedComment);
                }
                _ => {
                    let input = self.0;
                    self.take(|b| matches!(b, b'+' | b'-'));
                    self.0 = self.0.trim_start();
                    if !self.take(|b| b.is_ascii_digit() || *b == b':').is_empty() {
                        return Some(Token::Offset(&input[..input.len() - self.0.len()]));
                    }
                }
            }
        }
    }
}

impl<'a> Tokens<'a> {
    fn skip_comment(&mut self) -> bool {
        let mut depth = 0;
        let mut bytes = self.0.bytes().enumerate();
        while let Some((index, byte)) = bytes.next() {
            match byte {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        self.0 = &self.0[index + 1..];
                        return true;
                    }
                }
                b'\\' => {
                    bytes.next();
                }
                _ => {}
            }
        }
        self.0 = "";
        false
    }

    fn take(&mut self, predicate: impl FnMut(&u8) -> bool) -> &'a str {
        let len = self.0.as_bytes().iter().copied().take_while(predicate).count();
        let (word, rest) = self.0.split_at(len);
        self.0 = rest;
        word
    }

    pub(super) fn next_word(mut self) -> Option<&'a str> {
        match self.next()? {
            Token::Word(word) => Some(word),
            _ => None,
        }
    }

    pub(super) fn require_clock(self) -> Result<()> {
        if !self.0.trim_start().as_bytes().first().is_some_and(u8::is_ascii_digit) {
            bail!(validation("Missing ISO clock after T"));
        }
        Ok(())
    }

    pub(super) fn take_attached_iso_separator(&mut self) -> Result<bool> {
        let Some(rest) = self.0.strip_prefix(['T', 't']) else {
            return Ok(false);
        };
        self.0 = rest;
        self.require_clock()?;
        Ok(true)
    }

    pub(super) fn reject_future_direction(self, word: &str) -> Result<()> {
        if word.eq_ignore_ascii_case("from") && self.next_word().is_some_and(|word| word.eq_ignore_ascii_case("now")) {
            bail!(validation("Future relative dates are unsupported"));
        }
        Ok(())
    }

    /// A delimiter belongs to a numeric field only when it immediately precedes a digit.
    fn number_after(&mut self, separator: u8) -> Option<&'a str> {
        let [first, second, ..] = self.0.as_bytes() else {
            return None;
        };
        if *first != separator || !second.is_ascii_digit() {
            return None;
        }
        self.0 = &self.0[1..];
        Some(self.take(u8::is_ascii_digit))
    }

    /// Parse Git's numeric dates, keeping the calendar together in both passes.
    pub(super) fn date(&mut self, first: &str, reference: Option<Date>) -> Result<Option<DateParts>> {
        let Some(separator @ (b'-' | b'/' | b'.')) = self.0.as_bytes().first().copied() else {
            return Ok(None);
        };
        let mut end = *self;
        let Some(second) = end.number_after(separator) else {
            return Ok(None);
        };
        let third = end.number_after(separator);
        if third.is_none() && (first.len() >= 4 || second.len() >= 4) {
            // Approxidate reads `2008-02` as a year and day in the reference month.
            if reference.is_some()
                && separator == b'-'
                && first.len() == 4
                && second.len() <= 2
                && let Ok(day @ 1..=31) = second.parse::<i8>()
                && !end.0.starts_with(':')
            {
                *self = end;
                return Ok(Some(DateParts {
                    year: calendar_year(first),
                    month: None,
                    day,
                }));
            }
            return Ok(None);
        }
        if matches!(end.0.as_bytes().first(), Some(b'/' | b'.')) || (third.is_none() && end.0.starts_with('-')) {
            bail!(validation("Invalid numeric date separators"));
        }
        let parts = DateParts::parse(first, second, third, separator, reference)
            .ok_or_raise(|| validation("Invalid numeric date"))?;
        *self = end;
        Ok(Some(parts))
    }

    pub(super) fn clock(&mut self, digits: &str, compact: bool) -> Result<Option<(Clock, Option<&'a str>)>> {
        let (hour, minute, second) = if self.0.starts_with(':') {
            let minute = self
                .number_after(b':')
                .ok_or_raise(|| validation("Missing clock minutes"))?;
            let second = if self.0.starts_with(':') {
                self.number_after(b':')
                    .ok_or_raise(|| validation("Missing clock seconds"))?
            } else {
                "0"
            };
            if self.0.starts_with(':') {
                bail!(validation("Too many clock components"));
            }
            (digits, minute, second)
        } else if compact {
            match digits.len() {
                2 => (digits, "0", "0"),
                4 => (&digits[..2], &digits[2..], "0"),
                6 => (&digits[..2], &digits[2..4], &digits[4..]),
                _ => return Ok(None),
            }
        } else {
            return Ok(None);
        };
        let fraction = if self.0.starts_with('.') {
            Some(
                self.number_after(b'.')
                    .ok_or_raise(|| validation("Missing fractional seconds"))?,
            )
        } else {
            None
        };
        let count = fraction.filter(|_| self.next_word().is_some_and(super::relative::is_unit));
        if fraction.is_some() && count.is_none() {
            let attached = self
                .0
                .chars()
                .next()
                .filter(|c| !c.is_whitespace() && !matches!(c, '+' | '-' | '(' | ','));
            if attached.is_some_and(|c| !c.is_ascii_alphabetic())
                || attached.is_some()
                    && !self
                        .next_word()
                        .is_some_and(|word| named_offset(word).is_some() || meridian(word).is_some())
            {
                bail!(validation("Invalid fractional seconds"));
            }
        }
        let component = |digits: &str| {
            digits
                .parse::<i8>()
                .or_raise(|| validation("Clock component is out of range"))
        };
        let (hour, minute, second) = (component(hour)?, component(minute)?, component(second)?);
        let end_of_day = hour == 24
            && minute == 0
            && second == 0
            && fraction.is_none_or(|digits| count.is_some() || digits.bytes().all(|b| b == b'0'));
        let time = CivilTime::new(if end_of_day { 0 } else { hour }, minute, second, 0)
            .or_raise(|| validation("Invalid clock"))?;
        Ok(Some((Clock { time, end_of_day }, count)))
    }
}

pub(super) struct DateParts {
    pub(super) year: Option<i16>,
    pub(super) month: Option<i8>,
    pub(super) day: i8,
}

impl DateParts {
    pub(super) fn compact(number: i64) -> Result<Self> {
        let date = Date::new(
            (number / 10_000) as i16,
            (number / 100 % 100) as i8,
            (number % 100) as i8,
        )
        .or_raise(|| validation("Invalid compact calendar date"))?;
        Ok(Self {
            year: Some(date.year()),
            month: Some(date.month()),
            day: date.day(),
        })
    }

    fn parse(first: &str, second: &str, third: Option<&str>, separator: u8, reference: Option<Date>) -> Option<Self> {
        let a: i16 = first.parse().ok()?;
        let b: i16 = second.parse().ok()?;
        if let Some(third) = third {
            let c: i16 = third.parse().ok()?;
            let (year, m, d) = if first.len() == 4 || a > 31 {
                (calendar_year(first)?, b, c)
            } else if separator == b'.' {
                (calendar_year(third)?, b, a)
            } else {
                (calendar_year(third)?, a, b)
            };
            let candidate = |month: i16, day: i16| Date::new(year, month.try_into().ok()?, day.try_into().ok()?).ok();
            let date = candidate(m, d).or_else(|| {
                // An ISO year-month-day spelling has a fixed field order.
                (separator != b'-' || first.len() != 4)
                    .then(|| candidate(d, m))
                    .flatten()
            })?;
            return Some(Self {
                year: Some(year),
                month: Some(date.month()),
                day: date.day(),
            });
        }

        let (m, d) = if separator == b'.' { (b, a) } else { (a, b) };
        let candidate = |month: i16, day: i16| {
            ((1..=12).contains(&month) && (1..=31).contains(&day)).then_some(Self {
                year: None,
                month: Some(month as i8),
                day: day as i8,
            })
        };
        let (preferred, other) = (candidate(m, d), candidate(d, m));
        if let (Some(reference), Some(preferred_date), Some(other_date)) = (reference, &preferred, &other) {
            // Git tries the other ordering if the inferred date is more than ten days ahead.
            let limit = reference.saturating_add(jiff::Span::new().days(10));
            let is_near = |date: &Self| {
                date.month
                    .is_some_and(|month| Date::new(reference.year(), month, date.day).is_ok_and(|date| date <= limit))
            };
            if !is_near(preferred_date) && is_near(other_date) {
                return other;
            }
        }
        preferred.or(other)
    }
}

fn calendar_year(digits: &str) -> Option<i16> {
    let year = digits.parse().ok()?;
    match (digits.len(), year) {
        (4, year) => Some(year),
        (_, 0..=69) => Some(2000 + year),
        (_, 70..=99) => Some(1900 + year),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Clock {
    pub(super) time: CivilTime,
    end_of_day: bool,
}

impl From<CivilTime> for Clock {
    fn from(time: CivilTime) -> Self {
        Clock {
            time,
            end_of_day: false,
        }
    }
}

impl Clock {
    pub(super) fn on(self, date: Date) -> Result<DateTime> {
        let date = if self.end_of_day {
            date.tomorrow().or_error()?
        } else {
            date
        };
        Ok(date.to_datetime(self.time))
    }

    pub(super) fn check_meridian_hour(self) -> Result<()> {
        if !(1..=12).contains(&self.time.hour()) {
            bail!(validation("AM/PM hours must lie in 1..=12"));
        }
        Ok(())
    }

    pub(super) fn meridian(self, pm: bool) -> Self {
        CivilTime::constant(
            self.time.hour() % 12 + if pm { 12 } else { 0 },
            self.time.minute(),
            self.time.second(),
            self.time.subsec_nanosecond(),
        )
        .into()
    }
}

pub(super) fn meridian(word: &str) -> Option<bool> {
    if word.eq_ignore_ascii_case("am") {
        Some(false)
    } else {
        word.eq_ignore_ascii_case("pm").then_some(true)
    }
}

fn name_prefix(word: &str, name: &str) -> bool {
    name.get(..word.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(word))
}

pub(super) fn month_name(word: &str) -> Option<i8> {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    (word.len() >= 3)
        .then(|| MONTHS.iter().position(|name| name_prefix(word, name)))
        .flatten()
        .map(|index| index as i8 + 1)
}

pub(super) fn weekday(word: &str) -> Option<i8> {
    const WEEKDAYS: [&str; 7] = [
        "Sundays",
        "Mondays",
        "Tuesdays",
        "Wednesdays",
        "Thursdays",
        "Fridays",
        "Saturdays",
    ];
    (word.len() >= 3)
        .then(|| WEEKDAYS.iter().position(|name| name_prefix(word, name)))
        .flatten()
        .map(|index| index as i8)
}

fn named_offset(word: &str) -> Option<Offset> {
    // Preserve Git's prefix order and also accept RFC 2822's UT.
    const ZONES: &[(&str, i8)] = &[
        ("IDLW", -12),
        ("NT", -11),
        ("CAT", -10),
        ("HST", -10),
        ("HDT", -9),
        ("YST", -9),
        ("YDT", -8),
        ("PST", -8),
        ("PDT", -7),
        ("MST", -7),
        ("MDT", -6),
        ("CST", -6),
        ("CDT", -5),
        ("EST", -5),
        ("EDT", -4),
        ("AST", -3),
        ("ADT", -2),
        ("WAT", -1),
        ("GMT", 0),
        ("UTC", 0),
        ("UT", 0),
        ("Z", 0),
        ("WET", 0),
        ("BST", 1),
        ("CET", 1),
        ("MET", 1),
        ("MEWT", 1),
        ("MEST", 2),
        ("CEST", 2),
        ("MESZ", 2),
        ("FWT", 1),
        ("FST", 2),
        ("EET", 2),
        ("EEST", 3),
        ("WAST", 7),
        ("WADT", 8),
        ("CCT", 8),
        ("JST", 9),
        ("EAST", 10),
        ("EADT", 11),
        ("GST", 10),
        ("NZT", 12),
        ("NZST", 12),
        ("NZDT", 13),
        ("IDLE", 12),
    ];
    ZONES
        .iter()
        .find(|(name, _)| (word.len() >= 3 || word.len() == name.len()) && name_prefix(word, name))
        .map(|(_, hours)| Offset::constant(*hours))
}

pub(super) fn parse_offset(value: &str) -> Result<Offset> {
    if !value
        .strip_prefix(['+', '-'])
        .is_some_and(|digits| digits.bytes().all(|b| b.is_ascii_digit() || b == b':'))
    {
        bail!(validation("Invalid timezone offset"));
    }
    let format = match value.len() {
        3 => "%:::z",
        _ if value.contains(':') => "%:z",
        _ => "%z",
    };
    strtime::parse(format, value)
        .or_raise(|| validation("Invalid timezone offset"))?
        .offset()
        .ok_or_raise(|| validation("Missing timezone offset"))
}
