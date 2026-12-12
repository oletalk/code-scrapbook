use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::BufReader;
use std::path::PathBuf;
use std::rc::Rc;

/* TODO: shrink font in main calendar so it's a sensible size
 *  format of DTSTART/DTEND seems to be 20190427T130000Z */
#[cfg(test)]
use chrono::TimeZone;
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveTime, Utc};
use gtk::gdk::Display;
use gtk::glib;
use gtk::prelude::*;
use gtk::{Application, ApplicationWindow, CssProvider};
use rrule::{RRuleSet, Tz};

mod reminders;

const APP_ID: &str = "uk.co.oletalk.cal-widget";
const CALENDAR_DIR: &str = ".calendars"; // was ".calendars/all"
const CONFIG_SUBDIR: &str = "cal-widget";
const STYLE_CSS_FILENAME: &str = "style.css";
const DISCLAIMER_STRING: &str =
    "Warning: external changes made to recurring appointments may not be shown in this calendar";
const REMINDER_ICON: &str = "🔔";

/// One parsed event, reduced to just what the widget needs.
#[derive(Clone, Debug)]
struct EventEntry {
    date_start: NaiveDate,
    date_end: Option<NaiveDate>,
    time_start: Option<NaiveTime>,
    time_end: Option<NaiveTime>,
    summary: String,
    location: Option<String>,
    has_reminder: bool,
    all_day: bool,
}

struct ParsedEntry {
    date_part: Option<NaiveDate>,
    time_part: Option<NaiveTime>,
    all_day: bool,
}

impl fmt::Display for EventEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // deal with optional bits
        // let ds = self.date_start.to_string();
        let disp_time = if self.all_day {
            String::from("(all day)")
        } else {
            if let (Some(start_time), Some(end_time)) = (self.time_start, self.time_end) {
                format!(
                    "{}-{}",
                    start_time.format("%H:%M"),
                    end_time.format("%H:%M")
                )
            } else {
                String::from("")
            }
        };
        let disp_location = if let Some(loc) = &self.location {
            format!(" ({})", loc)
        } else {
            String::from("")
        };
        let disp_alarms = if self.has_reminder { REMINDER_ICON } else { "" };
        write!(
            f,
            "{}{} {}\n{}",
            disp_alarms, self.summary, disp_time, disp_location
        )
    }
}

/// Resolves the stylesheet path as `<config_dir>/cal-widget/style.css`
/// (e.g. `~/.config/cal-widget/style.css` on Linux). Returns None if the
/// platform has no config dir.
fn style_css_path() -> Option<PathBuf> {
    dirs::config_dir().map(|c| c.join(CONFIG_SUBDIR).join(STYLE_CSS_FILENAME))
}

fn load_css() {
    let Some(path) = style_css_path() else {
        eprintln!("cal-widget: couldn't resolve a config dir (continuing without custom styles)");
        return;
    };

    let provider = CssProvider::new();
    provider.connect_parsing_error(|_, section, error| {
        eprintln!(
            "cal-widget: CSS parse error: {} (line {})",
            error,
            section.start_location().lines()
        );
    });
    match std::fs::read_to_string(&path) {
        Ok(css) => provider.load_from_data(&css),
        Err(err) => {
            eprintln!(
                "cal-widget: couldn't read {}: {} (continuing without custom styles)",
                path.display(),
                err
            );
            return;
        }
    }

    gtk::style_context_add_provider_for_display(
        &Display::default().expect("no display available"),
        &provider,
        // gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        gtk::STYLE_PROVIDER_PRIORITY_USER,
    );
}

fn main() -> glib::ExitCode {
    // `cal-widget --export-reminders [PATH]` writes the reminders due in the
    // next 15 minutes to a JSON file and exits without opening a window.
    // Handled before GTK sees the arguments, so it also works headless
    // (cron, a systemd timer, a Waybar module).
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--export-reminders") {
        return reminders::run_export_cli(args.get(2).map(PathBuf::from));
    }

    let app = Application::builder().application_id(APP_ID).build();
    app.connect_startup(|_| load_css());
    app.connect_activate(build_ui);
    app.run()
}

