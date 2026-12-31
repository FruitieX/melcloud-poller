//! The few read-only calls this program makes to the (original) MELCloud API.

use std::{fmt, time::Duration};

use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use ureq::Agent;

pub const DEFAULT_URL: &str = "https://app.melcloud.com/Mitsubishi.Wifi.Client";

/// `LabelType` of an energy report with one value per day.
const DAILY: i64 = 1;

#[derive(Debug)]
pub enum Error {
    /// MELCloud refused the email and password.
    LoginRefused(String),
    /// MELCloud limits this account's requests.
    RateLimited,
    Http(ureq::Error),
    Unexpected(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::LoginRefused(id) => write!(f, "login refused (ErrorId {id})"),
            Error::RateLimited => write!(f, "MELCloud limits our requests"),
            Error::Http(e) => write!(f, "{e}"),
            Error::Unexpected(e) => write!(f, "unexpected answer: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<ureq::Error> for Error {
    fn from(e: ureq::Error) -> Self {
        match e {
            ureq::Error::StatusCode(429) => Error::RateLimited,
            e => Error::Http(e),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Device {
    #[serde(rename = "DeviceID")]
    pub id: i64,
    #[serde(rename = "BuildingID")]
    pub building_id: i64,
    #[serde(rename = "DeviceName")]
    pub name: String,
    #[serde(rename = "Device")]
    details: DeviceDetails,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DeviceDetails {
    device_type: i64,
}

/// A building's structure, or a floor or area in it.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Node {
    devices: Option<Vec<Device>>,
    floors: Option<Vec<Node>>,
    areas: Option<Vec<Node>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Building {
    structure: Node,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct State {
    pub power: bool,
    pub operation_mode: i64,
    pub room_temperature: f64,
    pub set_temperature: f64,
    /// UTC, without an offset.
    last_communication: NaiveDateTime,
}

impl State {
    /// When the unit sent these values. MELCloud keeps serving them while the unit is offline, and its `Offline`
    /// flag is no help: it is also set when nobody has asked for the unit in the last few minutes.
    pub fn reported_at(&self) -> DateTime<Utc> {
        self.last_communication.and_utc()
    }

    pub fn mode(&self) -> &'static str {
        match self.operation_mode {
            1 => "heat",
            2 => "dry",
            3 => "cool",
            7 => "fan",
            8 => "auto",
            _ => "unknown",
        }
    }
}

/// kWh per day and mode.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct EnergyReport {
    /// The first day. Later than asked for when the device is newer.
    from_date: NaiveDateTime,
    label_type: i64,
    labels: Vec<i64>,
    heating: Vec<f64>,
    cooling: Vec<f64>,
    dry: Vec<f64>,
    fan: Vec<f64>,
    auto: Vec<f64>,
    other: Vec<f64>,
}

impl EnergyReport {
    pub fn first_day(&self) -> NaiveDate {
        self.from_date.date()
    }

    pub fn modes(&self) -> [(&'static str, &[f64]); 6] {
        [
            ("heat", &self.heating),
            ("cool", &self.cooling),
            ("dry", &self.dry),
            ("fan", &self.fan),
            ("auto", &self.auto),
            ("other", &self.other),
        ]
    }
}

pub struct Client {
    agent: Agent,
    url: String,
    email: String,
    password: String,
    key: Option<String>,
}

impl Client {
    pub fn new(url: String, email: String, password: String) -> Self {
        let agent = Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(60)))
            .build()
            .into();
        Self {
            agent,
            url,
            email,
            password,
            key: None,
        }
    }

    fn request<T: DeserializeOwned>(&self, path: &str, body: Option<&Value>) -> Result<T, Error> {
        let url = format!("{}/{path}", self.url);
        let key = self.key.as_deref().unwrap_or_default();
        let mut response = match body {
            Some(body) => self
                .agent
                .post(url)
                .header("X-MitsContextKey", key)
                .send_json(body)?,
            None => self.agent.get(url).header("X-MitsContextKey", key).call()?,
        };
        Ok(response.body_mut().read_json()?)
    }

    fn login(&mut self) -> Result<(), Error> {
        self.key = None;
        let answer: Value = self.request(
            "Login/ClientLogin3",
            Some(&json!({
                "Email": self.email,
                "Password": self.password,
                "Language": 0,
                "AppVersion": "1.34.11.0",
                "Persist": true,
                "CaptchaResponse": null,
            })),
        )?;
        match answer["LoginData"]["ContextKey"].as_str() {
            Some(key) => self.key = Some(key.to_owned()),
            None => return Err(Error::LoginRefused(answer["ErrorId"].to_string())),
        }
        Ok(())
    }

    /// Sends a request, logging in first when there is no session or it has expired.
    fn call<T: DeserializeOwned>(&mut self, path: &str, body: Option<&Value>) -> Result<T, Error> {
        if self.key.is_some() {
            match self.request(path, body) {
                Err(Error::Http(ureq::Error::StatusCode(401))) => {}
                result => return result,
            }
        }
        self.login()?;
        self.request(path, body)
    }

    /// The account's air-to-air units.
    pub fn devices(&mut self) -> Result<Vec<Device>, Error> {
        fn collect(node: Node, found: &mut Vec<Device>) {
            found.extend(node.devices.unwrap_or_default());
            for part in [node.floors, node.areas].into_iter().flatten().flatten() {
                collect(part, found);
            }
        }
        let buildings: Vec<Building> = self.call("User/ListDevices", None)?;
        let mut found = Vec::new();
        for building in buildings {
            collect(building.structure, &mut found);
        }
        found.retain(|d| d.details.device_type == 0);
        Ok(found)
    }

    pub fn state(&mut self, device: &Device) -> Result<State, Error> {
        let path = format!(
            "Device/Get?id={}&buildingID={}",
            device.id, device.building_id
        );
        self.call(&path, None)
    }

    /// Daily energy between two dates in the same month (longer reports are not daily).
    /// `None` when MELCloud has no data for them.
    pub fn energy(
        &mut self,
        device: &Device,
        first: NaiveDate,
        last: NaiveDate,
    ) -> Result<Option<EnergyReport>, Error> {
        let report: EnergyReport = self.call(
            "EnergyCost/Report",
            Some(&json!({
                "DeviceId": device.id,
                "FromDate": format!("{first}T00:00:00"),
                "ToDate": format!("{last}T00:00:00"),
                "UseCurrency": false,
            })),
        )?;
        if report.labels.is_empty() {
            return Ok(None);
        }
        if report.label_type != DAILY {
            return Err(Error::Unexpected(format!(
                "energy report {first}..{last} is not daily (LabelType {})",
                report.label_type
            )));
        }
        Ok(Some(report))
    }
}
