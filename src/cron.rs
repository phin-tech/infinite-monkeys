//! Five-field UTC cron expression parser and next-occurrence calculator.

/// A parsed 5-field UTC cron expression (`minute hour day_of_month month day_of_week`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronExpr {
    minutes: u64,
    hours: u32,
    days_of_month: u32,
    months: u16,
    /// Bits `0..=6` where `0` is Sunday (`7` in input maps to `0`).
    days_of_week: u8,
    dom_any: bool,
    dow_any: bool,
}

/// Why a cron expression could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CronError {
    #[error("cron expression must have 5 fields, got {found}")]
    InvalidFieldCount { found: usize },
    #[error("invalid {field} field “{token}”")]
    InvalidField { field: &'static str, token: String },
    #[error("{field} value {value} is out of range ({min}..={max})")]
    OutOfRange {
        field: &'static str,
        value: u32,
        min: u32,
        max: u32,
    },
    #[error("step in {field} (“{token}”) must be at least 1")]
    InvalidStep { field: &'static str, token: String },
}

impl CronExpr {
    /// Parses a 5-field cron expression or one of `@hourly`, `@daily`, `@weekly`, `@monthly`.
    pub fn parse(expr: &str) -> Result<CronExpr, CronError> {
        let trimmed = expr.trim();
        let expanded = match trimmed.to_ascii_lowercase().as_str() {
            "@hourly" => "0 * * * *",
            "@daily" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            _ => trimmed,
        };

        let fields: Vec<&str> = expanded.split_whitespace().collect();
        let [min_s, hour_s, dom_s, month_s, dow_s] = fields.as_slice() else {
            return Err(CronError::InvalidFieldCount {
                found: fields.len(),
            });
        };

        let minutes = parse_field(min_s, "minute", 0, 59)?;
        let hours = parse_field(hour_s, "hour", 0, 23)? as u32;
        let days_of_month = parse_field(dom_s, "day of month", 1, 31)? as u32;
        let months = parse_field(month_s, "month", 1, 12)? as u16;
        let dow_raw = parse_field(dow_s, "day of week", 0, 7)?;
        // Both 0 and 7 denote Sunday.
        let mut days_of_week = (dow_raw & 0x7f) as u8;
        if (dow_raw & (1 << 7)) != 0 {
            days_of_week |= 1;
        }

        Ok(CronExpr {
            minutes,
            hours,
            days_of_month,
            months,
            days_of_week,
            dom_any: *dom_s == "*",
            dow_any: *dow_s == "*",
        })
    }

    /// Returns whether the UTC minute containing `unix_secs` matches this expression.
    #[cfg(test)]
    pub fn matches(&self, unix_secs: i64) -> bool {
        let total_mins = unix_secs.div_euclid(60);
        let minute = total_mins.rem_euclid(60) as u32;
        let total_hours = total_mins.div_euclid(60);
        let hour = total_hours.rem_euclid(24) as u32;
        let days = total_hours.div_euclid(24);
        let (_year, month, day) = civil_from_days(days);
        let dow = (days + 4).rem_euclid(7) as u32;

        self.has_minute(minute)
            && self.has_hour(hour)
            && self.has_month(month)
            && self.day_matches(day, dow)
    }

    /// Returns the smallest whole-minute UTC timestamp strictly greater than `unix_secs` matching this expression,
    /// searching up to 4 years ahead.
    pub fn next_after(&self, unix_secs: i64) -> Option<i64> {
        let start_min = unix_secs.div_euclid(60).checked_add(1)?;
        let start_hour = start_min.div_euclid(60);
        let start_days = start_hour.div_euclid(24);
        let (mut year, mut month, mut day) = civil_from_days(start_days);
        let mut hour = start_hour.rem_euclid(24) as u32;
        let mut minute = start_min.rem_euclid(60) as u32;
        let max_year = year.saturating_add(4);
        let limit = unix_secs.saturating_add(1461 * 86_400);

        while year <= max_year {
            if !self.has_month(month) {
                advance_month(&mut year, &mut month);
                day = 1;
                hour = 0;
                minute = 0;
                continue;
            }

            if day > days_in_month(year, month) {
                advance_month(&mut year, &mut month);
                day = 1;
                hour = 0;
                minute = 0;
                continue;
            }

            let days = days_from_civil(year, month, day);
            let dow = (days + 4).rem_euclid(7) as u32;
            if !self.day_matches(day, dow) {
                day += 1;
                hour = 0;
                minute = 0;
                continue;
            }

            if !self.has_hour(hour) {
                hour += 1;
                if hour >= 24 {
                    hour = 0;
                    day += 1;
                }
                minute = 0;
                continue;
            }

            if !self.has_minute(minute) {
                minute += 1;
                if minute >= 60 {
                    minute = 0;
                    hour += 1;
                    if hour >= 24 {
                        hour = 0;
                        day += 1;
                    }
                }
                continue;
            }

            let candidate = days
                .checked_mul(86_400)?
                .checked_add(i64::from(hour) * 3_600)?
                .checked_add(i64::from(minute) * 60)?;
            return (candidate <= limit).then_some(candidate);
        }

        None
    }

    fn has_minute(&self, minute: u32) -> bool {
        (self.minutes & (1u64 << minute)) != 0
    }

    fn has_hour(&self, hour: u32) -> bool {
        (self.hours & (1u32 << hour)) != 0
    }

    fn has_month(&self, month: u32) -> bool {
        (self.months & (1u16 << month)) != 0
    }

    /// Standard cron semantics: when both day-of-month and day-of-week are restricted, either may match.
    fn day_matches(&self, dom: u32, dow: u32) -> bool {
        let dom_ok = (self.days_of_month & (1u32 << dom)) != 0;
        let dow_ok = (self.days_of_week & (1u8 << dow)) != 0;
        if !self.dom_any && !self.dow_any {
            dom_ok || dow_ok
        } else {
            dom_ok && dow_ok
        }
    }
}

fn parse_field(raw: &str, field: &'static str, min: u32, max: u32) -> Result<u64, CronError> {
    let mut mask = 0u64;
    for part in raw.split(',') {
        if part.is_empty() {
            return Err(CronError::InvalidField {
                field,
                token: raw.to_string(),
            });
        }

        let (range_part, step) = match part.split_once('/') {
            Some((lhs, rhs)) => {
                let step = parse_u32(rhs, field, part)?;
                if step == 0 {
                    return Err(CronError::InvalidStep {
                        field,
                        token: part.to_string(),
                    });
                }
                (lhs, step)
            }
            None => (part, 1),
        };

        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((lo_s, hi_s)) = range_part.split_once('-') {
            let lo = parse_in_range(lo_s, field, part, min, max)?;
            let hi = parse_in_range(hi_s, field, part, min, max)?;
            if lo > hi {
                return Err(CronError::InvalidField {
                    field,
                    token: part.to_string(),
                });
            }
            (lo, hi)
        } else {
            let value = parse_in_range(range_part, field, part, min, max)?;
            if part.contains('/') {
                (value, max)
            } else {
                (value, value)
            }
        };

        let mut value = start;
        while value <= end {
            mask |= 1u64 << value;
            match value.checked_add(step) {
                Some(next) => value = next,
                None => break,
            }
        }
    }
    Ok(mask)
}

fn parse_in_range(
    text: &str,
    field: &'static str,
    token: &str,
    min: u32,
    max: u32,
) -> Result<u32, CronError> {
    let value = parse_u32(text, field, token)?;
    if value < min || value > max {
        return Err(CronError::OutOfRange {
            field,
            value,
            min,
            max,
        });
    }
    Ok(value)
}

fn parse_u32(text: &str, field: &'static str, token: &str) -> Result<u32, CronError> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CronError::InvalidField {
            field,
            token: token.to_string(),
        });
    }
    text.parse::<u32>().map_err(|_| CronError::InvalidField {
        field,
        token: token.to_string(),
    })
}

