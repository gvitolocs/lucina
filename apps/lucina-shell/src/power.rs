//! Power settings, for the Settings page and for agents.
//!
//! The same values live in `/data/lucina/settings` (`brightness`, `screen-off-battery`,
//! `screen-off-charger`, `sleep-after`, `standby-after`, `awake-on-charger`). The shell reads that
//! folder again on its status tick, so an agent may edit the files. It may also ask the shell.
//!
//! On `/run/lucina/shell.sock` (root):
//!
//! ```text
//! {"op":"power"}
//! {"op":"power","set":{"sleep_after":0,"awake_on_charger":true}}
//! ```
//!
//! On `/run/lucina/ax/shell.sock`, the parameter protocol. A write names the version from the last
//! read, and a capability whose `prefixes` include `power`:
//!
//! ```text
//! {"op":"params","prefix":"power"}
//! {"op":"param_get","names":["power.sleep_after","power.awake_on_charger"]}
//! {"op":"param_set","name":"power.sleep_after","value":0,"version":"…","cap":{"prefixes":["power"]}}
//! {"op":"param_set_many","writes":[{"name":"power.sleep_after","value":0}],"version":"…","cap":{"prefixes":["power"]}}
//! ```
//!
//! Minutes are 0 (Never) to 300. A standby earlier than the sleep is saved as the sleep. While
//! `awake_on_charger` is on, a plugged-in machine does not sleep and does not drop the network; the
//! saved minutes still apply on battery.

use serde_json::{Value, json};

use crate::backlight::{self, Backlight};

/// One agent write. Absent fields are left as they are.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    pub brightness: Option<u32>,
    pub brightness_percent: Option<u32>,
    pub screen_off_battery: Option<u32>,
    pub screen_off_charger: Option<u32>,
    pub sleep_after: Option<u32>,
    pub standby_after: Option<u32>,
    pub awake_on_charger: Option<bool>,
}

impl Change {
    pub fn is_empty(&self) -> bool {
        self.brightness.is_none()
            && self.brightness_percent.is_none()
            && self.screen_off_battery.is_none()
            && self.screen_off_charger.is_none()
            && self.sleep_after.is_none()
            && self.standby_after.is_none()
            && self.awake_on_charger.is_none()
    }

    /// What the log should say.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(v) = self.brightness {
            parts.push(format!("brightness {v}"));
        }
        if let Some(v) = self.brightness_percent {
            parts.push(format!("brightness {v}%"));
        }
        if let Some(v) = self.screen_off_battery {
            parts.push(format!(
                "screen off on battery {}",
                backlight::choice_text(v)
            ));
        }
        if let Some(v) = self.screen_off_charger {
            parts.push(format!(
                "screen off on the charger {}",
                backlight::choice_text(v)
            ));
        }
        if let Some(v) = self.sleep_after {
            parts.push(format!("sleep after {}", backlight::choice_text(v)));
        }
        if let Some(v) = self.standby_after {
            parts.push(format!("standby after {}", backlight::choice_text(v)));
        }
        if let Some(on) = self.awake_on_charger {
            parts.push(
                if on {
                    "stays awake while plugged in"
                } else {
                    "sleeps while plugged in"
                }
                .into(),
            );
        }
        parts.join(", ")
    }
}

const KEYS: &[&str] = &[
    "brightness",
    "brightness_percent",
    "screen_off_battery",
    "screen_off_charger",
    "sleep_after",
    "standby_after",
    "awake_on_charger",
];

/// `set` from `{"op":"power","set":{…}}`. An empty object changes nothing.
pub fn parse_set(v: &Value) -> Result<Change, String> {
    let obj = v.as_object().ok_or("set must be an object")?;
    for key in obj.keys() {
        if !KEYS.contains(&key.as_str()) {
            return Err(format!("unknown power setting {key}"));
        }
    }
    let minutes = |key: &str| -> Result<Option<u32>, String> {
        match obj.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => {
                let n = v
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or_else(|| format!("{key} must be a whole number of minutes"))?;
                Ok(Some(n))
            }
        }
    };
    let level = |key: &str| -> Result<Option<u32>, String> {
        match obj.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .map(Some)
                .ok_or_else(|| format!("{key} must be a whole number")),
        }
    };
    let awake = match obj.get("awake_on_charger") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(on)) => Some(*on),
        Some(_) => return Err("awake_on_charger must be true or false".into()),
    };
    Ok(Change {
        brightness: level("brightness")?,
        brightness_percent: level("brightness_percent")?,
        screen_off_battery: minutes("screen_off_battery")?,
        screen_off_charger: minutes("screen_off_charger")?,
        sleep_after: minutes("sleep_after")?,
        standby_after: minutes("standby_after")?,
        awake_on_charger: awake,
    })
}

/// The version a later `param_set` must send back. It changes when a saved value changes.
pub fn version(b: &Backlight) -> String {
    format!(
        "{}.{}.{}.{}.{}.{}",
        b.level,
        b.battery_min,
        b.charger_min,
        b.sleep_min,
        b.standby_min,
        u8::from(b.awake_on_charger)
    )
}

