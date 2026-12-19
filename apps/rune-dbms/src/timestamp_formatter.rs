//! Bounded, deterministic timestamp formatting for Rune.
//!
//! Time is always supplied explicitly: `now` is a Unix timestamp, and named
//! zones are supplied as parsed IANA TZif data. This avoids ambient timezone
//! state and accepts DST gaps/folds using Foundation-compatible
//! disambiguation. Load rules from the host's
//! `/usr/share/zoneinfo/<IANA identifier>` file and pass its bytes to
//! [`TimeZoneRules::from_tzif`]. Jiff handles TZif and POSIX future rules.
//! Relative labels use stable English abbreviations because std has no locale
//! aware relative date formatter.

use jiff::{civil::DateTime, tz::TimeZone, Timestamp};
use std::fmt;

const MAX_TZIF_BYTES: usize = 1_048_576;
const MAX_TRANSITIONS: usize = 200_000;
const MAX_TYPES: usize = 256;
const UNIX_EPOCH_DAYS: i64 = 719_468;
const SECONDS_PER_DAY: i64 = 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestampKind {
    DateTime,
    Timestamp,
    Date,
}

impl TimestampKind {
    /// Mirrors Swift's MySQL information_schema type detection. TIME is
    /// deliberately excluded because it is a duration, not a point in time.
    pub fn from_mysql_type(value: &str) -> Option<Self> {
        let value = value.trim().as_bytes();
        // Case folding happens byte-by-byte: this is called once per cell on a
        // page install, and must not allocate a lowercase copy for every value.
        if starts_with_ascii_ci(value, b"datetime") {
            Some(Self::DateTime)
        } else if starts_with_ascii_ci(value, b"timestamp") {
            Some(Self::Timestamp)
        } else if starts_with_ascii_ci(value, b"date") {
            Some(Self::Date)
        } else {
            None
        }
    }
}

fn starts_with_ascii_ci(value: &[u8], prefix: &[u8]) -> bool {
    value.len() >= prefix.len()
        && value[..prefix.len()]
            .iter()
            .zip(prefix)
            .all(|(&byte, &expected)| byte.eq_ignore_ascii_case(&expected))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayMode {
    Raw,
    Local,
    Utc,
    Relative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Interpretation<'a> {
    /// None means UTC, matching Swift Interpretation.utc.
    pub time_zone: Option<&'a TimeZoneRules>,
    /// Integer values are interpreted as Unix seconds only when opted in.
    pub unix_epoch: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Instant {
    pub seconds: i64,
    pub nanoseconds: u32,
}

impl Instant {
    pub const fn from_unix_seconds(seconds: i64) -> Self {
        Self {
            seconds,
            nanoseconds: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimeZoneError {
    InvalidTzif,
    UnsupportedVersion,
    #[cfg(test)]
    InvalidIdentifier,
}

impl fmt::Display for TimeZoneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}",
            match self {
                Self::InvalidTzif => "invalid TZif timezone data",
                Self::UnsupportedVersion => "unsupported TZif version",
                #[cfg(test)]
                Self::InvalidIdentifier => "invalid IANA timezone identifier",
            }
        )
    }
}

/// Immutable timezone data decoded from a system IANA TZif file with Jiff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeZoneRules {
    zone: TimeZone,
}