fn advance_month(year: &mut i64, month: &mut u32) {
    *month += 1;
    if *month > 12 {
        *month = 1;
        *year += 1;
    }
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0) && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => unreachable!("month is always in 1..=12"),
    }
}

/// Converts days since 1970-01-01 to `(year, month 1..=12, day 1..=31)` (Howard Hinnant's `civil_from_days`).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    (y, m as u32, d as u32)
}

/// Converts `(year, month 1..=12, day 1..=31)` to days since 1970-01-01 (Howard Hinnant's `days_from_civil`).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(m);
    let d = u64::from(d);
    let doy = (153 * if m > 2 { m - 3 } else { m + 9 } + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

#[cfg(test)]
mod tests {
    use super::{CronError, CronExpr, civil_from_days, days_from_civil};

    fn utc(year: i64, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> i64 {
        days_from_civil(year, month, day) * 86_400
            + i64::from(hour) * 3_600
            + i64::from(minute) * 60
            + i64::from(second)
    }

    #[test]
    fn civil_date_round_trips_key_dates() {
        for (y, m, d) in [
            (1969, 12, 31),
            (1970, 1, 1),
            (2000, 2, 29),
            (2024, 2, 29),
            (2026, 12, 29),
            (2100, 3, 1),
        ] {
            assert_eq!(civil_from_days(days_from_civil(y, m, d)), (y, m, d));
        }
        assert_eq!(days_from_civil(1970, 1, 1), 0);
    }

    #[test]
    fn every_minute_advances_to_next_whole_minute() {
        let expr = CronExpr::parse("* * * * *").expect("parse");
        let t0 = utc(2026, 5, 10, 12, 30, 0);
        assert!(expr.matches(t0));
        assert_eq!(expr.next_after(t0), Some(utc(2026, 5, 10, 12, 31, 0)));
        assert_eq!(
            expr.next_after(utc(2026, 5, 10, 12, 30, 45)),
            Some(utc(2026, 5, 10, 12, 31, 0))
        );
    }

    #[test]
    fn step_range_and_list_fields_work() {
        let quarter = CronExpr::parse("*/15 * * * *").expect("parse");
        assert!(quarter.matches(utc(2026, 1, 1, 0, 0, 12)));
        assert!(quarter.matches(utc(2026, 1, 1, 0, 45, 0)));
        assert!(!quarter.matches(utc(2026, 1, 1, 0, 14, 0)));
        assert_eq!(
            quarter.next_after(utc(2026, 1, 1, 0, 15, 0)),
            Some(utc(2026, 1, 1, 0, 30, 0))
        );
        assert_eq!(
            quarter.next_after(utc(2026, 1, 1, 0, 50, 0)),
            Some(utc(2026, 1, 1, 1, 0, 0))
        );

        let range_step = CronExpr::parse("0-30/10 * * * *").expect("parse");
        assert_eq!(
            range_step.next_after(utc(2026, 1, 1, 0, 20, 0)),
            Some(utc(2026, 1, 1, 0, 30, 0))
        );
        assert_eq!(
            range_step.next_after(utc(2026, 1, 1, 0, 30, 0)),
            Some(utc(2026, 1, 1, 1, 0, 0))
        );

        let list = CronExpr::parse("0,30 8,20 * * *").expect("parse");
        assert_eq!(
            list.next_after(utc(2026, 1, 1, 8, 30, 0)),
            Some(utc(2026, 1, 1, 20, 0, 0))
        );
    }

    #[test]
    fn daily_at_nine_and_weekdays_match_expected_days() {
        let daily = CronExpr::parse("0 9 * * *").expect("parse");
        assert_eq!(
            daily.next_after(utc(2026, 6, 1, 8, 59, 59)),
            Some(utc(2026, 6, 1, 9, 0, 0))
        );
        assert_eq!(
            daily.next_after(utc(2026, 6, 1, 9, 0, 0)),
            Some(utc(2026, 6, 2, 9, 0, 0))
        );

        // 2026-01-02 is a Friday.
        let weekdays = CronExpr::parse("0 9 * * 1-5").expect("parse");
        assert!(weekdays.matches(utc(2026, 1, 2, 9, 0, 0)));
        assert_eq!(
            weekdays.next_after(utc(2026, 1, 2, 9, 0, 0)),
            Some(utc(2026, 1, 5, 9, 0, 0))
        );

        // Sunday is both 0 and 7.
        let sun_zero = CronExpr::parse("0 12 * * 0").expect("parse");
        let sun_seven = CronExpr::parse("0 12 * * 7").expect("parse");
        assert_eq!(sun_zero, sun_seven);
        assert_eq!(
            sun_seven.next_after(utc(2026, 1, 2, 12, 0, 0)),
            Some(utc(2026, 1, 4, 12, 0, 0))
        );
    }

    #[test]
    fn aliases_expand_to_standard_schedules() {
        assert_eq!(CronExpr::parse("@hourly"), CronExpr::parse("0 * * * *"));
        assert_eq!(CronExpr::parse("@DAILY"), CronExpr::parse("0 0 * * *"));
        assert_eq!(CronExpr::parse("@weekly"), CronExpr::parse("0 0 * * 0"));
        assert_eq!(CronExpr::parse("@monthly"), CronExpr::parse("0 0 1 * *"));
    }

    #[test]
    fn month_and_year_rollover_work() {
        let monthly = CronExpr::parse("0 0 31 * *").expect("parse");
        assert_eq!(
            monthly.next_after(utc(2026, 1, 31, 0, 0, 0)),
            Some(utc(2026, 3, 31, 0, 0, 0))
        );

        let new_year = CronExpr::parse("0 0 1 1 *").expect("parse");
        assert_eq!(
            new_year.next_after(utc(2026, 12, 31, 23, 59, 0)),
            Some(utc(2027, 1, 1, 0, 0, 0))
        );
    }

    #[test]
    fn leap_day_finds_next_leap_year_and_skips_century_non_leap() {
        let leap = CronExpr::parse("0 0 29 2 *").expect("parse");
        assert_eq!(
            leap.next_after(utc(2024, 2, 29, 0, 0, 0)),
            Some(utc(2028, 2, 29, 0, 0, 0))
        );
        assert_eq!(
            leap.next_after(utc(2026, 3, 1, 0, 0, 0)),
            Some(utc(2028, 2, 29, 0, 0, 0))
        );
        // 2100 is not a leap year, so the next Feb 29 after 2096 is 8 years away.
        assert_eq!(leap.next_after(utc(2096, 2, 29, 0, 0, 0)), None);
    }

    #[test]
    fn impossible_date_returns_none() {
        let never = CronExpr::parse("0 0 30 2 *").expect("parse");
        assert_eq!(never.next_after(utc(2026, 1, 1, 0, 0, 0)), None);
    }

    #[test]
    fn invalid_expressions_return_errors() {
        assert!(matches!(
            CronExpr::parse("* * *"),
            Err(CronError::InvalidFieldCount { found: 3 })
        ));
        assert!(matches!(
            CronExpr::parse("60 * * * *"),
            Err(CronError::OutOfRange {
                field: "minute",
                value: 60,
                min: 0,
                max: 59,
            })
        ));
        assert!(matches!(
            CronExpr::parse("0 24 * * *"),
            Err(CronError::OutOfRange { field: "hour", .. })
        ));
        assert!(matches!(
            CronExpr::parse("0 0 0 * *"),
            Err(CronError::OutOfRange {
                field: "day of month",
                ..
            })
        ));
        assert!(matches!(
            CronExpr::parse("0 0 * 13 *"),
            Err(CronError::OutOfRange { field: "month", .. })
        ));
        assert!(matches!(
            CronExpr::parse("0 0 * * 8"),
            Err(CronError::OutOfRange {
                field: "day of week",
                ..
            })
        ));
        assert!(matches!(
            CronExpr::parse("*/0 * * * *"),
            Err(CronError::InvalidStep {
                field: "minute",
                ..
            })
        ));
        assert!(matches!(
            CronExpr::parse("5-2 * * * *"),
            Err(CronError::InvalidField {
                field: "minute",
                ..
            })
        ));
        assert!(matches!(
            CronExpr::parse("0,,30 * * * *"),
            Err(CronError::InvalidField {
                field: "minute",
                ..
            })
        ));
        assert!(matches!(
            CronExpr::parse("@yearly"),
            Err(CronError::InvalidFieldCount { found: 1 })
        ));
    }
}
