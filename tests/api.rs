//! Runs the client against a small fake MELCloud.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
    thread,
};

use chrono::NaiveDate;
use melcloud_poller::{
    line,
    melcloud::{Client, Error},
};

fn date(s: &str) -> NaiveDate {
    s.parse().unwrap()
}

/// Serves the given (status, body) answers in order; returns the URL and the log of "path key" per request.
fn serve(answers: Vec<(u16, String)>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = log.clone();
    thread::spawn(move || {
        for (status, body) in answers {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let (mut key, mut length) = (String::new(), 0);
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                let Some((name, value)) = header.trim().split_once(':') else {
                    break;
                };
                match name.to_ascii_lowercase().as_str() {
                    "x-mitscontextkey" => key = value.trim().to_owned(),
                    "content-length" => length = value.trim().parse().unwrap(),
                    _ => {}
                }
            }
            reader.read_exact(&mut vec![0; length]).unwrap();
            let path = request.split(' ').nth(1).unwrap();
            seen.lock().unwrap().push(format!("{path} {key}"));
            write!(
                reader.get_mut(),
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (url, log)
}

fn client(url: String) -> Client {
    Client::new(url, "sam@example.com".into(), "secret".into())
}

fn login(key: &str) -> (u16, String) {
    (
        200,
        format!(r#"{{"ErrorId":null,"LoginData":{{"ContextKey":"{key}"}}}}"#),
    )
}

fn devices() -> (u16, String) {
    let unit = |id, name, kind| {
        format!(
            r#"{{"DeviceID":{id},"BuildingID":7,"DeviceName":"{name}","Device":{{"DeviceType":{kind}}}}}"#
        )
    };
    let body = format!(
        r#"[{{"Structure":{{"Devices":[{}],"Areas":[],"Floors":[{{"Devices":[],"Areas":[{{"Devices":[{}]}}]}}]}}}}]"#,
        unit(1, "Living room", 0),
        [unit(2, "Office", 0), unit(3, "Boiler", 1)].join(",")
    );
    (200, body)
}

fn report(from: &str, label_type: i64, days: usize) -> (u16, String) {
    let zeros = vec![0.0; days];
    let mut cooling = zeros.clone();
    if let Some(last) = cooling.last_mut() {
        *last = 0.1 + 0.2;
    }
    let labels: Vec<_> = (1..=days).collect();
    let body = format!(
        r#"{{"FromDate":"{from}T00:00:00","LabelType":{label_type},"Labels":{labels:?},"Heating":{zeros:?},"Cooling":{cooling:?},"Dry":{zeros:?},"Fan":{zeros:?},"Auto":{zeros:?},"Other":{zeros:?}}}"#
    );
    (200, body)
}

#[test]
fn finds_nested_units_and_logs_in_again_when_the_session_expires() {
    let state = r#"{"Power":true,"OperationMode":3,"RoomTemperature":23.5,"SetTemperature":21,"Offline":false,"LastCommunication":"2026-07-01T12:00:00.436"}"#;
    let (url, log) = serve(vec![
        login("one"),
        devices(),
        (401, "{}".into()),
        login("two"),
        (200, state.into()),
    ]);
    let mut cloud = client(url);
    let units = cloud.devices().unwrap();
    let names: Vec<_> = units.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["Living room", "Office"]);

    let state = cloud.state(&units[0]).unwrap();
    assert_eq!(
        line::state("Living room", &state),
        r#"ac,device=Living\ room power=true,mode="cool",room_temperature=23.5,set_temperature=21.0 1782907200"#
    );
    assert_eq!(
        *log.lock().unwrap(),
        [
            "/Login/ClientLogin3 ",
            "/User/ListDevices one",
            "/Device/Get?id=1&buildingID=7 one",
            "/Login/ClientLogin3 ",
            "/Device/Get?id=1&buildingID=7 two",
        ]
    );
}

#[test]
fn reports_a_refused_login() {
    let (url, _) = serve(vec![(200, r#"{"ErrorId":1,"LoginData":null}"#.into())]);
    let error = client(url).devices().unwrap_err();
    assert!(
        matches!(&error, Error::LoginRefused(id) if id == "1"),
        "{error}"
    );
}

#[test]
fn recognises_the_rate_limit() {
    let (url, _) = serve(vec![login("one"), (429, "{}".into())]);
    let error = client(url).devices().unwrap_err();
    assert!(matches!(error, Error::RateLimited), "{error}");
}

#[test]
fn stamps_energy_at_local_midnight() {
    let (url, _) = serve(vec![
        login("one"),
        devices(),
        // Clocks go forward on 29 March 2026. The device is newer than the asked start.
        report("2026-03-29", 1, 2),
        report("0001-01-01", 2, 0),
        report("2026-01-01", 2, 12),
    ]);
    let mut cloud = client(url);
    let unit = cloud.devices().unwrap().remove(0);
    let (first, last) = (date("2026-03-01"), date("2026-03-30"));

    let march = cloud.energy(&unit, first, last).unwrap().unwrap();
    let lines = line::energy(&unit.name, &march, chrono_tz::Europe::Helsinki);
    assert_eq!(lines.len(), 12);
    assert_eq!(
        lines[2..4],
        [
            r"ac_energy,device=Living\ room,mode=cool kwh=0.0 1774735200",
            r"ac_energy,device=Living\ room,mode=cool kwh=0.3 1774818000",
        ]
    );
    assert!(cloud.energy(&unit, first, last).unwrap().is_none());
    assert!(cloud.energy(&unit, first, last).is_err());
}

#[test]
fn asks_for_full_windows_even_early_in_the_month() {
    assert_eq!(
        line::windows(date("2026-12-22"), date("2027-01-01")),
        [(date("2026-12-05"), date("2027-01-01"))]
    );
    assert_eq!(
        line::windows(date("2026-12-04"), date("2027-01-01")),
        [
            (date("2026-11-07"), date("2026-12-04")),
            (date("2026-12-05"), date("2027-01-01")),
        ]
    );
}