impl TimeZoneRules {
    pub fn from_tzif(bytes: &[u8]) -> Result<Self, TimeZoneError> {
        if bytes.len() > MAX_TZIF_BYTES {
            return Err(TimeZoneError::InvalidTzif);
        }
        let first = parse_header(bytes, 0)?;
        let (header, width) = match first.version {
            0 => (first, 4),
            b'2' | b'3' | b'4' => {
                let second_pos = block_end(first, 4)?;
                let header = parse_header(bytes, second_pos)?;
                let end = block_end(header, 8)?;
                if end > bytes.len() {
                    return Err(TimeZoneError::InvalidTzif);
                }
                (header, 8)
            }
            _ => return Err(TimeZoneError::UnsupportedVersion),
        };
        if header.time_count > MAX_TRANSITIONS
            || header.type_count == 0
            || header.type_count > MAX_TYPES
        {
            return Err(TimeZoneError::InvalidTzif);
        }
        let mut cursor = header.position + 44;
        let mut transitions = Vec::with_capacity(header.time_count);
        for _ in 0..header.time_count {
            let seconds = if width == 8 {
                read_i64(bytes, cursor)?
            } else {
                i64::from(read_i32(bytes, cursor)?)
            };
            cursor += width;
            transitions.push((seconds, 0));
        }
        for transition in &mut transitions {
            transition.1 = *bytes.get(cursor).ok_or(TimeZoneError::InvalidTzif)?;
            cursor += 1;
        }
        for _ in 0..header.type_count {
            let offset = read_i32(bytes, cursor)?;
            if !(-89_999..=93_599).contains(&offset) {
                return Err(TimeZoneError::InvalidTzif);
            }
            let _is_dst = *bytes.get(cursor + 4).ok_or(TimeZoneError::InvalidTzif)? != 0;
            if *bytes.get(cursor + 5).ok_or(TimeZoneError::InvalidTzif)? as usize
                >= header.char_count
            {
                return Err(TimeZoneError::InvalidTzif);
            }
            cursor += 6;
        }
        // The indicator arrays follow the abbreviations. Validate the data
        // block bounds even though formatting does not need abbreviations.
        let end = cursor
            .checked_add(header.char_count)
            .and_then(|n| n.checked_add(header.leap_count.checked_mul(width + 4)?))
            .and_then(|n| n.checked_add(header.std_count))
            .and_then(|n| n.checked_add(header.gmt_count))
            .ok_or(TimeZoneError::InvalidTzif)?;
        if end > bytes.len()
            || transitions.windows(2).any(|pair| pair[0].0 >= pair[1].0)
            || transitions
                .iter()
                .any(|(_, idx)| usize::from(*idx) >= header.type_count)
        {
            return Err(TimeZoneError::InvalidTzif);
        }
        let zone = TimeZone::tzif("Etc/UTC", bytes).map_err(|_| TimeZoneError::InvalidTzif)?;
        Ok(Self { zone })
    }

    fn offset_at(&self, seconds: i64) -> Option<i32> {
        let timestamp = Timestamp::from_second(seconds).ok()?;
        Some(self.zone.to_offset(timestamp).seconds())
    }

    fn wall_to_instant(&self, wall_seconds: i64) -> Option<i64> {
        let days = wall_seconds.div_euclid(SECONDS_PER_DAY);
        let seconds_of_day = wall_seconds.rem_euclid(SECONDS_PER_DAY);
        let (year, month, day) = civil_from_days(days);
        let datetime = DateTime::new(
            i16::try_from(year).ok()?,
            i8::try_from(month).ok()?,
            i8::try_from(day).ok()?,
            i8::try_from(seconds_of_day / 3600).ok()?,
            i8::try_from(seconds_of_day / 60 % 60).ok()?,
            i8::try_from(seconds_of_day % 60).ok()?,
            0,
        )
        .ok()?;
        self.zone
            .to_timestamp(datetime)
            .ok()
            .map(Timestamp::as_second)
    }

    /// Resolve an IANA identifier to bytes under a caller-controlled
    /// zoneinfo root. The identifier cannot escape that root.
    #[cfg(test)]
    pub fn load_iana(
        identifier: &str,
        zoneinfo_root: &std::path::Path,
    ) -> Result<Self, TimeZoneError> {
        if identifier.is_empty()
            || identifier.starts_with('/')
            || identifier
                .split('/')
                .any(|p| p.is_empty() || p == "." || p == ".." || p.contains('\0'))
        {
            return Err(TimeZoneError::InvalidIdentifier);
        }
        let path = zoneinfo_root.join(identifier);
        let metadata = std::fs::metadata(&path).map_err(|_| TimeZoneError::InvalidIdentifier)?;
        if !metadata.is_file() || metadata.len() > MAX_TZIF_BYTES as u64 {
            return Err(TimeZoneError::InvalidIdentifier);
        }
        let bytes = std::fs::read(path).map_err(|_| TimeZoneError::InvalidIdentifier)?;
        Self::from_tzif(&bytes)
    }
}

#[derive(Clone, Copy)]
struct Header {
    position: usize,
    version: u8,
    gmt_count: usize,
    std_count: usize,
    leap_count: usize,
    time_count: usize,
    type_count: usize,
    char_count: usize,
}

