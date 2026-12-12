//! Reminders (VALARMs) that fire within the next few minutes, exported to
//! a JSON file.
//!
//! A "reminder" here is a VALARM inside a VEVENT. Its fire time is worked
//! out from TRIGGER: either a duration relative to the event's start
//! (default) or end (`RELATED=END`), or an absolute UTC time
//! (`VALUE=DATE-TIME`). REPEAT/DURATION produce extra fire times.
//! Recurring events are expanded the same way as for the month grid, so
//! EXDATEs, RECURRENCE-ID overrides and cancelled occurrences are honoured.
//!
//! Times: "...Z" values are UTC; floating values and all-day dates are
//! taken as local time. As elsewhere in this app, TZID parameters aren't
//! resolved, so a TZID'd time is treated as local.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde::Serialize;

use crate::{
    calendar_dir, expand_recurrence_between, overridden_occurrences, read_raw_events, RawAlarm,
};

/// How far ahead to look for reminders.
pub const REMINDER_WINDOW_MINUTES: i64 = 15;
const EXPORT_FILENAME: &str = "upcoming-reminders.json";

#[derive(Serialize)]
struct ReminderExport {
    generated_at: DateTime<Local>,
    window_minutes: i64,
    reminders: Vec<Reminder>,
}

/// One reminder that fires inside the window.
#[derive(Serialize, Debug, Clone)]
pub struct Reminder {
    /// When the alarm fires.
    pub trigger_at: DateTime<Local>,
    /// Seconds from `generated_at` until it fires.
    pub seconds_until: i64,
    pub summary: String,
    pub location: Option<String>,
    /// The VALARM's own DESCRIPTION, if any.
    pub description: Option<String>,
    /// DISPLAY, AUDIO, EMAIL, ...
    pub action: String,
    /// Start/end of the (occurrence of the) event the alarm belongs to.
    pub event_start: DateTime<Local>,
    pub event_end: DateTime<Local>,
    pub all_day: bool,
    pub uid: Option<String>,
    pub source_file: PathBuf,
}

