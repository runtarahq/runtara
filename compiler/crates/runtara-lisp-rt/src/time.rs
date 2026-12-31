// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `runtara.time`: pure, timezone-aware date functions on instants.
//!
//! An instant is an `i64` of epoch milliseconds, UTC. A zone is a string: an
//! IANA name (`"Europe/Warsaw"`), `"UTC"`/`"Z"`, or a fixed offset
//! (`"+05:30"`). Every function is deterministic: nothing here reads a clock
//! (the clock is an effect), and zone rules come only from the tz
//! database bundled into `jiff` (`tzdb-bundle-always`), never from the host's
//! `/usr/share/zoneinfo`, so the REPL, the browser validator and compiled
//! workflows agree.
//!
//! This is the only module that touches `jiff`.

use crate::error::OpError;
use crate::value::{RValue, whole_i64};
use jiff::civil::{Date, DateTime, Weekday};
use jiff::tz::{Offset, TimeZone};
use jiff::{RoundMode, Span, Timestamp, Unit, ZonedDateTime, ZonedDateTimeRound};

type R<T> = Result<T, OpError>;

fn invalid(op: &'static str, message: impl Into<String>) -> OpError {
    OpError::Invalid {
        op,
        message: message.into(),
    }
}

// ============================================================================
// Argument decoding
// ============================================================================

fn instant_arg(v: &RValue, op: &'static str) -> R<Timestamp> {
    let Some(ms) = whole_i64(v) else {
        return Err(OpError::TypeError {
            op,
            expected: "an instant (integer epoch milliseconds)",
            got: v.type_name(),
        });
    };
    Timestamp::from_millisecond(ms)
        .map_err(|_| invalid(op, format!("instant {ms} is out of range")))
}

fn int_arg(v: &RValue, op: &'static str) -> R<i64> {
    whole_i64(v).ok_or(OpError::TypeError {
        op,
        expected: "an integer",
        got: v.type_name(),
    })
}

fn as_str(v: &RValue) -> Option<&str> {
    match v {
        RValue::Str(s) => Some(s),
        _ => None,
    }
}

fn str_arg<'a>(v: &'a RValue, op: &'static str, expected: &'static str) -> R<&'a str> {
    as_str(v).ok_or(OpError::TypeError {
        op,
        expected,
        got: v.type_name(),
    })
}

/// Valid unit names accepted by `time/plus`, `time/between`, and `time/round`.
pub const UNITS: &[&str] = &[
    "millis", "seconds", "minutes", "hours", "days", "weeks", "months", "years",
];

/// Valid rounding mode names accepted by `time/round`.
pub const MODES: &[&str] = &["floor", "ceil", "half-expand"];

/// Valid field names accepted by `time/field`.
pub const FIELDS: &[&str] = &[
    "year",
    "month",
    "day",
    "hour",
    "minute",
    "second",
    "millis",
    "day-of-week",
    "day-of-year",
    "offset-seconds",
];

/// Keywords evaluate to their name (without a leading `:`).
fn keyword_arg<'a>(v: &'a RValue, op: &'static str) -> R<&'a str> {
    str_arg(v, op, "a keyword")
}

/// `"UTC"`, `"Z"`, `"+05:30"`, `"-08"`, `"+0530"`, or an IANA name.
pub fn parse_zone(name: &str) -> Option<TimeZone> {
    if name == "UTC" || name == "Z" || name == "z" {
        return Some(TimeZone::UTC);
    }
    if let Some(sign) = name.chars().next().filter(|c| *c == '+' || *c == '-') {
        let rest = &name[1..];
        let digits: String = rest.chars().filter(|c| *c != ':').collect();
        if !digits.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let (h, m) = match digits.len() {
            2 => (digits.parse::<i32>().ok()?, 0),
            4 => (
                digits[..2].parse::<i32>().ok()?,
                digits[2..].parse::<i32>().ok()?,
            ),
            _ => return None,
        };
        if rest.contains(':') && digits.len() != 4 {
            return None;
        }
        if h > 18 || m > 59 {
            return None;
        }
        let secs = (h * 3600 + m * 60) * if sign == '-' { -1 } else { 1 };
        return Offset::from_seconds(secs).ok().map(TimeZone::fixed);
    }
    TimeZone::get(name).ok()
}