fn build_ui(app: &Application) {
    let window = ApplicationWindow::builder()
        .application(app)
        .title("Calendar")
        .default_width(420)
        .default_height(420)
        .build();

    // Root layout: header (nav) + grid, swapped out whenever month changes.
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.set_margin_top(8);
    root.set_margin_bottom(8);
    root.set_margin_start(8);
    root.set_margin_end(8);
    root.add_css_class("rootwin");

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let prev_btn = gtk::Button::from_icon_name("go-previous-symbolic");
    let next_btn = gtk::Button::from_icon_name("go-next-symbolic");
    prev_btn.add_css_class("nav-arrow");
    next_btn.add_css_class("nav-arrow");
    let month_label = gtk::Label::new(None);
    month_label.set_hexpand(true);
    month_label.add_css_class("title-2");

    header.append(&prev_btn);
    header.append(&month_label);
    header.append(&next_btn);

    let grid_container = gtk::Box::new(gtk::Orientation::Vertical, 0);
    grid_container.add_css_class("calendar-frame");

    root.append(&header);
    root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    root.append(&grid_container);

    let disclaimer_row = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let disclaimer = gtk::Label::new(Some(DISCLAIMER_STRING));
    disclaimer.set_hexpand(true);
    disclaimer.add_css_class("disclaimer");
    disclaimer_row.append(&disclaimer);
    root.append(&disclaimer_row);

    let quit_row = gtk::Button::new();
    quit_row.add_css_class("quit-button");
    let quit_label = gtk::Label::new(Some("Quit"));
    quit_label.set_halign(gtk::Align::Fill);
    quit_row.set_child(Some(&quit_label));
    let app_clone = app.clone();
    quit_row.connect_clicked(move |_| {
        app_clone.quit();
    });
    root.append(&quit_row);

    window.set_child(Some(&root));

    // Currently displayed month, as the 1st-of-month date.
    let today = chrono::Local::now().date_naive();
    let shown_month = Rc::new(RefCell::new(
        NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap(),
    ));

    let redraw = {
        let month_label = month_label.clone();
        let grid_container = grid_container.clone();
        let shown_month = shown_month.clone();
        move || {
            let month_start = *shown_month.borrow();
            month_label.set_label(&month_start.format("%B %Y").to_string());

            // Drop the old grid and build a fresh one.
            while let Some(child) = grid_container.first_child() {
                grid_container.remove(&child);
            }

            let events = load_events_for_month(month_start);
            let calendar_grid = build_month_grid(month_start, today, &events);
            grid_container.append(&calendar_grid);
        }
    };
    redraw();

    let redraw_rc = Rc::new(redraw);

    {
        let shown_month = shown_month.clone();
        let redraw_rc = redraw_rc.clone();
        prev_btn.connect_clicked(move |_| {
            let mut m = shown_month.borrow_mut();
            *m = shift_month(*m, -1);
            drop(m);
            redraw_rc();
        });
    }
    {
        let shown_month = shown_month.clone();
        let redraw_rc = redraw_rc.clone();
        next_btn.connect_clicked(move |_| {
            let mut m = shown_month.borrow_mut();
            *m = shift_month(*m, 1);
            drop(m);
            redraw_rc();
        });
    }

    window.present();
}

fn shift_month(d: NaiveDate, delta: i32) -> NaiveDate {
    let mut year = d.year();
    let mut month = d.month() as i32 + delta;
    while month < 1 {
        month += 12;
        year -= 1;
    }
    while month > 12 {
        month -= 12;
        year += 1;
    }
    NaiveDate::from_ymd_opt(year, month as u32, 1).unwrap()
}