fn percent(b: &Backlight) -> u32 {
    backlight::percent(b.level, b.max)
}

/// What `{"op":"power"}` answers, and what a parameter read is built from.
pub fn report(b: &Backlight) -> Value {
    let t = b.times();
    json!({
        "ok": true,
        "version": version(b),
        "on_charger": b.on_charger(),
        "saved": {
            "brightness": b.level,
            "brightness_percent": percent(b),
            "screen_off_battery": b.battery_min,
            "screen_off_charger": b.charger_min,
            "sleep_after": b.sleep_min,
            "standby_after": b.standby_min,
            "awake_on_charger": b.awake_on_charger,
        },
        "effective": {
            "screen_off": t.off,
            "sleep": t.sleep,
            "standby": t.standby,
        },
        "text": {
            "brightness": format!("{} %", percent(b)),
            "screen_off_battery": backlight::choice_text(b.battery_min),
            "screen_off_charger": backlight::choice_text(b.charger_min),
            "sleep_after": backlight::choice_text(b.sleep_min),
            "standby_after": backlight::choice_text(b.standby_min),
            "awake_on_charger": if b.awake_on_charger { "stays awake" } else { "sleeps on the timers" },
        },
    })
}

struct Param {
    name: &'static str,
    writable: bool,
}

const PARAMS: &[Param] = &[
    Param {
        name: "power.brightness",
        writable: true,
    },
    Param {
        name: "power.brightness_percent",
        writable: true,
    },
    Param {
        name: "power.screen_off_battery",
        writable: true,
    },
    Param {
        name: "power.screen_off_charger",
        writable: true,
    },
    Param {
        name: "power.sleep_after",
        writable: true,
    },
    Param {
        name: "power.standby_after",
        writable: true,
    },
    Param {
        name: "power.awake_on_charger",
        writable: true,
    },
    Param {
        name: "power.on_charger",
        writable: false,
    },
];

fn in_prefix(prefix: &str, name: &str) -> bool {
    name == prefix
        || name
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('.'))
}

fn value_of(b: &Backlight, name: &str) -> Option<Value> {
    let t = b.times();
    Some(match name {
        "power.brightness" => json!(b.level),
        "power.brightness_percent" => json!(percent(b)),
        "power.screen_off_battery" => json!(b.battery_min),
        "power.screen_off_charger" => json!(b.charger_min),
        "power.sleep_after" => json!(b.sleep_min),
        "power.standby_after" => json!(b.standby_min),
        "power.awake_on_charger" => json!(b.awake_on_charger),
        "power.on_charger" => json!(b.on_charger()),
        "power.effective.screen_off" => json!(t.off),
        "power.effective.sleep" => json!(t.sleep),
        "power.effective.standby" => json!(t.standby),
        _ => return None,
    })
}

fn one(b: &Backlight, p: &Param) -> Value {
    let value = value_of(b, p.name).unwrap_or(Value::Null);
    let mut row = json!({
        "name": p.name,
        "value": value,
        "writable": p.writable,
    });
    if let Some(text) = match p.name {
        "power.brightness" => Some(format!("{} %", percent(b))),
        "power.screen_off_battery" => Some(backlight::choice_text(b.battery_min)),
        "power.screen_off_charger" => Some(backlight::choice_text(b.charger_min)),
        "power.sleep_after" => Some(backlight::choice_text(b.sleep_min)),
        "power.standby_after" => Some(backlight::choice_text(b.standby_min)),
        "power.awake_on_charger" => Some(
            if b.awake_on_charger {
                "stays awake"
            } else {
                "sleeps on the timers"
            }
            .to_string(),
        ),
        _ => None,
    } {
        row["text"] = json!(text);
    }
    if matches!(
        p.name,
        "power.screen_off_battery"
            | "power.screen_off_charger"
            | "power.sleep_after"
            | "power.standby_after"
    ) {
        row["min"] = json!(0);
        row["max"] = json!(lucina_standby::MAX_MINUTES);
        row["unit"] = json!("minutes");
    }
    row
}

fn list(b: &Backlight, prefix: Option<&str>) -> Vec<Value> {
    PARAMS
        .iter()
        .filter(|p| prefix.is_none_or(|prefix| in_prefix(prefix, p.name)))
        .map(|p| one(b, p))
        .collect()
}

/// `params` and `param_get`. `prefix` is only for `params`.
pub fn read_params(
    b: &Backlight,
    names: Option<&[String]>,
    prefix: Option<&str>,
) -> Result<Value, String> {
    let params = match names {
        None => list(b, prefix),
        Some(names) => {
            if names.is_empty() {
                return Err("names must not be empty".into());
            }
            let mut rows = Vec::new();
            for name in names {
                if value_of(b, name).is_none() {
                    return Err(format!("no power setting {name}"));
                }
                let writable = PARAMS
                    .iter()
                    .find(|p| p.name == name)
                    .is_some_and(|p| p.writable);
                rows.push(one(
                    b,
                    &Param {
                        name: match name.as_str() {
                            "power.brightness" => "power.brightness",
                            "power.brightness_percent" => "power.brightness_percent",
                            "power.screen_off_battery" => "power.screen_off_battery",
                            "power.screen_off_charger" => "power.screen_off_charger",
                            "power.sleep_after" => "power.sleep_after",
                            "power.standby_after" => "power.standby_after",
                            "power.awake_on_charger" => "power.awake_on_charger",
                            "power.on_charger" => "power.on_charger",
                            "power.effective.screen_off" => "power.effective.screen_off",
                            "power.effective.sleep" => "power.effective.sleep",
                            "power.effective.standby" => "power.effective.standby",
                            _ => return Err(format!("no power setting {name}")),
                        },
                        writable,
                    },
                ));
            }
            rows
        }
    };
    Ok(json!({
        "ok": true,
        "version": version(b),
        "params": params,
    }))
}