fn parse_header(data: &[u8], position: usize) -> Result<Header, TimeZoneError> {
    let h = data
        .get(position..position + 44)
        .ok_or(TimeZoneError::InvalidTzif)?;
    if &h[..4] != b"TZif" {
        return Err(TimeZoneError::InvalidTzif);
    }
    let count = |at| u32::from_be_bytes(h[at..at + 4].try_into().unwrap()) as usize;
    Ok(Header {
        position,
        version: h[4],
        gmt_count: count(20),
        std_count: count(24),
        leap_count: count(28),
        time_count: count(32),
        type_count: count(36),
        char_count: count(40),
    })
}

fn block_end(h: Header, width: usize) -> Result<usize, TimeZoneError> {
    let size = h
        .time_count
        .checked_mul(width)
        .and_then(|n| n.checked_add(h.time_count))
        .and_then(|n| n.checked_add(h.type_count.checked_mul(6)?))
        .and_then(|n| n.checked_add(h.char_count))
        .and_then(|n| n.checked_add(h.leap_count.checked_mul(width + 4)?))
        .and_then(|n| n.checked_add(h.std_count + h.gmt_count))
        .ok_or(TimeZoneError::InvalidTzif)?;
    h.position
        .checked_add(44)
        .and_then(|n| n.checked_add(size))
        .ok_or(TimeZoneError::InvalidTzif)
}

fn read_i32(data: &[u8], at: usize) -> Result<i32, TimeZoneError> {
    Ok(i32::from_be_bytes(
        data.get(at..at + 4)
            .ok_or(TimeZoneError::InvalidTzif)?
            .try_into()
            .unwrap(),
    ))
}
fn read_i64(data: &[u8], at: usize) -> Result<i64, TimeZoneError> {
    Ok(i64::from_be_bytes(
        data.get(at..at + 8)
            .ok_or(TimeZoneError::InvalidTzif)?
            .try_into()
            .unwrap(),
    ))
}

/// Renders one MySQL DATE/DATETIME/TIMESTAMP value. Invalid inputs safely
/// remain byte-for-byte raw, and raw mode never parses or rewrites the input.
pub fn render(
    raw: &str,
    kind: TimestampKind,
    interpretation: Interpretation<'_>,
    mode: DisplayMode,
    local_zone: Option<&TimeZoneRules>,
    now: i64,
) -> String {
    if mode == DisplayMode::Raw || kind == TimestampKind::Date {
        return raw.to_owned();
    }
    let Some(instant) = parse(raw, interpretation) else {
        return raw.to_owned();
    };
    match mode {
        DisplayMode::Raw => raw.to_owned(),
        DisplayMode::Utc => format_iso(instant, 0),
        DisplayMode::Local => local_zone
            .and_then(|z| {
                z.offset_at(instant.seconds)
                    .map(|offset| format_iso(instant, offset))
            })
            .unwrap_or_else(|| raw.to_owned()),
        DisplayMode::Relative => relative(instant.seconds, now),
    }
}

/// Cell-oriented convenience matching Swift's timestamp NULL presentation.
/// Callers should handle non-timestamp column display themselves, as the
/// engine's typed cell rendering remains authoritative for those values.
#[cfg(test)]
pub fn render_nullable(
    raw: Option<&str>,
    kind: TimestampKind,
    interpretation: Interpretation<'_>,
    mode: DisplayMode,
    local_zone: Option<&TimeZoneRules>,
    now: i64,
) -> String {
    match raw {
        Some(raw) => render(raw, kind, interpretation, mode, local_zone, now),
        None => "—".to_owned(),
    }
}

/// Local ISO copy equivalent. A missing/invalid zone or value returns None.
pub fn local_iso(
    raw: &str,
    interpretation: Interpretation<'_>,
    zone: &TimeZoneRules,
) -> Option<String> {
    let instant = parse(raw, interpretation)?;
    Some(format_iso(instant, zone.offset_at(instant.seconds)?))
}