/// Build the 7xN grid of day cells for the given month.
fn build_month_grid(
    month_start: NaiveDate,
    today: NaiveDate,
    events: &HashMap<NaiveDate, Vec<EventEntry>>,
) -> gtk::Grid {
    let grid = gtk::Grid::new();
    grid.set_row_spacing(0);
    grid.set_column_spacing(0);
    grid.set_row_homogeneous(true);
    grid.set_column_homogeneous(true);

    let weekday_names = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    for (col, name) in weekday_names.iter().enumerate() {
        let lbl = gtk::Label::new(Some(name));
        lbl.add_css_class("dim-label");
        grid.attach(&lbl, col as i32, 0, 1, 1);
    }

    // ISO weekday: Monday = 1 ... Sunday = 7. Column 0 = Monday.
    let leading_blanks = month_start.weekday().num_days_from_monday();
    let days_in_month = days_in_month(month_start);

    let mut row = 1;
    let mut col = leading_blanks as i32;

    for day in 1..=days_in_month {
        let date = month_start.with_day(day).unwrap();
        let cell = build_day_cell(date, date == today, events.get(&date));
        grid.attach(&cell, col, row, 1, 1);

        col += 1;
        if col > 6 {
            col = 0;
            row += 1;
        }
    }

    grid
}

fn build_day_cell(
    date: NaiveDate,
    is_today: bool,
    day_events: Option<&Vec<EventEntry>>,
) -> gtk::Widget {
    let cell = gtk::Box::new(gtk::Orientation::Vertical, 2);
    cell.set_valign(gtk::Align::Fill);
    cell.set_halign(gtk::Align::Fill);

    let day_label = gtk::Label::new(Some(&date.day().to_string()));
    day_label.set_halign(gtk::Align::Start);
    if is_today {
        day_label.add_css_class("calendar-today");
        day_label.add_css_class("heading");
        cell.add_css_class("day-today");
    }
    cell.append(&day_label);

    if let Some(evts) = day_events {
        // Small marker dot to indicate "has events".
        let tooltip = evts
            .iter()
            // .map(|e| e.summary.clone() + &e.date_start.clone().to_string())
            .map(|e| format!("{e}"))
            .collect::<Vec<_>>()
            .join("\n");
        cell.set_tooltip_text(Some(&tooltip));

        // let marker = gtk::Label::new(Some("•"));
        let marker = gtk::Label::new(Some(&events_tooltip(&tooltip)));
        marker.set_wrap(true);
        marker.set_width_chars(20);
        marker.set_max_width_chars(20);
        marker.add_css_class("accent");
        marker.add_css_class("calendar-entry");
        marker.set_halign(gtk::Align::Start);
        cell.append(&marker);
    }

    // let celltext = gtk::Label::new(Some("hh"));
    // TODO: css
    // celltext.set_halign(gtk::Align::End);
    // cell.append(&celltext);
    cell.add_css_class("card");
    cell.set_margin_top(1);
    cell.set_margin_bottom(0);
    cell.upcast()
}

fn days_in_month(month_start: NaiveDate) -> u32 {
    let next = shift_month(month_start, 1);
    (next - month_start).num_days() as u32
}

fn events_tooltip(allevents: &str) -> String {
    let mut lines = allevents.lines();
    let mut tip = lines.next().unwrap_or("").to_string();
    tip.truncate(50);
    let remaining = lines.count();
    if remaining > 0 {
        format!("{} (+ {})", tip, remaining)
    } else {
        tip
    }
}

/// Scan ~/.calendars/all/**/*.ics and return events that fall within
/// `month_start`'s month, keyed by date.
///
/// Note: this reads UID/RECURRENCE-ID/DTSTART/DTEND/SUMMARY/LOCATION/RRULE/
/// EXDATE/STATUS only. RRULE occurrences are expanded with the `rrule`
/// crate, bounded to the requested month. RECURRENCE-ID overrides (one
/// occurrence of a series edited individually) are matched to their series
/// by UID and replace the original occurrence. Overrides are only matched
/// within the same .ics file, and `RANGE=THISANDFUTURE` isn't handled.
/// TZID params on DTSTART/DTEND/RRULE/EXDATE/RECURRENCE-ID aren't handled.
fn load_events_for_month(month_start: NaiveDate) -> HashMap<NaiveDate, Vec<EventEntry>> {
    let mut out: HashMap<NaiveDate, Vec<EventEntry>> = HashMap::new();

    let Some(dir) = calendar_dir() else {
        return out;
    };
    if !dir.exists() {
        return out;
    }

    let month_end = shift_month(month_start, 1);

    for entry in walkdir::WalkDir::new(&dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter(|e| e.path().extension().map(|x| x == "ics").unwrap_or(false))
    {
        let path = entry.path().to_path_buf();
        for ev in parse_ics_file(&path, month_start, month_end) {
            if ev.date_start >= month_start && ev.date_start < month_end {
                out.entry(ev.date_start).or_default().push(ev);
            }
        }
    }

    for v in out.values_mut() {
        v.sort_by(|a, b| a.date_start.cmp(&b.date_start));
    }

    out
}

fn calendar_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(CALENDAR_DIR))
}