/// All reminders across `~/.calendars` whose fire time falls within
/// `[now, now + window]`, soonest first.
pub fn upcoming_reminders(now: DateTime<Utc>, window: Duration) -> Vec<Reminder> {
    let mut out = Vec::new();
    let Some(dir) = calendar_dir() else {
        return out;
    };
    if !dir.exists() {
        return out;
    }

    let to = now + window;
    for entry in walkdir::WalkDir::new(&dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter(|e| e.path().extension().map(|x| x == "ics").unwrap_or(false))
    {
        out.extend(reminders_in_file(entry.path(), now, to));
    }

    for r in &mut out {
        r.seconds_until = (r.trigger_at.with_timezone(&Utc) - now).num_seconds();
    }
    out.sort_by(|a, b| {
        a.trigger_at
            .cmp(&b.trigger_at)
            .then_with(|| a.summary.cmp(&b.summary))
    });
    out
}

/// Collects the reminders due in the next `REMINDER_WINDOW_MINUTES` and
/// writes them to `path` as JSON. The file is written to a temporary name
/// and renamed into place, so a reader never sees a half-written file.
/// Returns how many reminders were written.
pub fn export_upcoming_reminders(path: &Path) -> io::Result<usize> {
    let now = Utc::now();
    let reminders = upcoming_reminders(now, Duration::minutes(REMINDER_WINDOW_MINUTES));
    let count = reminders.len();

    let export = ReminderExport {
        generated_at: now.with_timezone(&Local),
        window_minutes: REMINDER_WINDOW_MINUTES,
        reminders,
    };
    let json = serde_json::to_string_pretty(&export).map_err(io::Error::other)?;

    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(".tmp");
    let tmp = PathBuf::from(tmp_name);
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(json.as_bytes())?;
        f.write_all(b"\n")?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(count)
}

/// Default export location: `<cache_dir>/cal-widget/upcoming-reminders.json`
/// (e.g. `~/.cache/cal-widget/upcoming-reminders.json`).
pub fn default_export_path() -> Option<PathBuf> {
    dirs::cache_dir().map(|c| c.join(crate::CONFIG_SUBDIR).join(EXPORT_FILENAME))
}

/// Entry point for `cal-widget --export-reminders [PATH]`.
pub fn run_export_cli(path: Option<PathBuf>) -> glib::ExitCode {
    let Some(path) = path.or_else(default_export_path) else {
        eprintln!("cal-widget: no output path given and couldn't resolve a cache dir");
        return glib::ExitCode::FAILURE;
    };
    match export_upcoming_reminders(&path) {
        Ok(n) => {
            if n > 0 {
                println!("cal-widget: wrote {n} reminder(s) to {}", path.display());
            }
            glib::ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("cal-widget: couldn't write {}: {err}", path.display());
            glib::ExitCode::FAILURE
        }
    }
}

enum Trigger {
    /// Offset from the event's start, or from its end if `from_end`.
    Relative {
        offset: Duration,
        from_end: bool,
    },
    Absolute(DateTime<Utc>),
}

impl Trigger {
    fn from_alarm(alarm: &RawAlarm) -> Option<Trigger> {
        let raw = alarm.trigger.as_deref()?.trim();
        // VALUE=DATE-TIME is the formal marker, but accept a bare
        // date-time too since some writers omit the parameter.
        if alarm.trigger_absolute || !raw.trim_start_matches(['+', '-']).starts_with('P') {
            return ics_to_utc(raw).map(Trigger::Absolute);
        }
        Some(Trigger::Relative {
            offset: parse_ics_duration(raw)?,
            from_end: alarm.trigger_related_end,
        })
    }
}

fn reminders_in_file(path: &Path, from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<Reminder> {
    let raw_events = read_raw_events(&path.to_path_buf());
    let overridden = overridden_occurrences(&raw_events);
    let mut out = Vec::new();

    for ev in &raw_events {
        // A cancelled override still suppresses the original occurrence
        // (via `overridden`); it just has no reminders of its own.
        if ev.cancelled || ev.alarms.is_empty() {
            continue;
        }
        let Some(raw_start) = ev.dtstart.as_deref() else {
            continue;
        };
        let Some(start) = ics_to_utc(raw_start) else {
            continue;
        };
        let end = ev.dtend.as_deref().and_then(ics_to_utc).unwrap_or(start);
        let length = end - start;
        let all_day = !raw_start.contains('T');

        let mut push = |trigger_at: DateTime<Utc>, occ_start: DateTime<Utc>, alarm: &RawAlarm| {
            out.push(Reminder {
                trigger_at: trigger_at.with_timezone(&Local),
                seconds_until: 0, // filled in by the caller
                summary: ev.summary.clone(),
                location: ev.location.clone(),
                description: alarm.description.clone(),
                action: alarm.action.clone().unwrap_or_else(|| "DISPLAY".into()),
                event_start: occ_start.with_timezone(&Local),
                event_end: (occ_start + length).with_timezone(&Local),
                all_day,
                uid: ev.uid.clone(),
                source_file: path.to_path_buf(),
            });
        };

        for alarm in &ev.alarms {
            let Some(trigger) = Trigger::from_alarm(alarm) else {
                eprintln!(
                    "cal-widget: skipping alarm with unreadable TRIGGER {:?} on '{}' in {}",
                    alarm.trigger,
                    ev.summary,
                    path.display()
                );
                continue;
            };
            let repeats = repeat_offsets(alarm);
            let last_repeat = *repeats.last().unwrap_or(&Duration::zero());

            match trigger {
                Trigger::Absolute(at) => {
                    for r in &repeats {
                        let fire = at + *r;
                        if fire >= from && fire <= to {
                            push(fire, start, alarm);
                        }
                    }
                }
                Trigger::Relative { offset, from_end } => {
                    // fire = occurrence start + shift + repeat
                    let shift = offset + if from_end { length } else { Duration::zero() };

                    let occurrences: Vec<DateTime<Utc>> = match (&ev.rrule, &ev.recurrence_id) {
                        (Some(rrule_value), None) => {
                            let mut exdates = ev.exdates.clone();
                            if let Some(rids) = ev.uid.as_deref().and_then(|u| overridden.get(u)) {
                                exdates.extend(rids.iter().map(|r| r.to_string()));
                            }
                            // All-day values are pinned to local midnight
                            // (a floating time) rather than UTC midnight,
                            // so an all-day alarm fires at the right local
                            // time.
                            let (dtstart_rr, exdates_rr) = if all_day {
                                (
                                    floating_midnight(raw_start),
                                    exdates
                                        .iter()
                                        .map(|x| {
                                            x.split(',')
                                                .map(floating_midnight)
                                                .collect::<Vec<_>>()
                                                .join(",")
                                        })
                                        .collect(),
                                )
                            } else {
                                (raw_start.to_string(), exdates)
                            };

                            // Occurrence starts that could produce a fire
                            // time in [from, to], padded a minute each side;
                            // fire times are re-filtered exactly below.
                            let lo = from - shift - last_repeat - Duration::minutes(1);
                            let hi = to - shift + Duration::minutes(1);
                            match expand_recurrence_between(
                                &dtstart_rr,
                                rrule_value,
                                &exdates_rr,
                                lo,
                                hi,
                            ) {
                                Ok(v) => v.into_iter().map(|d| d.with_timezone(&Utc)).collect(),
                                Err(err) => {
                                    eprintln!(
                                        "cal-widget: couldn't expand RRULE for '{}' in {}: {err}",
                                        ev.summary,
                                        path.display()
                                    );
                                    Vec::new()
                                }
                            }
                        }
                        // One-off event, or an override of one occurrence.
                        _ => vec![start],
                    };

                    for occ in occurrences {
                        for r in &repeats {
                            let fire = occ + shift + *r;
                            if fire >= from && fire <= to {
                                push(fire, occ, alarm);
                            }
                        }
                    }
                }
            }
        }
    }

    out
}

/// Offsets of each firing relative to the first: always 0, plus one per
/// REPEAT spaced by DURATION.
fn repeat_offsets(alarm: &RawAlarm) -> Vec<Duration> {
    let mut v = vec![Duration::zero()];
    if let Some(step) = alarm
        .repeat_interval
        .as_deref()
        .and_then(parse_ics_duration)
    {
        if step > Duration::zero() {
            // Cap REPEAT so a silly value can't blow up the loop.
            for i in 1..=alarm.repeat.min(100) {
                v.push(step * i as i32);
            }
        }
    }
    v
}

/// "20261205" -> "20261205T000000" (floating, i.e. local, midnight).
/// Date-time values are returned unchanged.
fn floating_midnight(raw: &str) -> String {
    if raw.contains('T') {
        raw.to_string()
    } else {
        format!("{raw}T000000")
    }
}

/// Converts an ICS DATE or DATE-TIME value to a UTC instant. "...Z" is UTC;
/// floating date-times and all-day dates are local time.
fn ics_to_utc(raw: &str) -> Option<DateTime<Utc>> {
    let raw = raw.trim();
    if let Some(utc) = raw.strip_suffix('Z') {
        NaiveDateTime::parse_from_str(utc, "%Y%m%dT%H%M%S")
            .ok()
            .map(|n| n.and_utc())
    } else if raw.contains('T') {
        local_to_utc(NaiveDateTime::parse_from_str(raw, "%Y%m%dT%H%M%S").ok()?)
    } else {
        local_to_utc(
            NaiveDate::parse_from_str(raw, "%Y%m%d")
                .ok()?
                .and_hms_opt(0, 0, 0)?,
        )
    }
}

fn local_to_utc(naive: NaiveDateTime) -> Option<DateTime<Utc>> {
    // `earliest` resolves the ambiguous hour when clocks go back; a time
    // that doesn't exist (clocks going forward) yields None.
    Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|d| d.with_timezone(&Utc))
}

/// Parses an RFC 5545 duration: `[+|-]P[nW][nD][T[nH][nM][nS]]`,
/// e.g. "-PT15M", "P1D", "-P1DT2H", "PT0S".
fn parse_ics_duration(raw: &str) -> Option<Duration> {
    let s = raw.trim();
    let (negative, s) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let s = s.strip_prefix('P')?;

    let mut total = Duration::zero();
    let mut num = String::new();
    let mut in_time = false;
    let mut saw_component = false;
    for c in s.chars() {
        match c {
            '0'..='9' => num.push(c),
            'T' if !in_time && num.is_empty() => in_time = true,
            'W' | 'D' | 'H' | 'M' | 'S' => {
                let n: i64 = num.parse().ok()?;
                num.clear();
                saw_component = true;
                total += match (c, in_time) {
                    ('W', false) => Duration::weeks(n),
                    ('D', false) => Duration::days(n),
                    ('H', true) => Duration::hours(n),
                    ('M', true) => Duration::minutes(n),
                    ('S', true) => Duration::seconds(n),
                    _ => return None,
                };
            }
            _ => return None,
        }
    }
    if !num.is_empty() || !saw_component {
        return None;
    }
    Some(if negative { -total } else { total })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_ics_duration("-PT15M"), Some(Duration::minutes(-15)));
        assert_eq!(parse_ics_duration("PT0S"), Some(Duration::zero()));
        assert_eq!(parse_ics_duration("+P1D"), Some(Duration::days(1)));
        assert_eq!(
            parse_ics_duration("-P1DT2H30M"),
            Some(-(Duration::days(1) + Duration::hours(2) + Duration::minutes(30)))
        );
        assert_eq!(parse_ics_duration("P2W"), Some(Duration::weeks(2)));
        assert_eq!(parse_ics_duration("P"), None);
        assert_eq!(parse_ics_duration("PT"), None);
        assert_eq!(parse_ics_duration("P1H"), None); // H must follow T
        assert_eq!(parse_ics_duration("PT15"), None);
    }
}
