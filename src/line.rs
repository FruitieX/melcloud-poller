//! InfluxDB line protocol, with timestamps in seconds.

use chrono::{Datelike, Days, Months, NaiveDate, NaiveTime, TimeZone};
use chrono_tz::Tz;

use crate::melcloud::{EnergyReport, State};

fn tag(value: &str) -> String {
    value
        .replace('\\', "")
        .replace(',', "\\,")
        .replace('=', "\\=")
        .replace(' ', "\\ ")
}

/// Stamped with the time the unit reported.
pub fn state(device: &str, state: &State) -> String {
    format!(
        "ac,device={} power={},mode=\"{}\",room_temperature={:?},set_temperature={:?} {}",
        tag(device),
        state.power,
        state.mode(),
        state.room_temperature,
        state.set_temperature,
        state.reported_at().timestamp()
    )
}

/// One line per day and mode, stamped at the local start of the day.
pub fn energy(device: &str, report: &EnergyReport, tz: Tz) -> Vec<String> {
    let device = tag(device);
    let mut lines = Vec::new();
    for (mode, days) in report.modes() {
        for (day, kwh) in report.first_day().iter_days().zip(days) {
            let start = tz
                .from_local_datetime(&day.and_time(NaiveTime::MIN))
                .earliest()
                // Some zones skip midnight when the clocks change.
                .unwrap_or_else(|| tz.from_utc_datetime(&day.and_time(NaiveTime::MIN)));
            // The report has rounding noise such as 0.30000000000000004.
            let kwh = (kwh * 1000.0).round() / 1000.0;
            lines.push(format!(
                "ac_energy,device={device},mode={mode} kwh={kwh:?} {}",
                start.timestamp()
            ));
        }
    }
    lines
}

/// Splits a range of dates (both included) at month boundaries.
pub fn months(mut first: NaiveDate, last: NaiveDate) -> Vec<(NaiveDate, NaiveDate)> {
    let mut ranges = Vec::new();
    while first <= last {
        let next = first.with_day(1).unwrap() + Months::new(1);
        ranges.push((first, last.min(next - Days::new(1))));
        first = next;
    }
    ranges
}