fn zone_arg(v: Option<&RValue>, op: &'static str) -> R<TimeZone> {
    match v {
        None | Some(RValue::Nil) => Ok(TimeZone::UTC),
        Some(v) => {
            let name = str_arg(v, op, "a time zone string")?;
            parse_zone(name).ok_or_else(|| {
                invalid(
                    op,
                    format!("unknown time zone `{name}` (use an IANA name like \"Europe/Warsaw\", \"UTC\", or an offset like \"+05:30\")"),
                )
            })
        }
    }
}

fn ms_value(ts: Timestamp) -> RValue {
    RValue::Long(ts.as_millisecond())
}

fn zdt(ts: Timestamp, tz: &TimeZone) -> ZonedDateTime {
    ts.to_zoned_datetime(tz.clone())
}

// ============================================================================
// parse / format-iso
// ============================================================================

/// `(time/parse s)` / `(time/parse s zone)`.
pub fn parse(vals: &[RValue]) -> R<RValue> {
    const OP: &str = "time/parse";
    let Some(s) = vals.first().and_then(as_str) else {
        return Ok(RValue::Nil);
    };
    let zone = match vals.get(1) {
        None => None,
        some => Some(zone_arg(some, OP)?),
    };
    Ok(parse_str(s.trim(), zone.as_ref())
        .map(ms_value)
        .unwrap_or(RValue::Nil))
}

fn parse_str(s: &str, zone: Option<&TimeZone>) -> Option<Timestamp> {
    // Offset or `Z` present: the string says which instant it is.
    if let Ok(ts) = s.parse::<Timestamp>() {
        return Some(truncate_to_ms(ts));
    }
    // Date-only (`yyyy-MM-dd`): midnight in the zone (UTC by default).
    // `Date`'s parser also accepts a full date-time and drops the time, so
    // only a bare date may take this path.
    if s.len() == 10
        && let Ok(date) = s.parse::<Date>()
    {
        let tz = zone.cloned().unwrap_or(TimeZone::UTC);
        return date.to_zoned_datetime(tz).ok().map(|z| z.timestamp());
    }
    // Offset-less local date-time: only with an explicit zone, never guessed.
    let tz = zone?;
    let normalized;
    let s = if s.len() > 10 && s.as_bytes()[10] == b' ' {
        normalized = format!("{}T{}", &s[..10], &s[11..]);
        normalized.as_str()
    } else {
        s
    };
    let dt = s.parse::<DateTime>().ok()?;
    dt.to_zoned_datetime(tz.clone())
        .ok()
        .map(|z| truncate_to_ms(z.timestamp()))
}

fn truncate_to_ms(ts: Timestamp) -> Timestamp {
    Timestamp::from_millisecond(ts.as_millisecond()).unwrap_or(ts)
}

/// `(time/format-iso ms)` / `(time/format-iso ms zone)`:
/// `yyyy-MM-dd'T'HH:mm:ss.SSS` + `Z` or the offset at that instant.
pub fn format_iso(vals: &[RValue]) -> R<RValue> {
    const OP: &str = "time/format-iso";
    let ts = instant_arg(&vals[0], OP)?;
    let tz = zone_arg(vals.get(1), OP)?;
    let z = zdt(ts, &tz);
    let mut out = String::with_capacity(29);
    push_year(&mut out, z.year());
    out.push_str(&format!(
        "-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}",
        z.month(),
        z.day(),
        z.hour(),
        z.minute(),
        z.second(),
        z.millisecond()
    ));
    push_offset(&mut out, z.offset(), true);
    Ok(RValue::Str(out.into()))
}

