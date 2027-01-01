use std::{
    collections::HashMap,
    env,
    process::exit,
    sync::{Arc, atomic::AtomicBool},
    thread::sleep,
    time::{Duration, Instant},
};

use chrono::{DateTime, Days, NaiveDate, TimeDelta, Utc};
use chrono_tz::Tz;
use melcloud_poller::{
    line,
    melcloud::{Client, DEFAULT_URL, Device, Error},
};

/// Home Assistant's default for MELCloud. Accounts that ask much more often get blocked for hours.
const STATE_EVERY: Duration = Duration::from_secs(15 * 60);
const RATE_LIMIT_PAUSE: Duration = Duration::from_secs(2 * 3600);
/// Log a unit as silent after this long.
const SILENT: TimeDelta = TimeDelta::hours(1);
const ENERGY_EVERY: Duration = Duration::from_secs(6 * 3600);
/// Each energy update rewrites the last days, because a unit that was offline reports late.
const ENERGY_DAYS: Days = Days::new(10);
/// After a refused login, wait this long, so a changed password can't lock the account.
const LOGIN_RETRY: Duration = Duration::from_secs(3600);

fn required(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| {
        eprintln!("{name} is not set");
        exit(2)
    })
}

fn optional(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.to_owned())
}

struct Poller {
    cloud: Client,
    devices: Vec<Device>,
    write_url: String,
    token: String,
    tz: Tz,
    silent: bool,
    /// The newest report written per device id.
    written: HashMap<i64, DateTime<Utc>>,
}

impl Poller {
    fn write(&self, lines: &[String]) -> Result<(), Error> {
        if !lines.is_empty() {
            ureq::post(&self.write_url)
                .config()
                .timeout_global(Some(Duration::from_secs(30)))
                .build()
                .header("Authorization", format!("Token {}", self.token))
                .send(lines.join("\n"))?;
        }
        Ok(())
    }

    fn write_state(&mut self) -> Result<(), Error> {
        let now = Utc::now();
        let mut lines = Vec::new();
        let mut reports = Vec::new();
        for device in &self.devices {
            let state = self.cloud.state(device)?;
            reports.push((device.id, state.reported_at()));
            if self.written.get(&device.id) != Some(&state.reported_at()) {
                lines.push(line::state(&device.name, &state));
            }
        }
        let silent = reports.iter().any(|(_, at)| now - *at > SILENT);
        if silent != self.silent {
            self.silent = silent;
            println!(
                "{}",
                if silent {
                    "a unit stopped reporting"
                } else {
                    "all units report again"
                }
            );
        }
        self.write(&lines)?;
        self.written.extend(reports);
        Ok(())
    }

    fn write_energy(&mut self, since: NaiveDate) -> Result<(), Error> {
        let today = Utc::now().with_timezone(&self.tz).date_naive();
        let mut lines = Vec::new();
        for device in &self.devices {
            for (first, last) in line::windows(since, today) {
                if let Some(report) = self.cloud.energy(device, first, last)? {
                    lines.extend(line::energy(&device.name, &report, self.tz));
                }
            }
        }
        self.write(&lines)?;
        println!("energy since {since}: {} rows", lines.len());
        Ok(())
    }

    fn find_devices(&mut self) -> Result<(), Error> {
        if self.devices.is_empty() {
            self.devices = self.cloud.devices()?;
            println!("{} air conditioner(s)", self.devices.len());
        }
        Ok(())
    }

    fn poll(&mut self, energy_due: &mut Instant) -> Result<(), Error> {
        self.find_devices()?;
        self.write_state()?;
        if Instant::now() >= *energy_due {
            let today = Utc::now().with_timezone(&self.tz).date_naive();
            self.write_energy(today - ENERGY_DAYS)?;
            *energy_due = Instant::now() + ENERGY_EVERY;
        }
        Ok(())
    }
}

fn main() {
    // As a container's PID 1, the default action of these signals would be to ignore them.
    for signal in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        signal_hook::flag::register_conditional_shutdown(
            signal,
            0,
            Arc::new(AtomicBool::new(true)),
        )
        .expect("signal handler");
    }

    let cloud = Client::new(
        optional("MELCLOUD_URL", DEFAULT_URL),
        required("MELCLOUD_EMAIL"),
        required("MELCLOUD_PASSWORD"),
    );
    let mut poller = Poller {
        cloud,
        devices: Vec::new(),
        write_url: format!(
            "{}/api/v2/write?org={}&bucket={}&precision=s",
            required("INFLUXDB_URL"),
            optional("INFLUXDB_ORG", "home"),
            optional("INFLUXDB_BUCKET", "melcloud"),
        ),
        token: required("INFLUXDB_TOKEN"),
        tz: optional("TIMEZONE", "UTC").parse().unwrap_or_else(|_| {
            eprintln!("TIMEZONE is not a time zone name");
            exit(2)
        }),
        silent: false,
        written: HashMap::new(),
    };

    let args: Vec<String> = env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => {}
        ["backfill", since] => {
            let Ok(since) = since.parse() else {
                eprintln!("not a date: {since}");
                exit(2)
            };
            if let Err(e) = poller
                .find_devices()
                .and_then(|()| poller.write_energy(since))
            {
                eprintln!("backfill failed: {e}");
                exit(1)
            }
            return;
        }
        _ => {
            eprintln!("usage: melcloud-poller [backfill YYYY-MM-DD]");
            exit(2)
        }
    }

    let mut energy_due = Instant::now();
    loop {
        let wait = match poller.poll(&mut energy_due) {
            Ok(()) => STATE_EVERY,
            Err(e @ Error::LoginRefused(_)) => {
                eprintln!("{e}, next try in an hour");
                LOGIN_RETRY
            }
            Err(e @ Error::RateLimited) => {
                eprintln!("{e}, next try in two hours");
                RATE_LIMIT_PAUSE
            }
            Err(e) => {
                eprintln!("poll failed: {e}");
                STATE_EVERY
            }
        };
        sleep(wait);
    }
}
