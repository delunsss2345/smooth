//! Battery, power modes and screen brightness: UPower, power-profiles-daemon and logind on the system bus,
//! and the backlight in sysfs, which logind sets but does not tell.
use super::dbus::{Arg, Bus, Connection, Value};
use crate::Post;
use std::path::Path;
use std::sync::mpsc::{channel, Sender};

const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const UPOWER: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";
/// Every battery taken together.
const DEVICE_PATH: &str = "/org/freedesktop/UPower/devices/DisplayDevice";
const DEVICE: &str = "org.freedesktop.UPower.Device";
/// Name and path of power-profiles-daemon: since 0.20 the first, before that the second. tuned-ppd answers to them too.
const PROFILES: [(&str, &str); 2] = [("org.freedesktop.UPower.PowerProfiles", "/org/freedesktop/UPower/PowerProfiles"), ("net.hadess.PowerProfiles", "/net/hadess/PowerProfiles")];
const LOGIND: &str = "org.freedesktop.login1";
const SESSION_PATH: &str = "/org/freedesktop/login1/session/auto";
const SESSION: &str = "org.freedesktop.login1.Session";
const BACKLIGHT: &str = "/sys/class/backlight";
/// Linux does not number monitors yet. The laptop's own panel is this one.
const PANEL: isize = 0;

