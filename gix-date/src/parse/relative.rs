use gix_error::{OptionExt, Result, ResultExt, bail, message, validation};
use jiff::{SignedDuration, Span, Timestamp, ZonedDateTime, civil};

use super::git::{Clock, DateParts, Token, Tokens, meridian, month_name, parse_offset, weekday};
use crate::Time;

pub(super) fn parse(input: &str, now: Option<ZonedDateTime>) -> Result<Option<Time>> {
    let Some(now) = now else { return Ok(None) };
    let has_comment = input.contains(['(', ')']);
    let mut date = Fields::from(now);
    (date.year, date.month, date.day) = (None, None, -1);
    let (mut pending, mut touched, mut explicit_clock) = (None, false, false);
    let mut iso_clock = false;
    let mut tokens = Tokens(input);
    while let Some(token) = tokens.next() {
        match token {
            Token::UnmatchedComment => bail!(validation("Unmatched date comment delimiter")),
            Token::Number(number) => {
                touched = true;
                date.pending_number(&mut pending)?;
                if let Some((clock, count)) = tokens.clock(number, iso_clock)? {
                    if tokens.next_word().and_then(meridian).is_some() {
                        clock.check_meridian_hour()?;
                    }
                    date.set_clock(clock);
                    iso_clock = false;
                    explicit_clock = true;
                    pending = count
                        .map(str::parse::<i64>)
                        .transpose()
                        .or_raise(|| validation("Relative clock count is out of range"))?;
                    continue;
                }
                if iso_clock {
                    bail!(validation("Invalid ISO clock after T"));
                }
                let parts = if let Some(parts) = tokens.date(number, Some(date.zoned.date()))? {
                    parts
                } else {
                    let value = number
                        .parse::<i64>()
                        .or_raise(|| validation("Date number is out of range"))?;
                    if number.len() != 8 || tokens.0.trim().is_empty() || tokens.next_word().is_some_and(is_unit) {
                        pending = Some(value);
                        continue;
                    }
                    DateParts::compact(value)?
                };
                if has_comment {
                    bail!(validation("Unsupported annotation on numeric date"));
                }
                date.year = parts.year.or(date.year);
                date.month = parts.month.or(date.month);
                date.set_day(parts.day);
                if parts.year.is_some() && parts.month.is_some() {
                    iso_clock = tokens.take_attached_iso_separator()?;
                }
            }
            // Like Git's approxidate, inherit the reference timezone for incomplete dates.
            Token::Offset(value) => {
                parse_offset(value)?;
            }
            Token::Word(word) => {
                tokens.reject_future_direction(word)?;
                if let Some(month) = month_name(word) {
                    date.month = Some(month);
                    if !date.explicit_day {
                        date.day = -1;
                    }
                } else if word.eq_ignore_ascii_case("t") && date.year.is_some() && date.month.is_some() && date.day > 0
                {
                    tokens.require_clock()?;
                    iso_clock = true;
                } else if let Some(pm) = meridian(word) {
                    if let Some(hour) = pending.take() {
                        if !(1..=12).contains(&hour) {
                            bail!(validation("AM/PM hours must lie in 1..=12"));
                        }
                        date.set_clock(civil::Time::constant(hour as i8, 0, 0, 0).into());
                    }
                    date.clock = date.clock.meridian(pm);
                    explicit_clock = true;
                } else if let Some(special) = special(word) {
                    match special {
                        Special::Clock(hour) => {
                            date.pending_number(&mut pending)?;
                            if date.day < 0 && date.clock.time.hour() < hour {
                                date.day = -2;
                            }
                            date.clock = civil::Time::constant(hour, 0, 0, 0).into();
                            explicit_clock = true;
                        }
                        Special::Today => {
                            pending = None;
                            date.clear_previous_day();
                            if !explicit_clock {
                                date.clock = civil::Time::MIN.into();
                            }
                            date = date.update(0)?.into();
                        }
                        Special::Now | Special::Yesterday => {
                            pending = None;
                            let seconds = if matches!(special, Special::Yesterday) {
                                86400
                            } else {
                                0
                            };
                            date = date.update(seconds)?.into();
                        }
                        Special::Never => {
                            pending = None;
                            explicit_clock = false;
                            date = Timestamp::UNIX_EPOCH
                                .to_zoned_datetime(date.zoned.time_zone().clone())
                                .into();
                        }
                    }
                } else if let Some(count) = count_word(word) {
                    pending.get_or_insert(count);
                } else if let Some((name, unit)) = unit(word) {
                    let Some(count) = pending.take() else { continue };
                    if count != 0 {
                        date.clear_previous_day();
                        date = date.subtract(name, unit, count)?.into();
                    }
                } else {
                    continue;
                }
                touched = true;
            }
        }
    }
    if !touched {
        return Ok(None);
    }
    date.pending_number(&mut pending)?;
    let zoned = date.update(0)?;
    Ok(Some(Time::new(zoned.timestamp().as_second(), zoned.offset().seconds())))
}