fn cap_allows(cap: &Value) -> bool {
    cap.get("prefixes")
        .and_then(Value::as_array)
        .is_some_and(|prefixes| {
            prefixes
                .iter()
                .any(|p| matches!(p.as_str(), Some("power" | "*")))
        })
}

fn field_name(name: &str) -> Result<&'static str, String> {
    if name == "power.on_charger" || name.starts_with("power.effective.") {
        return Err(format!("{name} is read only"));
    }
    Ok(match name {
        "power.brightness" => "brightness",
        "power.brightness_percent" => "brightness_percent",
        "power.screen_off_battery" => "screen_off_battery",
        "power.screen_off_charger" => "screen_off_charger",
        "power.sleep_after" => "sleep_after",
        "power.standby_after" => "standby_after",
        "power.awake_on_charger" => "awake_on_charger",
        other => return Err(format!("no power setting {other}")),
    })
}

/// Several parameter writes as one [`Change`]. The version must be the one last read, and `cap`
/// must allow the `power` prefix. Nothing is written when this returns an error.
pub fn change_from_writes(
    b: &Backlight,
    writes: &[(String, Value)],
    version_read: &str,
    cap: &Value,
) -> Result<Change, String> {
    if writes.is_empty() {
        return Err("a parameter write names a setting".into());
    }
    if version_read != version(b) {
        return Err("the power settings changed: read them again".into());
    }
    if !cap_allows(cap) {
        return Err("the capability does not allow power settings".into());
    }
    let mut obj = serde_json::Map::new();
    for (name, value) in writes {
        let key = field_name(name)?;
        if obj.insert(key.to_string(), value.clone()).is_some() {
            return Err(format!("{name} is set twice"));
        }
    }
    parse_set(&Value::Object(obj))
}

/// Apply `change` and return the report. `change` empty is a read.
pub fn apply(b: &mut Backlight, change: &Change) -> Result<Value, String> {
    if !change.is_empty() {
        b.set_saved(change)?;
    }
    Ok(report(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_set_parses_and_an_unknown_field_does_not() {
        let c = parse_set(&json!({"sleep_after": 0, "awake_on_charger": true})).unwrap();
        assert_eq!(
            c,
            Change {
                sleep_after: Some(0),
                awake_on_charger: Some(true),
                ..Change::default()
            }
        );
        assert!(parse_set(&json!({"sleep_after": 1.5})).is_err());
        assert!(parse_set(&json!({"lid": true})).is_err());
        assert!(parse_set(&json!({"awake_on_charger": 1})).is_err());
    }

    #[test]
    fn an_agent_write_is_saved_and_a_stale_version_is_refused() {
        let mut b = Backlight::unattached(100, 50, 5, 10);
        let before = version(&b);
        let change = change_from_writes(
            &b,
            &[("power.sleep_after".into(), json!(0))],
            &before,
            &json!({"prefixes": ["power"]}),
        )
        .unwrap();
        let report = apply(&mut b, &change).unwrap();
        assert_eq!(report["saved"]["sleep_after"], 0);
        assert_eq!(report["effective"]["sleep"], 0);
        assert!(
            change_from_writes(
                &b,
                &[("power.awake_on_charger".into(), json!(false))],
                &before,
                &json!({"prefixes": ["power"]}),
            )
            .is_err()
        );
        assert!(
            change_from_writes(
                &b,
                &[("power.sleep_after".into(), json!(15))],
                &version(&b),
                &json!({"prefixes": ["wm"]}),
            )
            .is_err()
        );
        let change = change_from_writes(
            &b,
            &[("power.awake_on_charger".into(), json!(false))],
            &version(&b),
            &json!({"prefixes": ["power"]}),
        )
        .unwrap();
        let report = apply(&mut b, &change).unwrap();
        assert_eq!(report["saved"]["awake_on_charger"], false);
        assert_eq!(report["effective"]["sleep"], 0);
        assert_eq!(report["on_charger"], false);
    }

    #[test]
    fn a_standby_before_the_sleep_moves_up_to_it() {
        let mut b = Backlight::unattached(100, 40, 5, 10);
        let change = parse_set(&json!({"standby_after": 10})).unwrap();
        let report = apply(&mut b, &change).unwrap();
        assert_eq!(report["saved"]["standby_after"], 15);
        assert_eq!(report["saved"]["sleep_after"], 15);
    }
}