/// One VEVENT's relevant properties, kept as raw strings. Turning these
/// into `EventEntry`s is a second step, because an override (a VEVENT with
/// RECURRENCE-ID) can appear before or after the master it modifies, so all
/// VEVENTs in a file have to be read before any RRULE is expanded.
struct RawEvent {
    uid: Option<String>,
    recurrence_id: Option<String>,
    dtstart: Option<String>,
    dtend: Option<String>,
    rrule: Option<String>,
    exdates: Vec<String>,
    summary: String,
    location: Option<String>,
    cancelled: bool,
    alarms: Vec<RawAlarm>,
}

/// One VALARM inside a VEVENT, kept as raw strings like `RawEvent`.
struct RawAlarm {
    /// TRIGGER value: a duration ("-PT15M") or, with VALUE=DATE-TIME,
    /// an absolute UTC time ("20261205T180000Z").
    trigger: Option<String>,
    /// TRIGGER;RELATED=END — the duration counts from the event's end.
    trigger_related_end: bool,
    /// TRIGGER;VALUE=DATE-TIME — `trigger` is an absolute time.
    trigger_absolute: bool,
    action: Option<String>,
    description: Option<String>,
    /// REPEAT count and the DURATION between repeats.
    repeat: u32,
    repeat_interval: Option<String>,
}

/// Pass 1: read every VEVENT in the file into a `RawEvent`.
fn read_raw_events(path: &PathBuf) -> Vec<RawEvent> {
    let mut events = Vec::new();

    let file = match File::open(path) {
        Ok(f) => f,
        Err(_) => return events,
    };
    let parser = ical::IcalParser::new(BufReader::new(file));

    for cal in parser.filter_map(|c| c.ok()) {
        for vevent in cal.events {
            let mut raw = RawEvent {
                uid: None,
                recurrence_id: None,
                dtstart: None,
                dtend: None,
                rrule: None,
                exdates: Vec::new(),
                summary: String::from("(untitled)"),
                location: None,
                cancelled: false,
                alarms: Vec::new(),
            };

            for prop in &vevent.properties {
                let Some(value) = &prop.value else {
                    continue;
                };
                match prop.name.as_str() {
                    "UID" => raw.uid = Some(value.clone()),
                    "RECURRENCE-ID" => raw.recurrence_id = Some(value.clone()),
                    "DTSTART" => raw.dtstart = Some(value.clone()),
                    "DTEND" => raw.dtend = Some(value.clone()),
                    "RRULE" => raw.rrule = Some(value.clone()),
                    "EXDATE" => raw.exdates.push(value.clone()),
                    "SUMMARY" => raw.summary = value.clone(),
                    "LOCATION" => raw.location = Some(value.clone()),
                    "STATUS" => raw.cancelled = value.eq_ignore_ascii_case("CANCELLED"),
                    _ => {}
                }
            }

            for valarm in &vevent.alarms {
                let mut alarm = RawAlarm {
                    trigger: None,
                    trigger_related_end: false,
                    trigger_absolute: false,
                    action: None,
                    description: None,
                    repeat: 0,
                    repeat_interval: None,
                };
                for prop in &valarm.properties {
                    let Some(value) = &prop.value else {
                        continue;
                    };
                    match prop.name.as_str() {
                        "TRIGGER" => {
                            alarm.trigger = Some(value.clone());
                            for (name, values) in prop.params.iter().flatten() {
                                let has =
                                    |v: &str| values.iter().any(|x| x.eq_ignore_ascii_case(v));
                                match name.as_str() {
                                    "RELATED" => alarm.trigger_related_end = has("END"),
                                    "VALUE" => alarm.trigger_absolute = has("DATE-TIME"),
                                    _ => {}
                                }
                            }
                        }
                        "ACTION" => alarm.action = Some(value.clone()),
                        "DESCRIPTION" => alarm.description = Some(value.clone()),
                        "REPEAT" => alarm.repeat = value.trim().parse().unwrap_or(0),
                        "DURATION" => alarm.repeat_interval = Some(value.clone()),
                        _ => {}
                    }
                }
                raw.alarms.push(alarm);
            }

            events.push(raw);
        }
    }

    events
}