fn push_year(out: &mut String, year: i16) {
    if (0..=9999).contains(&year) {
        out.push_str(&format!("{year:04}"));
    } else if year < 0 {
        out.push_str(&format!("-{:04}", -(year as i32)));
    } else {
        out.push_str(&format!("+{year}"));
    }
}

/// `+05:30`; `Z` for a zero offset when `z_for_zero`.
fn push_offset(out: &mut String, offset: Offset, z_for_zero: bool) {
    let secs = offset.seconds();
    if secs == 0 && z_for_zero {
        out.push('Z');
        return;
    }
    let sign = if secs < 0 { '-' } else { '+' };
    let abs = secs.abs();
    out.push(sign);
    out.push_str(&format!("{:02}:{:02}", abs / 3600, (abs % 3600) / 60));
    if abs % 60 != 0 {
        out.push_str(&format!(":{:02}", abs % 60));
    }
}

// ============================================================================
// format (Java `DateTimeFormatter` pattern subset)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
enum PatternToken {
    Literal(String),
    Field(char, usize),
}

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

/// Supported letters and the run lengths each accepts.
fn field_supported(letter: char, count: usize) -> bool {
    match letter {
        'y' => count == 2 || count == 4,
        'M' => (1..=4).contains(&count),
        'd' | 'H' | 'h' | 'm' | 's' => count == 1 || count == 2,
        'E' => count == 3 || count == 4,
        'S' => count == 3,
        'a' => count == 1,
        'X' => count == 3,
        'V' => count == 2,
        _ => false,
    }
}

/// Tokenize a pattern, rejecting anything outside the supported subset. Used
/// both at runtime and by the parser to check literal patterns statically.
pub fn check_pattern(pattern: &str) -> Result<(), String> {
    tokenize_pattern(pattern).map(|_| ())
}

fn tokenize_pattern(pattern: &str) -> Result<Vec<PatternToken>, String> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let mut lit = String::new();
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            if chars.get(i + 1) == Some(&'\'') {
                lit.push('\'');
                i += 2;
                continue;
            }
            let mut j = i + 1;
            loop {
                match chars.get(j) {
                    None => return Err("unterminated quoted literal in pattern".to_string()),
                    Some('\'') if chars.get(j + 1) == Some(&'\'') => {
                        lit.push('\'');
                        j += 2;
                    }
                    Some('\'') => break,
                    Some(ch) => {
                        lit.push(*ch);
                        j += 1;
                    }
                }
            }
            i = j + 1;
            continue;
        }
        if c.is_ascii_alphabetic() {
            let mut n = 1;
            while chars.get(i + n) == Some(&c) {
                n += 1;
            }
            if !field_supported(c, n) {
                let run: String = std::iter::repeat_n(c, n).collect();
                return Err(format!(
                    "unsupported pattern letters `{run}`; supported: yyyy yy M MM MMM MMMM d dd EEE EEEE H HH h hh m mm s ss SSS a XXX VV, and 'quoted literals'"
                ));
            }
            if !lit.is_empty() {
                out.push(PatternToken::Literal(std::mem::take(&mut lit)));
            }
            out.push(PatternToken::Field(c, n));
            i += n;
            continue;
        }
        lit.push(c);
        i += 1;
    }
    if !lit.is_empty() {
        out.push(PatternToken::Literal(lit));
    }
    Ok(out)
}

