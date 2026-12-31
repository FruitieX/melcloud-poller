# melcloud-poller

Reads Mitsubishi Electric air conditioners from the original [MELCloud](https://app.melcloud.com) and writes them
to anything that accepts InfluxDB v2 line protocol. It only reads: it never changes a unit's settings.

- `ac` (tag `device`): `power`, `mode`, `room_temperature` and `set_temperature`, every 15 minutes, stamped with the
  time the unit reported them. There are no new points while the unit is offline.
- `ac_energy` (tags `device`, `mode`): `kwh` per day from the unit's own energy report, every 6 hours. The last
  10 days are sent again each time, so the store must replace points with the same tags and time.

MELCloud has no published limit, but it blocks accounts that ask too often for a few hours. 15 minutes is also Home
Assistant's default. After a 429 answer the poller waits 2 hours.

`melcloud-poller backfill 2024-01-01` loads the energy history from that date and exits.

## Configuration

| Variable | Default | |
| --- | --- | --- |
| `MELCLOUD_EMAIL`, `MELCLOUD_PASSWORD` | required | the MELCloud app's login |
| `INFLUXDB_URL`, `INFLUXDB_TOKEN` | required | e.g. `http://influxdb.example.com:8086` |
| `INFLUXDB_ORG`, `INFLUXDB_BUCKET` | `home`, `melcloud` | |
| `TIMEZONE` | `UTC` | the zone the units' days are in, e.g. `Europe/Helsinki` |

## Development

`nix develop`, then `cargo test`. The tests run against a fake MELCloud. Pushes to `main` build
`ghcr.io/fruitiex/melcloud-poller` and deploy it through [FruitieX/homelab](https://github.com/FruitieX/homelab).