#[derive(Clone, Copy)]
enum Special {
    Clock(i8),
    Today,
    Yesterday,
    Now,
    Never,
}

pub(super) fn is_special(word: &str) -> bool {
    special(word).is_some()
}

fn special(word: &str) -> Option<Special> {
    const SPECIALS: &[(&str, Special)] = &[
        ("midnight", Special::Clock(0)),
        ("noon", Special::Clock(12)),
        ("tea", Special::Clock(17)),
        ("yesterday", Special::Yesterday),
        ("today", Special::Today),
        ("now", Special::Now),
        ("never", Special::Never),
    ];
    SPECIALS
        .iter()
        .find_map(|(name, value)| word.eq_ignore_ascii_case(name).then_some(*value))
}

fn count_word(input: &str) -> Option<i64> {
    const NAMES: &[&str] = &[
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
    ];
    NAMES
        .iter()
        .position(|name| input.eq_ignore_ascii_case(name))
        .map(|pos| pos as i64)
        .or_else(|| input.eq_ignore_ascii_case("last").then_some(1))
}

enum Unit {
    Seconds(i64),
    Months(i64),
    Weekday(i8),
}

pub(super) fn is_unit(word: &str) -> bool {
    unit(word).is_some()
}

fn unit(word: &str) -> Option<(&str, Unit)> {
    if let Some(day) = weekday(word) {
        return Some((word, Unit::Weekday(day)));
    }
    let singular = word.strip_suffix(['s', 'S']).unwrap_or(word);
    const DURATIONS: &[(&str, i64)] = &[
        ("second", 1),
        ("minute", 60),
        ("hour", 3600),
        ("day", 86400),
        ("week", 7 * 86400),
    ];
    if let Some((name, seconds)) = DURATIONS.iter().find(|(name, _)| singular.eq_ignore_ascii_case(name)) {
        return Some((name, Unit::Seconds(*seconds)));
    }
    if singular.eq_ignore_ascii_case("month") {
        Some(("month", Unit::Months(1)))
    } else {
        singular
            .eq_ignore_ascii_case("year")
            .then_some(("year", Unit::Months(12)))
    }
}

struct Fields {
    year: Option<i16>,
    month: Option<i8>,
    // -1 leaves the day unspecified; -2 selects the previous day when only a named clock was set.
    day: i8,
    explicit_day: bool,
    clock: Clock,
    // Keep the last instant, including which side of a timezone fold it was on.
    zoned: ZonedDateTime,
}

impl From<ZonedDateTime> for Fields {
    fn from(zoned: ZonedDateTime) -> Self {
        Self {
            year: Some(zoned.year()),
            month: Some(zoned.month()),
            day: zoned.day(),
            explicit_day: false,
            clock: zoned.time().into(),
            zoned,
        }
    }
}

impl Fields {
    fn set_day(&mut self, day: i8) {
        self.day = day;
        self.explicit_day = true;
    }