fn render(tokens: &[PatternToken], z: &ZonedDateTime, tz_name: &str) -> String {
    let mut out = String::new();
    for tok in tokens {
        match tok {
            PatternToken::Literal(s) => out.push_str(s),
            PatternToken::Field(c, n) => match (c, n) {
                ('y', 2) => out.push_str(&format!("{:02}", (z.year() as i32).rem_euclid(100))),
                ('y', _) => push_year(&mut out, z.year()),
                ('M', 1) => out.push_str(&z.month().to_string()),
                ('M', 2) => out.push_str(&format!("{:02}", z.month())),
                ('M', 3) => out.push_str(&MONTHS[(z.month() - 1) as usize][..3]),
                ('M', _) => out.push_str(MONTHS[(z.month() - 1) as usize]),
                ('d', 1) => out.push_str(&z.day().to_string()),
                ('d', _) => out.push_str(&format!("{:02}", z.day())),
                ('E', 3) => out.push_str(&weekday_name(z.weekday())[..3]),
                ('E', _) => out.push_str(weekday_name(z.weekday())),
                ('H', 1) => out.push_str(&z.hour().to_string()),
                ('H', _) => out.push_str(&format!("{:02}", z.hour())),
                ('h', n) => {
                    let h12 = match z.hour() % 12 {
                        0 => 12,
                        h => h,
                    };
                    if *n == 1 {
                        out.push_str(&h12.to_string());
                    } else {
                        out.push_str(&format!("{h12:02}"));
                    }
                }
                ('m', 1) => out.push_str(&z.minute().to_string()),
                ('m', _) => out.push_str(&format!("{:02}", z.minute())),
                ('s', 1) => out.push_str(&z.second().to_string()),
                ('s', _) => out.push_str(&format!("{:02}", z.second())),
                ('S', _) => out.push_str(&format!("{:03}", z.millisecond())),
                ('a', _) => out.push_str(if z.hour() < 12 { "AM" } else { "PM" }),
                ('X', _) => push_offset(&mut out, z.offset(), true),
                ('V', _) => out.push_str(tz_name),
                _ => {}
            },
        }
    }
    out
}

fn weekday_name(w: Weekday) -> &'static str {
    match w {
        Weekday::Monday => "Monday",
        Weekday::Tuesday => "Tuesday",
        Weekday::Wednesday => "Wednesday",
        Weekday::Thursday => "Thursday",
        Weekday::Friday => "Friday",
        Weekday::Saturday => "Saturday",
        Weekday::Sunday => "Sunday",
    }
}

/// The zone id `VV` prints: the IANA name, `Z` for UTC, else the offset.
fn zone_id(tz: &TimeZone, requested: Option<&str>, offset: Offset) -> String {
    match requested {
        None | Some("Z" | "z") if offset.seconds() == 0 => return "Z".to_string(),
        _ => {}
    }
    if let Some(name) = tz.iana_name() {
        return name.to_string();
    }
    match requested {
        Some("UTC") => "UTC".to_string(),
        _ => {
            let mut s = String::new();
            push_offset(&mut s, offset, true);
            s
        }
    }
}

/// `(time/format ms pattern)` / `(time/format ms pattern zone)`.
pub fn format(vals: &[RValue]) -> R<RValue> {
    const OP: &str = "time/format";
    let ts = instant_arg(&vals[0], OP)?;
    let pattern = str_arg(&vals[1], OP, "a pattern string")?;
    let tokens = tokenize_pattern(pattern).map_err(|m| invalid(OP, m))?;
    let tz = zone_arg(vals.get(2), OP)?;
    let z = zdt(ts, &tz);
    let id = zone_id(&tz, vals.get(2).and_then(as_str), z.offset());
    Ok(RValue::Str(render(&tokens, &z, &id).into()))
}

// ============================================================================
// plus / between / round / field
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimeUnit {
    Millis,
    Seconds,
    Minutes,
    Hours,
    Days,
    Weeks,
    Months,
    Years,
}

