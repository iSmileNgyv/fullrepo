//! Five-field cron. PostgreSQL supplies IANA timezone conversions from its installed tzdata.

use super::invalid;
use crate::error::{ApiError, Result};
use chrono::{Datelike, Days, NaiveDate, NaiveDateTime};
use sqlx::PgConnection;

pub(super) struct Cron {
    times: Vec<u32>,
    days: u64,
    months: u64,
    weekdays: u64,
    any_day: bool,
    any_weekday: bool,
}

fn field(value: &str, min: u32, max: u32) -> Option<u64> {
    let number = |s: &str| s.parse::<u32>().ok().filter(|n| (min..=max).contains(n));
    let mut mask = 0;
    for part in value.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (range, step.parse::<u32>().ok().filter(|n| *n > 0)?),
            None => (part, 1),
        };
        let (start, end) = if range == "*" {
            (min, max)
        } else if let Some((start, end)) = range.split_once('-') {
            (number(start)?, number(end)?)
        } else {
            let start = number(range)?;
            (start, if part.contains('/') { max } else { start })
        };
        if start > end {
            return None;
        }
        for n in (start..=end).step_by(step as usize) {
            mask |= 1 << n;
        }
    }
    Some(mask)
}

fn contains(mask: u64, n: u32) -> bool {
    mask & (1 << n) != 0
}

impl Cron {
    pub(super) fn parse(value: &str) -> Result<Self> {
        let malformed = || invalid("schedule", "Expected a valid five-field cron expression");
        let fields: Vec<_> = value.split_whitespace().collect();
        let [minutes, hours, days, months, weekdays] = fields.as_slice() else {
            return Err(malformed());
        };
        let minutes = field(minutes, 0, 59).ok_or_else(malformed)?;
        let hours = field(hours, 0, 23).ok_or_else(malformed)?;
        let times: Vec<_> = (0..24)
            .filter(|&hour| contains(hours, hour))
            .flat_map(|hour| {
                (0..60)
                    .filter(move |&m| contains(minutes, m))
                    .map(move |m| hour * 60 + m)
            })
            .collect();
        let weekdays_mask = field(weekdays, 0, 7).ok_or_else(malformed)?;
        let cron = Self {
            times,
            days: field(days, 1, 31).ok_or_else(malformed)?,
            months: field(months, 1, 12).ok_or_else(malformed)?,
            weekdays: weekdays_mask | ((weekdays_mask >> 7) & 1),
            any_day: days.starts_with('*'),
            any_weekday: weekdays.starts_with('*'),
        };
        let cross_midnight = cron.times[0] + 1440 - cron.times.last().unwrap() < 15;
        if cron.times.windows(2).any(|pair| pair[1] - pair[0] < 15)
            || cross_midnight && cron.has_adjacent_days()
        {
            return Err(invalid(
                "schedule",
                "Minimum schedule interval is 15 minutes",
            ));
        }
        Ok(cron)
    }

    fn has_adjacent_days(&self) -> bool {
        let mut date = NaiveDate::from_ymd_opt(2000, 1, 1).unwrap();
        let mut previous_matches = self.matches(date - Days::new(1));
        for _ in 0..146_097 {
            let matches = self.matches(date);
            if previous_matches && matches {
                return true;
            }
            previous_matches = matches;
            date = date.succ_opt().unwrap();
        }
        false
    }

    fn matches(&self, date: NaiveDate) -> bool {
        let day = contains(self.days, date.day());
        let weekday = contains(self.weekdays, date.weekday().num_days_from_sunday());
        // Standard cron uses OR only if both day fields are restricted.
        contains(self.months, date.month())
            && if self.any_day || self.any_weekday {
                day && weekday
            } else {
                day || weekday
            }
    }

    pub(super) async fn next(
        &self,
        conn: &mut PgConnection,
        zone: &str,
        after: NaiveDateTime,
    ) -> Result<NaiveDateTime> {
        let local = local_time(conn, zone, after).await?;
        let mut date = local.date();
        // The Gregorian calendar repeats every 400 years. Impossible dates are rejected.
        for _ in 0..=146_097 {
            if self.matches(date) {
                let candidates: Vec<_> = self
                    .times
                    .iter()
                    .map(|&minute| date.and_hms_opt(minute / 60, minute % 60, 0).unwrap())
                    .collect();
                // A round trip rejects wall times skipped by a clock change. PostgreSQL
                // resolves an ambiguous wall time to a single occurrence.
                let next = sqlx::query_scalar::<_, NaiveDateTime>(
                    "SELECT utc AT TIME ZONE 'UTC' FROM (
                         SELECT wall, wall AT TIME ZONE $1 AS utc FROM unnest($2::timestamp[]) AS times(wall)
                     ) slots WHERE utc > ($3::timestamp AT TIME ZONE 'UTC')
                     AND utc AT TIME ZONE $1 = wall ORDER BY utc LIMIT 1",
                )
                .bind(zone)
                .bind(candidates)
                .bind(after)
                .fetch_optional(&mut *conn)
                .await?;
                if let Some(next) = next {
                    return Ok(next);
                }
            }
            date = date
                .checked_add_days(Days::new(1))
                .ok_or_else(|| ApiError::bad("Schedule date is out of range"))?;
        }
        Err(invalid("schedule", "Schedule has no future occurrence"))
    }
}

pub(super) async fn validate_zone(conn: &mut PgConnection, zone: &str) -> Result<()> {
    let valid: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_timezone_names WHERE name=$1)")
            .bind(zone)
            .fetch_one(conn)
            .await?;
    if !valid {
        return Err(invalid("timezone", "Expected an IANA timezone name"));
    }
    Ok(())
}

pub(super) async fn local_time(
    conn: &mut PgConnection,
    zone: &str,
    at: NaiveDateTime,
) -> Result<NaiveDateTime> {
    Ok(
        sqlx::query_scalar("SELECT ($1::timestamp AT TIME ZONE 'UTC') AT TIME ZONE $2")
            .bind(at)
            .bind(zone)
            .fetch_one(conn)
            .await?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cron_fields_and_day_matching() {
        assert!(Cron::parse("*/10 * * * *").is_err());
        assert!(Cron::parse("0 12 * 13 *").is_err());
        assert!(Cron::parse("0 0 * *").is_err());
        assert!(Cron::parse("0 0 * * 7/0").is_err());
        let cron = Cron::parse("0,15,30-59/15 8-9 1 12 7").unwrap();
        assert_eq!(cron.times, [480, 495, 510, 525, 540, 555, 570, 585]);
        for (day, matches) in [(1, true), (2, false), (6, true)] {
            assert_eq!(
                cron.matches(NaiveDate::from_ymd_opt(2026, 12, day).unwrap()),
                matches
            );
        }
    }
}