/// Pass 2: turn the raw VEVENTs into display entries.
///
/// A VEVENT with RECURRENCE-ID is an edit of a single occurrence of the
/// series sharing its UID. RECURRENCE-ID holds the occurrence's *original*
/// start, so it is added to the master's EXDATEs (the original occurrence
/// disappears), while the override itself is shown as an ordinary event at
/// its own, possibly different, DTSTART/DTEND.
fn parse_ics_file(path: &PathBuf, month_start: NaiveDate, month_end: NaiveDate) -> Vec<EventEntry> {
    let raw_events = read_raw_events(path);
    let overridden = overridden_occurrences(&raw_events);

    let mut results = Vec::new();

    for ev in &raw_events {
        // A cancelled override still suppresses its original occurrence
        // (it is in `overridden` above); it just isn't displayed itself.
        if ev.cancelled {
            continue;
        }

        let (Some(raw_start), Some(raw_end)) = (&ev.dtstart, &ev.dtend) else {
            continue;
        };
        let (parseddate_start, parseddate_end) =
            (parse_ics_date(raw_start), parse_ics_date(raw_end));
        let (Some(base_date_start), Some(base_date_end)) =
            (parseddate_start.date_part, parseddate_end.date_part)
        else {
            continue;
        };

        match (&ev.rrule, &ev.recurrence_id) {
            // Master of a recurring series: expand, minus its own EXDATEs
            // and minus any occurrences that have been overridden.
            (Some(rrule_value), None) => {
                let mut exdates = ev.exdates.clone();
                if let Some(rids) = ev.uid.as_deref().and_then(|u| overridden.get(u)) {
                    exdates.extend(rids.iter().map(|r| r.to_string()));
                }

                let duration_days = (base_date_end - base_date_start).num_days();
                match expand_recurrence(raw_start, rrule_value, &exdates, month_start, month_end) {
                    Ok(occurrences) => {
                        for occ_start in occurrences {
                            results.push(EventEntry {
                                date_start: occ_start,
                                time_start: parseddate_start.time_part,
                                date_end: Some(occ_start + Duration::days(duration_days)),
                                time_end: parseddate_end.time_part,
                                location: ev.location.clone(),
                                summary: ev.summary.clone(),
                                has_reminder: !ev.alarms.is_empty(),
                                all_day: parseddate_start.all_day,
                            });
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "cal-widget: couldn't expand RRULE for '{}' in {}: {err}",
                            ev.summary,
                            path.display()
                        );
                    }
                }
            }
            // Plain one-off event, or an override of a single occurrence.
            _ => {
                results.push(EventEntry {
                    date_start: base_date_start,
                    time_start: parseddate_start.time_part,
                    date_end: Some(base_date_end),
                    time_end: parseddate_end.time_part,
                    location: ev.location.clone(),
                    summary: ev.summary.clone(),
                    has_reminder: !ev.alarms.is_empty(),
                    all_day: parseddate_start.all_day,
                });
            }
        }
    }

    results
}

/// uid -> original start (RECURRENCE-ID) of every occurrence that has been
/// overridden by a separate VEVENT in the same file.
fn overridden_occurrences(raw_events: &[RawEvent]) -> HashMap<&str, Vec<&str>> {
    let mut overridden: HashMap<&str, Vec<&str>> = HashMap::new();
    for ev in raw_events {
        if let (Some(uid), Some(rid)) = (&ev.uid, &ev.recurrence_id) {
            overridden
                .entry(uid.as_str())
                .or_default()
                .push(rid.as_str());
        }
    }
    overridden
}