impl TimeUnit {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "millis" => Self::Millis,
            "seconds" => Self::Seconds,
            "minutes" => Self::Minutes,
            "hours" => Self::Hours,
            "days" => Self::Days,
            "weeks" => Self::Weeks,
            "months" => Self::Months,
            "years" => Self::Years,
            _ => return None,
        })
    }

    /// Exact length of a fixed unit; `None` for calendar units.
    fn fixed_ms(self) -> Option<i64> {
        match self {
            Self::Millis => Some(1),
            Self::Seconds => Some(1_000),
            Self::Minutes => Some(60_000),
            Self::Hours => Some(3_600_000),
            _ => None,
        }
    }

    fn jiff(self) -> Unit {
        match self {
            Self::Millis => Unit::Millisecond,
            Self::Seconds => Unit::Second,
            Self::Minutes => Unit::Minute,
            Self::Hours => Unit::Hour,
            Self::Days => Unit::Day,
            Self::Weeks => Unit::Week,
            Self::Months => Unit::Month,
            Self::Years => Unit::Year,
        }
    }
}

const UNITS_HINT: &str = "one of :millis :seconds :minutes :hours :days :weeks :months :years";

fn unit_arg(v: &RValue, op: &'static str) -> R<TimeUnit> {
    let k = keyword_arg(v, op)?;
    TimeUnit::parse(k)
        .ok_or_else(|| invalid(op, format!("unknown unit `:{k}`; expected {UNITS_HINT}")))
}

/// `(time/plus ms n unit)` / `(time/plus ms n unit zone)`.
pub fn plus(vals: &[RValue]) -> R<RValue> {
    const OP: &str = "time/plus";
    let ts = instant_arg(&vals[0], OP)?;
    let n = int_arg(&vals[1], OP)?;
    let unit = unit_arg(&vals[2], OP)?;
    let tz = zone_arg(vals.get(3), OP)?;
    let overflow = || invalid(OP, "result is out of range");
    if let Some(unit_ms) = unit.fixed_ms() {
        let ms = n
            .checked_mul(unit_ms)
            .and_then(|d| ts.as_millisecond().checked_add(d))
            .ok_or_else(overflow)?;
        return Timestamp::from_millisecond(ms)
            .map(ms_value)
            .map_err(|_| overflow());
    }
    let n32 = i32::try_from(n).map_err(|_| overflow())?;
    let span = match unit {
        TimeUnit::Days => Span::new().try_days(n32),
        TimeUnit::Weeks => Span::new().try_weeks(n32),
        TimeUnit::Months => Span::new().try_months(n32),
        _ => {
            let years = i16::try_from(n32).map_err(|_| overflow())?;
            Span::new().try_years(years)
        }
    }
    .map_err(|_| overflow())?;
    zdt(ts, &tz)
        .checked_add(span)
        .map(|z| ms_value(z.timestamp()))
        .map_err(|_| overflow())
}

/// `(time/between a b unit)` / `(time/between a b unit zone)`: whole units
/// from `a` to `b`, truncated toward zero.
pub fn between(vals: &[RValue]) -> R<RValue> {
    const OP: &str = "time/between";
    let a = instant_arg(&vals[0], OP)?;
    let b = instant_arg(&vals[1], OP)?;
    let unit = unit_arg(&vals[2], OP)?;
    let tz = zone_arg(vals.get(3), OP)?;
    if let Some(unit_ms) = unit.fixed_ms() {
        let diff = b.as_millisecond() - a.as_millisecond();
        return Ok(RValue::Long(diff / unit_ms));
    }
    let za = zdt(a, &tz);
    let zb = zdt(b, &tz);
    let span = za
        .until((unit.jiff(), &zb))
        .map_err(|e| invalid(OP, e.to_string()))?;
    let n: i64 = match unit {
        TimeUnit::Days => span.get_days().into(),
        TimeUnit::Weeks => span.get_weeks().into(),
        TimeUnit::Months => span.get_months().into(),
        _ => span.get_years().into(),
    };
    Ok(RValue::Long(n))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Floor,
    Ceil,
    HalfExpand,
}