/// Convert local wall-clock filter input to canonical UTC text. Explicitly
/// zoned and malformed input passes through unchanged. DST gaps and folds use
/// Foundation-compatible disambiguation. DATE filters are never converted,
/// matching the Swift filter contract that already-zoned values are not
/// rewritten.
pub fn canonical_filter_value(
    entered: &str,
    kind: TimestampKind,
    local_zone: Option<&TimeZoneRules>,
) -> String {
    let trimmed = entered.trim();
    if kind == TimestampKind::Date || trimmed.is_empty() {
        return entered.to_owned();
    }
    if split_explicit_offset(trimmed).is_some() {
        return entered.to_owned();
    }
    let Some(zone) = local_zone else {
        return entered.to_owned();
    };
    let Some((wall, fraction)) = parse_entered_wall(trimmed) else {
        return entered.to_owned();
    };
    let Some(seconds) = zone.wall_to_instant(wall.seconds) else {
        return entered.to_owned();
    };
    format_canonical(Instant {
        seconds,
        nanoseconds: fraction,
    })
}

fn parse(raw: &str, interpretation: Interpretation<'_>) -> Option<Instant> {
    if interpretation.unix_epoch {
        let value: f64 = raw.trim().parse().ok()?;
        if !value.is_finite() || value <= -62_167_219_200.0 || value >= 9_999_999_999.0 {
            return None;
        }
        let secs = value.floor() as i64;
        let nanos = ((value - secs as f64) * 1e9).round() as u32;
        return Some(Instant {
            seconds: secs,
            nanoseconds: nanos.min(999_999_999),
        });
    }
    let (wall, fraction) = parse_wall(raw)?;
    let seconds = match interpretation.time_zone {
        None => wall.seconds,
        Some(zone) => zone.wall_to_instant(wall.seconds)?,
    };
    Some(Instant {
        seconds,
        nanoseconds: fraction,
    })
}

fn parse_wall(input: &str) -> Option<(Instant, u32)> {
    let mut pieces = input.split(' ');
    let date = pieces.next()?;
    let time = pieces.next();
    if pieces.next().is_some() {
        return None;
    }
    if date.len() != 10
        || date.as_bytes().get(4) != Some(&b'-')
        || date.as_bytes().get(7) != Some(&b'-')
    {
        return None;
    }
    let mut d = date.split('-');
    let year_text = d.next()?;
    let month_text = d.next()?;
    let day_text = d.next()?;
    if year_text.len() != 4
        || month_text.len() != 2
        || day_text.len() != 2
        || !year_text.bytes().all(|b| b.is_ascii_digit())
        || !month_text.bytes().all(|b| b.is_ascii_digit())
        || !day_text.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let year: i64 = year_text.parse().ok()?;
    let month: i64 = month_text.parse().ok()?;
    let day: i64 = day_text.parse().ok()?;
    if d.next().is_some() || year < 1 || !(1..=12).contains(&month) {
        return None;
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let lengths = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if day < 1 || day > lengths[(month - 1) as usize] {
        return None;
    }
    let (hour, minute, second, fraction) = if let Some(time) = time {
        if time.len() < 8
            || time.as_bytes().get(2) != Some(&b':')
            || time.as_bytes().get(5) != Some(&b':')
        {
            return None;
        }
        let mut t = time.split(':');
        let hour_text = t.next()?;
        let minute_text = t.next()?;
        let s = t.next()?;
        let (s, frac) = s.split_once('.').unwrap_or((s, ""));
        if hour_text.len() != 2
            || minute_text.len() != 2
            || s.len() != 2
            || !hour_text.bytes().all(|b| b.is_ascii_digit())
            || !minute_text.bytes().all(|b| b.is_ascii_digit())
            || !s.bytes().all(|b| b.is_ascii_digit())
            || (time.contains('.') && frac.is_empty())
        {
            return None;
        }
        let h: i64 = hour_text.parse().ok()?;
        let m: i64 = minute_text.parse().ok()?;
        let s: i64 = s.parse().ok()?;
        if t.next().is_some() || h > 23 || m > 59 || s > 59 {
            return None;
        }
        let mut digits = frac.bytes();
        if digits.clone().any(|b| !b.is_ascii_digit()) {
            return None;
        }
        let mut ns = 0u32;
        for _ in 0..9 {
            ns = ns * 10 + digits.next().map(|b| (b - b'0') as u32).unwrap_or(0);
        }
        (h, m, s, ns)
    } else {
        (0, 0, 0, 0)
    };
    let days = days_from_civil(year, month, day);
    let seconds = days
        .checked_mul(SECONDS_PER_DAY)?
        .checked_add(hour * 3600 + minute * 60 + second)?;
    Some((Instant::from_unix_seconds(seconds), fraction))
}

fn parse_entered_wall(input: &str) -> Option<(Instant, u32)> {
    let normalized = input.strip_suffix('Z').unwrap_or(input).replace('T', " ");
    parse_wall(&normalized)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - UNIX_EPOCH_DAYS
}

fn format_iso(instant: Instant, offset: i32) -> String {
    let local = instant.seconds.saturating_add(offset as i64);
    let days = local.div_euclid(SECONDS_PER_DAY);
    let sod = local.rem_euclid(SECONDS_PER_DAY);
    let (year, month, day) = civil_from_days(days);
    let suffix = if offset == 0 {
        "Z".to_owned()
    } else {
        format!(
            "{}{:02}:{:02}",
            if offset < 0 { '-' } else { '+' },
            offset.abs() / 3600,
            (offset.abs() % 3600) / 60
        )
    };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{suffix}",
        sod / 3600,
        sod / 60 % 60,
        sod % 60
    )
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + UNIX_EPOCH_DAYS;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    y += i64::from(m <= 2);
    (y, m, d)
}