/// Expands an RRULE into concrete occurrence dates, bounded to a padded
/// window around `[window_start, window_end)`. Callers should still
/// filter the result against the exact window, since the padding exists
/// only to sidestep before()/after() boundary edge cases.
///
/// Limitation: assumes `dtstart_raw`/`exdate_raws` are either UTC
/// ("...Z") or floating date-times/all-day values, matching the rest of
/// this app's DTSTART handling — TZID params aren't resolved.
fn expand_recurrence(
    dtstart_raw: &str,
    rrule_raw: &str,
    exdate_raws: &[String],
    window_start: NaiveDate,
    window_end: NaiveDate,
) -> Result<Vec<NaiveDate>, String> {
    // Pad a day on each side so we don't have to reason about whether
    // after()/before() are inclusive at midnight; the caller re-filters
    // to the exact month anyway.
    let after = (window_start - Duration::days(1))
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc();
    let before = (window_end + Duration::days(1))
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc();

    let occurrences =
        expand_recurrence_between(dtstart_raw, rrule_raw, exdate_raws, after, before)?;
    Ok(occurrences.into_iter().map(|dt| dt.date_naive()).collect())
}

/// Expands an RRULE into concrete occurrence start times between `after`
/// and `before` (the rrule crate treats both bounds as inclusive). Same
/// UTC/floating/all-day limitations as `expand_recurrence`; floating
/// values are interpreted by the rrule crate as local time.
fn expand_recurrence_between(
    dtstart_raw: &str,
    rrule_raw: &str,
    exdate_raws: &[String],
    after: DateTime<Utc>,
    before: DateTime<Utc>,
) -> Result<Vec<DateTime<Tz>>, String> {
    let dtstart_text = normalize_dt_for_rrule(dtstart_raw);
    let mut rrule_text = format!(
        "DTSTART:{}\nRRULE:{}",
        dtstart_text,
        match_until_to_dtstart(rrule_raw, &dtstart_text)
    );

    // EXDATE values may arrive as one comma-separated list per property,
    // and there can be more than one EXDATE property; flatten both.
    let exdate_all: Vec<String> = exdate_raws
        .iter()
        .flat_map(|raw| raw.split(',').map(normalize_dt_for_rrule))
        .collect();
    if !exdate_all.is_empty() {
        rrule_text.push_str(&format!("\nEXDATE:{}", exdate_all.join(",")));
    }

    let rrule_set: RRuleSet = rrule_text
        .parse()
        .map_err(|e| format!("bad RRULE '{rrule_raw}': {e}"))?;

    // 1000 occurrences is generous for anything landing in a ~1-month
    // window short of a sub-hourly RRULE, which isn't a realistic
    // calendar appointment.
    let result = rrule_set
        .after(after.with_timezone(&Tz::UTC))
        .before(before.with_timezone(&Tz::UTC))
        .all(1000);

    Ok(result.dates)
}