/// `(time/round ms unit mode)` / `(time/round ms unit mode zone)`.
pub fn round(vals: &[RValue]) -> R<RValue> {
    const OP: &str = "time/round";
    let ts = instant_arg(&vals[0], OP)?;
    let unit = unit_arg(&vals[1], OP)?;
    let mode = match keyword_arg(&vals[2], OP)? {
        "floor" => Mode::Floor,
        "ceil" => Mode::Ceil,
        "half-expand" => Mode::HalfExpand,
        other => {
            return Err(invalid(
                OP,
                format!("unknown rounding mode `:{other}`; expected :floor, :ceil or :half-expand"),
            ));
        }
    };
    let tz = zone_arg(vals.get(3), OP)?;
    let z = zdt(ts, &tz);
    let err = |e: jiff::Error| invalid(OP, e.to_string());
    let rounded = match unit {
        TimeUnit::Weeks | TimeUnit::Months | TimeUnit::Years => {
            let floor = match unit {
                TimeUnit::Weeks => {
                    let back = i32::from(z.weekday().to_monday_zero_offset());
                    z.start_of_day()
                        .and_then(|d| d.checked_sub(Span::new().days(back)))
                        .map_err(err)?
                }
                TimeUnit::Months => z
                    .first_of_month()
                    .and_then(|d| d.start_of_day())
                    .map_err(err)?,
                _ => z
                    .first_of_year()
                    .and_then(|d| d.start_of_day())
                    .map_err(err)?,
            };
            if floor.timestamp() == z.timestamp() || mode == Mode::Floor {
                floor
            } else {
                let step = match unit {
                    TimeUnit::Weeks => Span::new().weeks(1),
                    TimeUnit::Months => Span::new().months(1),
                    _ => Span::new().years(1),
                };
                let ceil = floor.checked_add(step).map_err(err)?;
                match mode {
                    Mode::Ceil => ceil,
                    _ => {
                        let to_floor =
                            z.timestamp().as_millisecond() - floor.timestamp().as_millisecond();
                        let to_ceil =
                            ceil.timestamp().as_millisecond() - z.timestamp().as_millisecond();
                        if to_ceil <= to_floor { ceil } else { floor }
                    }
                }
            }
        }
        _ => {
            let jmode = match mode {
                Mode::Floor => RoundMode::Floor,
                Mode::Ceil => RoundMode::Ceil,
                Mode::HalfExpand => RoundMode::HalfExpand,
            };
            z.round(ZonedDateTimeRound::new().smallest(unit.jiff()).mode(jmode))
                .map_err(err)?
        }
    };
    Ok(ms_value(rounded.timestamp()))
}