fn format_canonical(instant: Instant) -> String {
    // Swift's canonical filter string is second precision; fractional seconds
    // are parsed but deliberately omitted to preserve that contract.
    let seconds = instant.seconds;
    let (y, m, d) = civil_from_days(seconds.div_euclid(SECONDS_PER_DAY));
    let sod = seconds.rem_euclid(SECONDS_PER_DAY);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        sod / 3600,
        sod / 60 % 60,
        sod % 60
    )
}

fn split_explicit_offset(input: &str) -> Option<(&str, i32)> {
    if let Some(wall) = input.strip_suffix('Z').or_else(|| input.strip_suffix('z')) {
        return Some((wall, 0));
    }
    let t = input.find(['T', ' '])?;
    let tail = &input[t + 1..];
    let (idx, sign) = tail.char_indices().find(|(_, c)| *c == '+' || *c == '-')?;
    let offset = &tail[idx + 1..];
    let (h, m) = offset.split_once(':')?;
    let h: i32 = h.parse().ok()?;
    let m: i32 = m.parse().ok()?;
    if !(0..=23).contains(&h) || !(0..=59).contains(&m) {
        return None;
    }
    let signed = (h * 3600 + m * 60) * if sign == '+' { 1 } else { -1 };
    Some((&input[..t + 1 + idx], signed))
}