/// RFC 5545 requires UNTIL to be the same kind of value as DTSTART, and the
/// rrule crate enforces it: a UTC DTSTART needs a UTC UNTIL. All-day events
/// have a date-only UNTIL ("UNTIL=20260609") but their DTSTART is pinned to
/// a date-time by `normalize_dt_for_rrule`, so give a date-only UNTIL the
/// same form (midnight, UTC or floating) as the DTSTART it belongs to.
/// UNTIL is inclusive, so an occurrence on the UNTIL date itself is kept.
fn match_until_to_dtstart(rrule_raw: &str, dtstart_text: &str) -> String {
    let suffix = if dtstart_text.ends_with('Z') {
        "T000000Z"
    } else {
        "T000000"
    };
    rrule_raw
        .split(';')
        .map(|part| match part.split_once('=') {
            Some((name, value)) if name.eq_ignore_ascii_case("UNTIL") && !value.contains('T') => {
                format!("{name}={value}{suffix}")
            }
            _ => part.to_string(),
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// All-day RRULE/EXDATE values ("20260817") have no time component;
/// the rrule crate's textual parser wants a full DATE-TIME, so pin
/// them to UTC midnight.
fn normalize_dt_for_rrule(raw: &str) -> String {
    if raw.contains('T') {
        raw.to_string()
    } else {
        format!("{raw}T000000Z")
    }
}

/// Parses the date portion out of an ICS DTSTART value. Handles both
/// all-day values ("20260817") and date-time values
/// ("20260817T090000" / "20260817T090000Z").
fn parse_ics_date(raw: &str) -> ParsedEntry {
    let mut splitter = raw.split('T');

    let date_part = splitter.next().unwrap_or(raw);
    let all_day = !raw.contains('T');
    let ntime = if all_day {
        None
    } else {
        let mut time_part = String::from(splitter.next().unwrap_or(""));
        time_part.truncate(6);
        // println!("parsing time: {}", time_part);
        NaiveTime::parse_from_str(&time_part, "%H%M%S").ok()
    };
    let ndate = NaiveDate::parse_from_str(date_part, "%Y%m%d").ok();

    // Some((ndate.unwrap(), ntime.unwrap(), all_day))
    ParsedEntry {
        date_part: ndate,
        time_part: ntime,
        all_day,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE: &str = "FREQ=WEEKLY;WKST=MO;UNTIL=20260609;INTERVAL=4;BYDAY=WE";

    fn dates(dtstart: &str, rule: &str, from: (i32, u32, u32), to: (i32, u32, u32)) -> Vec<String> {
        let d = |(y, m, d)| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        expand_recurrence(dtstart, rule, &[], d(from), d(to))
            .unwrap()
            .into_iter()
            .map(|d| d.to_string())
            .collect()
    }

    #[test]
    fn all_day_rule_with_date_until_expands() {
        // The TheFishPeople delivery: all-day DTSTART + date-only UNTIL.
        let got = dates("20260121", RULE, (2026, 1, 1), (2026, 12, 31));
        assert_eq!(
            got,
            [
                "2026-01-21",
                "2026-02-18",
                "2026-03-18",
                "2026-04-15",
                "2026-05-13"
            ]
        );
    }

    #[test]
    fn until_date_is_inclusive() {
        // Weekly on Tuesdays; 9 June 2026 is a Tuesday and equals UNTIL.
        let got = dates(
            "20260602",
            "FREQ=WEEKLY;UNTIL=20260609",
            (2026, 6, 1),
            (2026, 6, 30),
        );
        assert_eq!(got, ["2026-06-02", "2026-06-09"]);
    }

    #[test]
    fn until_is_rewritten_to_match_dtstart() {
        assert_eq!(
            match_until_to_dtstart(RULE, "20260121T000000Z"),
            "FREQ=WEEKLY;WKST=MO;UNTIL=20260609T000000Z;INTERVAL=4;BYDAY=WE"
        );
        assert_eq!(
            match_until_to_dtstart(RULE, "20260121T000000"),
            "FREQ=WEEKLY;WKST=MO;UNTIL=20260609T000000;INTERVAL=4;BYDAY=WE"
        );
        // Already a date-time: untouched.
        let timed = "FREQ=DAILY;UNTIL=20260609T090000Z";
        assert_eq!(match_until_to_dtstart(timed, "20260121T090000Z"), timed);
        // No UNTIL: untouched.
        assert_eq!(
            match_until_to_dtstart("FREQ=DAILY;COUNT=3", "20260121T090000Z"),
            "FREQ=DAILY;COUNT=3"
        );
    }

    #[test]
    fn timed_utc_rule_still_expands() {
        let got = dates(
            "20260121T090000Z",
            "FREQ=DAILY;UNTIL=20260123T090000Z",
            (2026, 1, 1),
            (2026, 2, 1),
        );
        assert_eq!(got, ["2026-01-21", "2026-01-22", "2026-01-23"]);
    }

    #[test]
    fn floating_all_day_start_as_used_by_reminders() {
        // reminders.rs pins all-day starts to floating local midnight.
        let from = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let to = Utc.with_ymd_and_hms(2026, 12, 31, 0, 0, 0).unwrap();
        let got = expand_recurrence_between("20260121T000000", RULE, &[], from, to).unwrap();
        assert_eq!(got.len(), 5);
    }
}