/// `(time/field ms k)` / `(time/field ms k zone)`.
pub fn field(vals: &[RValue]) -> R<RValue> {
    const OP: &str = "time/field";
    let ts = instant_arg(&vals[0], OP)?;
    let k = keyword_arg(&vals[1], OP)?;
    let tz = zone_arg(vals.get(2), OP)?;
    let z = zdt(ts, &tz);
    let n: i64 = match k {
        "year" => z.year().into(),
        "month" => z.month().into(),
        "day" => z.day().into(),
        "hour" => z.hour().into(),
        "minute" => z.minute().into(),
        "second" => z.second().into(),
        "millis" => z.millisecond().into(),
        "day-of-week" => z.weekday().to_monday_one_offset().into(),
        "day-of-year" => z.day_of_year().into(),
        "offset-seconds" => z.offset().seconds().into(),
        other => {
            return Err(invalid(
                OP,
                format!(
                    "unknown field `:{other}`; expected one of :year :month :day :hour :minute :second :millis :day-of-week :day-of-year :offset-seconds"
                ),
            ));
        }
    };
    Ok(RValue::Long(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A string or an integer as a language value.
    macro_rules! val {
        ($e:expr) => {
            RValue::from($e)
        };
    }

    impl From<&str> for RValue {
        fn from(s: &str) -> Self {
            RValue::Str(s.to_string().into())
        }
    }

    impl From<i64> for RValue {
        fn from(n: i64) -> Self {
            RValue::Long(n)
        }
    }

    impl From<i32> for RValue {
        fn from(n: i32) -> Self {
            RValue::Long(n.into())
        }
    }

    fn ms(s: &str) -> i64 {
        whole_i64(&parse(&[val!(s)]).unwrap()).unwrap()
    }

    #[test]
    fn parse_offsets_and_dates() {
        assert_eq!(ms("1970-01-01T00:00:00Z"), 0);
        assert_eq!(ms("2024-01-15T10:30:00Z"), 1_705_314_600_000);
        assert_eq!(ms("2024-01-15T12:30:00+02:00"), 1_705_314_600_000);
        assert_eq!(ms("2024-01-15T10:30:00.123456Z"), 1_705_314_600_123);
        assert_eq!(ms("2024-01-15"), 1_705_276_800_000);
        assert_eq!(ms("1969-12-31T23:59:59Z"), -1000);
        // Offset-less date-time is never guessed.
        assert_val!(parse(&[val!("2024-01-15T10:30:00")]).unwrap(), RValue::Nil);
        assert_val!(parse(&[val!("not a date")]).unwrap(), RValue::Nil);
        assert_val!(parse(&[RValue::Nil]).unwrap(), RValue::Nil);
        // With a zone, local date-times are read in it.
        assert_val!(
            parse(&[val!("2024-01-15 11:30"), val!("Europe/Warsaw")]).unwrap(),
            val!(1_705_314_600_000i64)
        );
    }

    #[test]
    fn parse_dst_gap_and_overlap_resolve_compatibly() {
        // 02:30 does not exist in Warsaw on 2024-03-31: shift forward to 03:30 CEST.
        let gap = parse(&[val!("2024-03-31T02:30"), val!("Europe/Warsaw")]).unwrap();
        assert_val!(gap, val!(ms("2024-03-31T03:30:00+02:00")));
        // 02:30 happens twice on 2024-10-27: the earlier (CEST) one.
        let overlap = parse(&[val!("2024-10-27T02:30"), val!("Europe/Warsaw")]).unwrap();
        assert_val!(overlap, val!(ms("2024-10-27T02:30:00+02:00")));
    }

    #[test]
    fn format_iso_and_patterns() {
        let t = val!(1_705_314_600_000i64);
        assert_val!(
            format_iso(std::slice::from_ref(&t)).unwrap(),
            val!("2024-01-15T10:30:00.000Z")
        );
        assert_val!(
            format_iso(&[t.clone(), val!("Asia/Kolkata")]).unwrap(),
            val!("2024-01-15T16:00:00.000+05:30")
        );
        assert_val!(
            format(&[t.clone(), val!("EEE, d MMM yyyy HH:mm 'at' VV")]).unwrap(),
            val!("Mon, 15 Jan 2024 10:30 at Z")
        );
        assert_val!(
            format(&[
                t.clone(),
                val!("dd/MM/yy hh:mm a XXX VV"),
                val!("America/New_York")
            ])
            .unwrap(),
            val!("15/01/24 05:30 AM -05:00 America/New_York")
        );
        assert!(format(&[t, val!("yyyy-QQ")]).is_err());
        assert!(check_pattern("yyyy-MM-dd'T'HH:mm:ss.SSSXXX").is_ok());
        assert!(check_pattern("YYYY").is_err());
    }

    #[test]
    fn plus_is_calendar_aware_in_zone() {
        // Month-end clamping.
        assert_val!(
            plus(&[val!(ms("2024-01-31T00:00:00Z")), val!(1), val!("months")]).unwrap(),
            val!(ms("2024-02-29T00:00:00Z"))
        );
        // One day across the Warsaw spring-forward is 23 hours.
        let before = ms("2024-03-30T12:00:00+01:00");
        let next = plus(&[val!(before), val!(1), val!("days"), val!("Europe/Warsaw")]).unwrap();
        assert_eq!(whole_i64(&next).unwrap() - before, 23 * 3_600_000);
        assert_val!(
            plus(&[val!(0), val!(-90), val!("minutes")]).unwrap(),
            val!(-5_400_000)
        );
        assert!(plus(&[val!(0), val!(-90), val!(":minutes")]).is_err());
        assert!(plus(&[val!(0), val!(1), val!("fortnights")]).is_err());
    }

    #[test]
    fn between_truncates_toward_zero() {
        let a = ms("2024-01-31T00:00:00Z");
        let b = ms("2024-03-30T00:00:00Z");
        assert_val!(
            between(&[val!(a), val!(b), val!("months")]).unwrap(),
            val!(1)
        );
        assert_val!(
            between(&[val!(b), val!(a), val!("months")]).unwrap(),
            val!(-1)
        );
        assert_val!(
            between(&[val!(a), val!(b), val!("days")]).unwrap(),
            val!(59)
        );
        assert_val!(
            between(&[val!(0), val!(5_999), val!("seconds")]).unwrap(),
            val!(5)
        );
        assert_val!(
            between(&[val!(0), val!(-5_999), val!("seconds")]).unwrap(),
            val!(-5)
        );
    }

    #[test]
    fn round_modes_and_calendar_units() {
        let t = ms("2024-05-15T10:30:00Z"); // a Wednesday
        let r = |unit: &str, mode: &str| {
            whole_i64(&round(&[val!(t), val!(unit), val!(mode)]).unwrap()).unwrap()
        };
        assert_eq!(r("days", "floor"), ms("2024-05-15T00:00:00Z"));
        assert_eq!(r("days", "ceil"), ms("2024-05-16T00:00:00Z"));
        assert_eq!(r("hours", "half-expand"), ms("2024-05-15T11:00:00Z"));
        assert_eq!(r("weeks", "floor"), ms("2024-05-13T00:00:00Z"));
        assert_eq!(r("months", "floor"), ms("2024-05-01T00:00:00Z"));
        assert_eq!(r("months", "half-expand"), ms("2024-05-01T00:00:00Z"));
        assert_val!(
            round(&[
                val!(ms("2024-05-20T00:00:00Z")),
                val!("months"),
                val!("half-expand")
            ])
            .unwrap(),
            val!(ms("2024-06-01T00:00:00Z"))
        );
        assert_eq!(r("years", "ceil"), ms("2025-01-01T00:00:00Z"));
        assert_val!(
            round(&[
                val!(ms("2024-05-01T00:00:00Z")),
                val!("months"),
                val!("ceil")
            ])
            .unwrap(),
            val!(ms("2024-05-01T00:00:00Z"))
        );
    }

    #[test]
    fn fields_and_zones() {
        let t = val!(ms("2024-01-15T23:30:00Z"));
        assert_val!(field(&[t.clone(), val!("day")]).unwrap(), val!(15));
        assert_val!(
            field(&[t.clone(), val!("day"), val!("Asia/Kathmandu")]).unwrap(),
            val!(16)
        );
        assert_val!(
            field(&[t.clone(), val!("offset-seconds"), val!("Asia/Kathmandu")]).unwrap(),
            val!(20_700)
        );
        assert_val!(field(&[t.clone(), val!("day-of-week")]).unwrap(), val!(1));
        assert_val!(field(&[t.clone(), val!("day-of-year")]).unwrap(), val!(15));
        assert!(field(&[t.clone(), val!("day"), val!("Mars/Olympus")]).is_err());
        assert_val!(field(&[t, val!("hour"), val!("-08:00")]).unwrap(), val!(15));
    }

    #[test]
    fn instants_must_be_integers() {
        assert!(format_iso(&[val!("2024-01-15")]).is_err());
        assert!(format_iso(&[RValue::Nil]).is_err());
    }
}