    fn clear_previous_day(&mut self) {
        if self.day == -2 {
            self.day = -1;
        }
    }

    fn set_clock(&mut self, clock: Clock) {
        self.clear_previous_day();
        self.clock = clock;
    }

    fn pending_number(&mut self, pending: &mut Option<i64>) -> Result<()> {
        let Some(number) = pending.take() else { return Ok(()) };
        if self.day < 0 && (1..32).contains(&number) {
            self.set_day(number as i8);
        } else if self.month.is_none() && (1..13).contains(&number) {
            self.month = Some(number as i8);
        } else if self.year.is_none() {
            self.year = match number {
                100..=9999 => Some(number as i16),
                70..=99 => Some(number as i16 + 1900),
                1..=69 => Some(number as i16 + 2000),
                0 if self.day > 0 && self.month.is_some() => Some(2000),
                _ => bail!(validation("Number is not a supported calendar year")),
            };
        } else {
            bail!(validation("Unused number after complete calendar fields"));
        }
        Ok(())
    }

    fn update(&self, seconds: i64) -> Result<ZonedDateTime> {
        let month = self.month.unwrap_or(self.zoned.month());
        let year = self
            .year
            .unwrap_or_else(|| self.zoned.year() - i16::from(month > self.zoned.month()));
        let month_start = civil::Date::new(year, month, 1)
            .or_raise(|| message!("Date lies out of range: {year}-{month:02}").validation())?;
        let day = if self.day < 0 {
            self.zoned.day().min(month_start.days_in_month())
        } else {
            self.day
        };
        let mut date = month_start
            .with()
            .day(day)
            .build()
            .or_raise(|| message!("Invalid calendar date: {year}-{month:02}-{day:02}").validation())?;
        if seconds == 0 && self.day == -2 {
            date = date
                .yesterday()
                .or_raise(|| validation("Previous local day is out of range"))?;
        }
        let datetime = self
            .clock
            .on(date)
            .or_raise(|| validation("Clock rollover lies out of range"))?;
        let zone = self.zoned.time_zone();
        let timestamp = if datetime == self.zoned.datetime() {
            self.zoned.timestamp()
        } else {
            zone.to_ambiguous_timestamp(datetime)
                .compatible()
                .or_raise(|| validation("Could not convert date to a point in time"))?
        };
        let timestamp = timestamp
            .checked_sub(SignedDuration::from_secs(seconds))
            .or_raise(|| validation("Relative date is out of range"))?;
        Ok(timestamp.to_zoned_datetime(zone.clone()))
    }

    fn subtract(&self, unit_name: &str, unit: Unit, count: i64) -> Result<ZonedDateTime> {
        let err = || message!("Couldn't parse span from '{unit_name} {count}'").validation();
        let span = match unit {
            Unit::Seconds(factor) => {
                let seconds = count.checked_mul(factor).ok_or_raise(err)?;
                return self.update(seconds).or_raise(err);
            }
            Unit::Weekday(weekday) => {
                let zoned = self.update(0)?;
                let previous =
                    (i64::from(zoned.weekday().to_sunday_zero_offset()) - i64::from(weekday) - 1).rem_euclid(7) + 1;
                let days = (count - 1)
                    .checked_mul(7)
                    .and_then(|weeks| weeks.checked_add(previous))
                    .ok_or_raise(err)?;
                return zoned
                    .datetime()
                    .checked_sub(Span::new().try_days(days).or_raise(err)?)
                    .or_raise(err)?
                    .to_zoned_datetime(zoned.time_zone().clone())
                    .or_raise(err);
            }
            Unit::Months(factor) => Span::new()
                .try_months(count.checked_mul(factor).ok_or_raise(err)?)
                .or_raise(err)?,
        };
        let zoned = self.update(0)?;
        zoned
            .datetime()
            .checked_sub(span)
            .or_raise(err)?
            .to_zoned_datetime(zoned.time_zone().clone())
            .or_raise(err)
    }
}