/// All properties of one object, as a dictionary.
fn properties(bus: &Connection, to: &str, path: &str, interface: &str) -> Option<Value> {
    bus.call(to, path, PROPERTIES, "GetAll", &[Arg::Str(interface)])?.into_iter().next()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Battery {
    pub percent: u8,
    pub charging: bool,
    pub plugged: bool,
    pub saver: bool,
    pub minutes: Option<u32>,
}
pub fn battery() -> Option<Battery> {
    let bus = Connection::open(Bus::System)?;
    let device = properties(&bus, UPOWER, DEVICE_PATH, DEVICE)?;
    let on_battery = properties(&bus, UPOWER, UPOWER_PATH, UPOWER).and_then(|p| p.get("OnBattery")?.flag());
    battery_from(&device, on_battery, mode_on(&bus) == Some(Mode::Efficiency))
}
/// From the properties of a UPower device. States: 1 charging, 2 discharging, 3 empty, 4 full,
/// 5 waiting to charge, 6 waiting to discharge.
fn battery_from(device: &Value, on_battery: Option<bool>, saver: bool) -> Option<Battery> {
    let int = |key| device.get(key).and_then(Value::int);
    // Type 2 is a battery, 3 a UPS, which Windows counts as one too.
    if !matches!(int("Type"), Some(2 | 3)) || device.get("IsPresent").and_then(Value::flag) != Some(true) {
        return None;
    }
    let Some(&Value::Double(percent)) = device.get("Percentage") else { return None };
    if !(0.0..=100.0).contains(&percent) {
        return None;
    }
    let state = int("State");
    let plugged = !on_battery.unwrap_or(matches!(state, Some(2 | 6)));
    // Only while running on the battery, as on Windows. Zero means that UPower does not know.
    let minutes = int("TimeToEmpty").filter(|&s| !plugged && s > 0).and_then(|s| u32::try_from(s / 60).ok());
    Some(Battery { percent: percent.round() as u8, charging: state == Some(1), plugged, saver, minutes })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Efficiency,
    Balanced,
    Performance,
}
fn mode_of(profile: &str) -> Option<Mode> {
    match profile {
        "power-saver" => Some(Mode::Efficiency),
        "balanced" => Some(Mode::Balanced),
        "performance" => Some(Mode::Performance),
        _ => None,
    }
}
fn profile_of(mode: Mode) -> &'static str {
    match mode {
        Mode::Efficiency => "power-saver",
        Mode::Balanced => "balanced",
        Mode::Performance => "performance",
    }
}
fn mode_on(bus: &Connection) -> Option<Mode> {
    PROFILES.iter().find_map(|&(name, path)| mode_of(properties(bus, name, path, name)?.get("ActiveProfile")?.text()?))
}
/// The power profile in use. `None` without a daemon for them.
pub fn mode() -> Option<Mode> {
    mode_on(&Connection::open(Bus::System)?)
}
/// A machine without the profile asked for refuses, and the next reading shows the one that stayed.
fn set_mode(bus: &Connection, mode: Mode) {
    for (name, path) in PROFILES {
        if bus.call(name, path, PROPERTIES, "Set", &[Arg::Str(name), Arg::Str("ActiveProfile"), Arg::Variant(profile_of(mode))]).is_some() {
            break;
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub id: u128,
    pub name: String,
    pub active: bool,
}
/// Linux has no power plans beside the modes.
pub fn plans() -> Vec<Plan> {
    vec![]
}

#[derive(Clone, Copy, Debug)]
pub enum Pick {
    Refresh,
    Mode(Mode),
    Plan(u128),
}
/// Sets and tells the mode away from the interface.
pub fn schemes(post: Post<(Option<Mode>, Vec<Plan>)>) -> Sender<Pick> {
    let (tx, rx) = channel::<Pick>();
    crate::util::thread("schemes", move || {
        let bus = Connection::open(Bus::System);
        while let Ok(first) = rx.recv() {
            for p in std::iter::once(first).chain(rx.try_iter()) {
                if let (Pick::Mode(m), Some(bus)) = (p, &bus) {
                    set_mode(bus, m);
                }
            }
            post((bus.as_ref().and_then(mode_on), plans()));
        }
    });
    tx
}

/// One screen whose brightness can be changed, 0–1.
#[derive(Clone, Debug, PartialEq)]
pub struct Screen {
    pub monitor: isize,
    pub level: f32,
}
#[derive(Clone, Copy, Debug)]
pub enum Cmd {
    Refresh,
    Set(isize, f32),
}

#[derive(Debug, PartialEq)]
struct Backlight {
    name: String,
    rank: u8,
    raw: u32,
    max: u32,
}
/// One panel can have several. The kernel's advice: what the firmware offers, then the platform, then the bare chip.
fn backlight_from(name: &str, kind: &str, raw: &str, max: &str) -> Option<Backlight> {
    let rank = match kind.trim() {
        "firmware" => 0,
        "platform" => 1,
        _ => 2,
    };
    let max = max.trim().parse::<u32>().ok().filter(|&m| m > 0)?;
    Some(Backlight { name: name.into(), rank, raw: raw.trim().parse().ok()?, max })
}
fn find_backlight(dir: &Path) -> Option<Backlight> {
    let found = std::fs::read_dir(dir).ok()?.flatten().filter_map(|e| {
        let at = |file: &str| crate::util::read(e.path().join(file));
        backlight_from(e.file_name().to_str()?, &at("type")?, &at("brightness")?, &at("max_brightness")?)
    });
    // By name among equals, so that the choice stays the same from one look to the next.
    found.min_by(|a, b| (a.rank, &a.name).cmp(&(b.rank, &b.name)))
}
fn level_of(raw: u32, max: u32) -> f32 {
    (raw as f32 / max as f32).min(1.0)
}
/// Never 0: on some panels that turns the light off, and then nobody sees how to turn it up again.
fn raw_of(level: f32, max: u32) -> u32 {
    ((level.clamp(0.0, 1.0) * max as f32).round() as u32).clamp(1, max)
}
/// Through logind, which lets the user of the session do this without being root.
fn set_level(bus: &Connection, panel: &Backlight, level: f32) {
    bus.call(LOGIND, SESSION_PATH, SESSION, "SetBrightness", &[Arg::Str("backlight"), Arg::Str(&panel.name), Arg::U32(raw_of(level, panel.max))]);
}

/// Do two screens show the same picture? Only the compositor knows, and none is asked yet.
pub fn duplicated() -> bool {
    false
}

pub fn brightness(post: Post<Vec<Screen>>) -> Sender<Cmd> {
    let (tx, rx) = channel::<Cmd>();
    crate::util::thread("brightness", move || {
        let bus = Connection::open(Bus::System);
        while let Ok(first) = rx.recv() {
            // A dragged slider sends many values; only the last one matters.
            let (mut look, mut set) = (false, None);
            for c in std::iter::once(first).chain(rx.try_iter()) {
                match c {
                    Cmd::Refresh => look = true,
                    Cmd::Set(PANEL, v) => set = Some(v),
                    Cmd::Set(..) => {}
                }
            }
            if let (Some(v), Some(bus), Some(panel)) = (set, &bus, find_backlight(Path::new(BACKLIGHT))) {
                set_level(bus, &panel, v);
            }
            if look {
                post(find_backlight(Path::new(BACKLIGHT)).map(|p| Screen { monitor: PANEL, level: level_of(p.raw, p.max) }).into_iter().collect());
            }
        }
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    fn device(kind: u64, present: bool, percent: f64, state: u64, left: i64) -> Value {
        let entry = |key: &str, value| (Value::Str(key.into()), value);
        Value::Dict(vec![
            entry("Type", Value::UInt(kind)),
            entry("IsPresent", Value::Bool(present)),
            entry("Percentage", Value::Double(percent)),
            entry("State", Value::UInt(state)),
            entry("TimeToEmpty", Value::Int(left)),
        ])
    }

    #[test]
    fn the_battery_is_what_upower_says() {
        let at = |state, left, on_battery| battery_from(&device(2, true, 77.6, state, left), on_battery, false).unwrap();
        assert_eq!(at(2, 7530, Some(true)), Battery { percent: 78, charging: false, plugged: false, saver: false, minutes: Some(125) });
        assert_eq!(at(1, 600, Some(false)), Battery { percent: 78, charging: true, plugged: true, saver: false, minutes: None });
        assert!(at(4, 0, None).plugged && !at(2, 60, None).plugged);
        assert_eq!(at(2, 0, Some(true)).minutes, None);
    }

    #[test]
    fn without_a_battery_there_is_none() {
        for d in [device(0, false, 0.0, 0, 0), device(2, false, 50.0, 2, 0), device(1, true, 50.0, 2, 0), device(2, true, f64::NAN, 2, 0), Value::Dict(vec![])] {
            assert_eq!(battery_from(&d, Some(false), false), None);
        }
    }

    #[test]
    fn profiles_and_modes_match() {
        for m in [Mode::Efficiency, Mode::Balanced, Mode::Performance] {
            assert_eq!(mode_of(profile_of(m)), Some(m));
        }
        assert_eq!(mode_of("turbo"), None);
    }

    #[test]
    fn brightness_maps_to_the_backlight() {
        assert_eq!((level_of(0, 255), level_of(255, 255), level_of(50, 100), level_of(300, 255)), (0.0, 1.0, 0.5, 1.0));
        assert_eq!((raw_of(0.0, 255), raw_of(0.5, 100), raw_of(2.0, 255), raw_of(-1.0, 255)), (1, 50, 255, 1));
        assert_eq!(backlight_from("a", "firmware\n", "5\n", "10\n"), Some(Backlight { name: "a".into(), rank: 0, raw: 5, max: 10 }));
        assert_eq!(backlight_from("a", "raw", "5", "0"), None);
    }

    /// `tests/fake_power.py` says how to run this.
    #[test]
    #[ignore = "needs a system bus with the fake power services"]
    fn reads_and_sets_power_from_the_fake() {
        assert_eq!(battery(), Some(Battery { percent: 42, charging: false, plugged: false, saver: false, minutes: Some(90) }));

        let (tx, rx) = channel();
        let picks = schemes(Arc::new(move |now: (Option<Mode>, Vec<Plan>)| {
            let _ = tx.send(now);
        }));
        picks.send(Pick::Mode(Mode::Efficiency)).unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok((Some(Mode::Efficiency), vec![])));
        assert!(battery().is_some_and(|b| b.saver));

        let bus = Connection::open(Bus::System).unwrap();
        set_level(&bus, &Backlight { name: "fake".into(), rank: 0, raw: 0, max: 200 }, 0.5);
        let session = properties(&bus, LOGIND, SESSION_PATH, SESSION).unwrap();
        assert_eq!(session.get("Asked").and_then(Value::text), Some("backlight fake 100"));
    }
}
