//! Cached answers would otherwise carry the `time_zone.current_time` of the
//! moment they were fetched. This recomputes the time-dependent fields from
//! `time_zone.id` at serve time.
//!
//! Time zones come from the system database (distroless ships tzdata), with
//! jiff's bundled copy as the fallback.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::Value;

pub fn refresh(value: &mut Value, now: Timestamp) {
    let Some(time_zone) = value.get_mut("time_zone").and_then(Value::as_object_mut) else {
        return;
    };
    let Some(zone) = time_zone
        .get("id")
        .and_then(Value::as_str)
        .and_then(|id| TimeZone::get(id).ok())
    else {
        return;
    };

    let info = zone.to_offset_info(now);
    let local = now.to_zoned_datetime(zone.clone());
    let updates = [
        (
            "current_time",
            Value::from(local.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string()),
        ),
        ("gmt_offset", Value::from(info.offset().seconds())),
        ("code", Value::from(info.abbreviation())),
        ("is_daylight_saving", Value::from(info.dst().is_dst())),
    ];

    // Only overwrite what ipstack sent, so `fields` and nulls stay intact.
    for (key, new) in updates {
        if let Some(slot) = time_zone.get_mut(key) {
            *slot = new;
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn recomputes_current_time_and_dst() {
        let mut value = json!({
            "time_zone": {
                "id": "America/Los_Angeles",
                "current_time": "2018-03-29T07:35:08-07:00",
                "gmt_offset": -25200,
                "code": "PDT",
                "is_daylight_saving": true,
            }
        });

        let winter: Timestamp = "2026-12-04T12:00:00Z".parse().unwrap();
        refresh(&mut value, winter);

        assert_eq!(
            value["time_zone"],
            json!({
                "id": "America/Los_Angeles",
                "current_time": "2026-12-04T04:00:00-08:00",
                "gmt_offset": -28800,
                "code": "PST",
                "is_daylight_saving": false,
            })
        );
    }

    #[test]
    fn handles_summer_and_half_hour_zones() {
        let mut value = json!({
            "time_zone": { "id": "Asia/Kolkata", "current_time": "x", "gmt_offset": 0 }
        });
        let summer: Timestamp = "2026-07-01T00:00:00Z".parse().unwrap();
        refresh(&mut value, summer);
        assert_eq!(
            value["time_zone"],
            json!({
                "id": "Asia/Kolkata",
                "current_time": "2026-07-01T05:30:00+05:30",
                "gmt_offset": 19800,
            })
        );

        let mut value =
            json!({ "time_zone": { "id": "Europe/Oslo", "is_daylight_saving": false } });
        refresh(&mut value, summer);
        assert_eq!(value["time_zone"]["is_daylight_saving"], true);
    }

    #[test]
    fn leaves_unknown_zones_and_missing_keys_alone() {
        let mut value = json!({ "time_zone": { "id": "Not/AZone", "current_time": "x" } });
        let before = value.clone();
        refresh(&mut value, Timestamp::now());
        assert_eq!(value, before);

        let mut value = json!({ "time_zone": { "id": "Europe/Paris" } });
        refresh(&mut value, Timestamp::now());
        assert_eq!(value, json!({ "time_zone": { "id": "Europe/Paris" } }));

        let mut value = json!({ "ip": "1.1.1.1" });
        refresh(&mut value, Timestamp::now());
        assert_eq!(value, json!({ "ip": "1.1.1.1" }));
    }
}