fn relative(value: i64, now: i64) -> String {
    let delta = value.saturating_sub(now);
    let abs = delta.unsigned_abs();
    let (n, unit) = if abs < 60 {
        (abs, "sec.")
    } else if abs < 3600 {
        (abs / 60, "min.")
    } else if abs < 86_400 {
        (abs / 3600, "hr.")
    } else if abs < 604_800 {
        (abs / 86_400, "day")
    } else if abs < 2_678_400 {
        (abs / 604_800, "wk")
    } else if abs < 31_556_952 {
        (abs / 2_629_746, "mo")
    } else {
        (abs / 31_556_952, "yr")
    };
    let unit = if unit == "day" && n != 1 {
        "days"
    } else if unit == "day" {
        "day"
    } else {
        unit
    };
    if delta < 0 {
        format!("{n} {unit} ago")
    } else {
        format!("in {n} {unit}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn malformed_offsets_are_rejected_without_overflow() {
        for input in [
            "2026-01-01T00:00:00+0:-2147483648",
            "2026-01-01T00:00:00+-2147483648:00",
            "2026-01-01T00:00:00+24:00",
        ] {
            assert!(split_explicit_offset(input).is_none());
        }
        // Minimal v1 file with one abbreviation and one invalid local type.
        let mut bytes = vec![0u8; 44];
        bytes[..4].copy_from_slice(b"TZif");
        bytes[36..40].copy_from_slice(&1u32.to_be_bytes());
        bytes[40..44].copy_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(&i32::MIN.to_be_bytes());
        bytes.extend_from_slice(&[0, 0, 0]);
        assert_eq!(
            TimeZoneRules::from_tzif(&bytes),
            Err(TimeZoneError::InvalidTzif)
        );
    }

    fn zone(id: &str) -> TimeZoneRules {
        TimeZoneRules::load_iana(id, Path::new("/usr/share/zoneinfo")).unwrap()
    }

    #[test]
    fn raw_utc_date_epoch_and_invalid_values_match_contract() {
        let kind = TimestampKind::DateTime;
        let interp = Interpretation::default();
        let raw = "2026-08-21 10:30:00.123456";
        assert_eq!(render(raw, kind, interp, DisplayMode::Raw, None, 0), raw);
        assert_eq!(
            render(raw, kind, interp, DisplayMode::Utc, None, 0),
            "2026-08-21T10:30:00Z"
        );
        assert_eq!(
            render_nullable(None, kind, interp, DisplayMode::Utc, None, 0),
            "—"
        );
        assert_eq!(
            render(
                "2026-08-21",
                TimestampKind::Date,
                interp,
                DisplayMode::Utc,
                None,
                0
            ),
            "2026-08-21"
        );
        assert_eq!(
            render(
                "0000-00-00 00:00:00",
                kind,
                interp,
                DisplayMode::Utc,
                None,
                0
            ),
            "0000-00-00 00:00:00"
        );
        assert_eq!(
            render(
                "2024-01-15T10:20:30",
                kind,
                interp,
                DisplayMode::Utc,
                None,
                0,
            ),
            "2024-01-15T10:20:30",
            "raw Swift parsing rejects the ISO T separator"
        );
        let epoch = Interpretation {
            time_zone: None,
            unix_epoch: true,
        };
        assert_eq!(
            render("1775000000", kind, epoch, DisplayMode::Utc, None, 0),
            "2026-03-31T23:33:20Z"
        );
        assert_eq!(
            render("1e3", kind, epoch, DisplayMode::Utc, None, 0),
            "1970-01-01T00:16:40Z"
        );
        for invalid_epoch in ["NaN", "inf", "1e100"] {
            assert_eq!(
                render(invalid_epoch, kind, epoch, DisplayMode::Utc, None, 0),
                invalid_epoch
            );
        }
        assert_eq!(
            render("1775000000", kind, interp, DisplayMode::Utc, None, 0),
            "1775000000"
        );
    }

    #[test]
    fn named_zones_match_foundation_for_future_rules_gaps_and_folds() {
        let ny = zone("America/New_York");
        assert_eq!(
            render(
                "2026-08-21 10:30:00",
                TimestampKind::DateTime,
                Interpretation {
                    time_zone: Some(&ny),
                    unix_epoch: false
                },
                DisplayMode::Utc,
                None,
                0
            ),
            "2026-08-21T14:30:00Z"
        );
        assert_eq!(
            render(
                "2050-08-21 10:30:00",
                TimestampKind::DateTime,
                Interpretation {
                    time_zone: Some(&ny),
                    unix_epoch: false
                },
                DisplayMode::Utc,
                None,
                0,
            ),
            "2050-08-21T14:30:00Z",
            "TZif POSIX footer rules continue summer time"
        );
        assert_eq!(
            render(
                "2050-01-15 10:30:00",
                TimestampKind::DateTime,
                Interpretation {
                    time_zone: Some(&ny),
                    unix_epoch: false
                },
                DisplayMode::Utc,
                None,
                0,
            ),
            "2050-01-15T15:30:00Z",
            "TZif POSIX footer rules continue standard time"
        );
        assert_eq!(
            render(
                "2050-08-21 10:30:00",
                TimestampKind::DateTime,
                Interpretation::default(),
                DisplayMode::Local,
                Some(&ny),
                0,
            ),
            "2050-08-21T06:30:00-04:00"
        );
        assert_eq!(
            render(
                "2050-01-15 10:30:00",
                TimestampKind::DateTime,
                Interpretation::default(),
                DisplayMode::Local,
                Some(&ny),
                0,
            ),
            "2050-01-15T05:30:00-05:00"
        );
        assert_eq!(
            render(
                "2024-03-10 02:30:00",
                TimestampKind::DateTime,
                Interpretation {
                    time_zone: Some(&ny),
                    unix_epoch: false
                },
                DisplayMode::Utc,
                None,
                0
            ),
            "2024-03-10T07:30:00Z",
            "Foundation advances a nonexistent wall time by the DST gap"
        );
        assert_eq!(
            render(
                "2024-11-03 01:30:00",
                TimestampKind::DateTime,
                Interpretation {
                    time_zone: Some(&ny),
                    unix_epoch: false
                },
                DisplayMode::Utc,
                None,
                0
            ),
            "2024-11-03T05:30:00Z",
            "Foundation chooses the earlier instant in a fold"
        );
        assert_eq!(
            render(
                "2024-01-15 10:20:30",
                TimestampKind::DateTime,
                Interpretation::default(),
                DisplayMode::Local,
                Some(&zone("Asia/Kolkata")),
                0
            ),
            "2024-01-15T15:50:30+05:30"
        );
    }

    #[test]
    fn filters_keep_raw_dates_and_convert_local_or_explicit_offsets() {
        let ny = zone("America/New_York");
        assert_eq!(
            canonical_filter_value("2026-08-21 10:30:00", TimestampKind::DateTime, Some(&ny)),
            "2026-08-21 14:30:00"
        );
        assert_eq!(
            canonical_filter_value("2026-08-21T10:30:00", TimestampKind::DateTime, Some(&ny)),
            "2026-08-21 14:30:00"
        );
        assert_eq!(
            canonical_filter_value(
                "2026-08-21 10:30:00.123456",
                TimestampKind::DateTime,
                Some(&ny)
            ),
            "2026-08-21 14:30:00",
            "canonical filter text is second precision; fractions are dropped"
        );
        assert_eq!(
            canonical_filter_value("2026-08-21T10:30:00-04:00", TimestampKind::DateTime, None),
            "2026-08-21T10:30:00-04:00"
        );
        assert_eq!(
            canonical_filter_value("2026-08-21", TimestampKind::Date, Some(&ny)),
            "2026-08-21"
        );
        assert_eq!(local_iso("bad", Interpretation::default(), &ny), None);
    }

    #[test]
    fn mysql_type_detection_keeps_trim_and_case_folding() {
        for (value, expected) in [
            (" DATETIME(6) ", Some(TimestampKind::DateTime)),
            ("Timestamp", Some(TimestampKind::Timestamp)),
            ("\tdate\t", Some(TimestampKind::Date)),
            ("dAtEtImE", Some(TimestampKind::DateTime)),
            (" TIMESTAMP ", Some(TimestampKind::Timestamp)),
        ] {
            assert_eq!(TimestampKind::from_mysql_type(value), expected, "{value:?}");
        }
        assert_eq!(TimestampKind::from_mysql_type(" time "), None);
        assert_eq!(TimestampKind::from_mysql_type("İatetime"), None);
    }

    #[test]
    fn parser_bounds_and_relative_time_are_deterministic() {
        assert_eq!(
            TimestampKind::from_mysql_type("datetime(6)"),
            Some(TimestampKind::DateTime)
        );
        assert_eq!(TimestampKind::from_mysql_type("TIME"), None);
        assert_eq!(
            render(
                "2024-03-01 11:59:30",
                TimestampKind::DateTime,
                Interpretation::default(),
                DisplayMode::Relative,
                None,
                1_709_294_400
            ),
            "30 sec. ago"
        );
        assert_eq!(relative(30, 0), "in 30 sec.");
        assert_eq!(relative(-60, 0), "1 min. ago");
        assert_eq!(relative(30 * 86_400, 0), "in 4 wk");
        assert_eq!(relative(31 * 86_400, 0), "in 1 mo");
        assert_eq!(
            render(
                "2023-02-29",
                TimestampKind::DateTime,
                Interpretation::default(),
                DisplayMode::Utc,
                None,
                0
            ),
            "2023-02-29"
        );
        let epoch = Interpretation {
            time_zone: None,
            unix_epoch: true,
        };
        assert_eq!(
            render(
                "-62167219200",
                TimestampKind::DateTime,
                epoch,
                DisplayMode::Utc,
                None,
                0
            ),
            "-62167219200"
        );
        assert_eq!(
            render(
                "9999999999",
                TimestampKind::DateTime,
                epoch,
                DisplayMode::Utc,
                None,
                0
            ),
            "9999999999"
        );
        assert_eq!(
            TimeZoneRules::load_iana("../etc/passwd", Path::new("/usr/share/zoneinfo")),
            Err(TimeZoneError::InvalidIdentifier)
        );
    }
}
