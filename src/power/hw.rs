//! The hardware side: battery and charger state from the PMIC, as the board has it
//! ([`crate::board::Power`]), CPU frequency scaling, and suspend to RAM.

use std::fs;
use std::io;
use std::sync::Mutex;
use std::time::Duration;

use super::core::Led;
use crate::board::{self, BatteryUnits, Leds};
const CPUFREQ: &str = "/sys/devices/system/cpu/cpu0/cpufreq";

fn read(path: String) -> io::Result<String> {
    Ok(fs::read_to_string(path)?.trim().to_owned())
}

fn number<T: std::str::FromStr>(path: String) -> io::Result<T> {
    read(path)?.parse().map_err(|_| io::Error::other("not a number"))
}

#[derive(Clone, Debug)]
pub struct Battery {
    /// Percent.
    pub capacity: u32,
    /// `Charging`, `Discharging`, `Full` or `Not charging`.
    pub status: String,
    pub voltage_mv: u32,
    /// Positive while charging.
    pub current_ma: i32,
    /// Degrees Celsius.
    pub temperature: i32,
    pub cycle_count: u32,
}

pub fn battery() -> io::Result<Battery> {
    let power = &board::get().power;
    let battery = power.battery;
    if let BatteryUnits::Yoshi = power.units {
        return yoshi_battery(battery);
    }
    let voltage: i32 = number(format!("{battery}/voltage_now"))?;
    let current: i32 = number(format!("{battery}/current_now"))?;
    let temp: i32 = number(format!("{battery}/temp"))?;
    let (voltage_mv, current_ma, temperature, cycles) = match power.units {
        // The MAX77696's driver keeps degrees Fahrenheit, though the kernel's documentation
        // says tenths of a degree Celsius.
        BatteryUnits::Max77696 => (voltage, current, (temp - 32) * 5 / 9, "cycle_count"),
        BatteryUnits::Bd71827 => (voltage / 1000, current / 1000, temp, "battery_cycle"),
        BatteryUnits::Yoshi => unreachable!("read by yoshi_battery"),
    };
    Ok(Battery {
        capacity: number(format!("{battery}/capacity"))?,
        status: read(format!("{battery}/status"))?,
        voltage_mv: voltage_mv.max(0) as u32,
        current_ma,
        temperature,
        cycle_count: number(format!("{battery}/{cycles}"))?,
    })
}

/// The Kindle 4's battery, from Lab126's device in `dir`: see [`BatteryUnits::Yoshi`].
fn yoshi_battery(dir: &str) -> io::Result<Battery> {
    let capacity: u32 = read(format!("{dir}/battery_capacity"))?.trim_end_matches('%').parse().map_err(|_| io::Error::other("not a percentage"))?;
    let current_ma: i32 = number(format!("{dir}/battery_current"))?;
    let cycles = read(format!("{dir}/battery_cyct"))?;
    let cycle_count = u32::from_str_radix(cycles.trim_start_matches("0x"), 16).map_err(|_| io::Error::other("not a hex number"))?;
    let temp_f: i32 = number(format!("{dir}/battery_temperature"))?;
    Ok(Battery {
        capacity,
        status: yoshi_status(current_ma, usb_power()?, capacity).to_owned(),
        voltage_mv: number::<i32>(format!("{dir}/battery_voltage"))?.max(0) as u32,
        current_ma,
        temperature: (temp_f - 32) * 5 / 9,
        cycle_count,
    })
}

/// The status a power supply class would say, which Lab126's battery device doesn't: charging
/// while the gauge measures current going into the battery. The USB controller's `charging`
/// says only whether the charger is on, which the charger stays while its driver holds back the current
/// of a full battery.
fn yoshi_status(current_ma: i32, usb: bool, capacity: u32) -> &'static str {
    match (current_ma > 0, usb, capacity >= 100) {
        (true, _, _) => "Charging",
        (false, true, true) => "Full",
        (false, true, false) => "Not charging",
        (false, false, _) => "Discharging",
    }
}

/// The fuel gauge's reading of the battery.
#[derive(Clone, Copy, Debug)]
pub struct Gauge {
    pub charge_mah: u32,
    /// Its charge when full, as far as the gauge has learned.
    pub full_mah: u32,
}

pub fn gauge() -> io::Result<Gauge> {
    let power = &board::get().power;
    Ok(match power.gauge {
        board::Gauge::Wario(dir) => Gauge { charge_mah: number(format!("{dir}/battery_mAH"))?, full_mah: number(format!("{dir}/battery_lmd_mAH"))? },
        board::Gauge::Yoshi(dir) => Gauge { charge_mah: number(format!("{dir}/battery_mAH"))?, full_mah: number(format!("{dir}/battery_lmd"))? },
        board::Gauge::Battery => {
            let micro = |name: &str| number::<u32>(format!("{}/{name}", power.battery)).map(|uah| uah / 1000);
            Gauge { charge_mah: micro("charge_now")?, full_mah: micro("charge_full")? }
        }
    })
}

/// The error for a part this board doesn't have.
fn missing(part: &str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, format!("no {part} on the {}", board::get().name))
}

/// Whether the magnet in a cover is over the hall sensor in the bezel.
pub fn lid_closed() -> io::Result<bool> {
    Ok(read(board::get().power.hall.ok_or_else(|| missing("hall sensor"))?.into())? == "1")
}

#[derive(Clone, Debug)]
pub struct Charger {
    pub online: bool,
    /// The supply the PMIC detected on USB: `USB` (a host port), `USB_CDP` (a
    /// charging host port), `USB_DCP` (a wall charger) and so on.
    pub kind: String,
}

pub fn charger() -> io::Result<Charger> {
    Ok(Charger {
        online: usb_power()?,
        // Without a charger class, USB is all there is.
        kind: match board::get().power.charger {
            Some(charger) => read(format!("{charger}/type"))?,
            None => "USB".to_owned(),
        },
    })
}

/// Whether USB is supplying power. The Paperwhite 3's charger goes offline once the battery
/// is full, so this asks what detects power on the cable: the PMIC's USB interface there, the
/// USB controller's VBUS on the Kindle basic 10th generation, and the MAX14656, which tells
/// what's on the port, on the Paperwhite 4.
pub fn usb_power() -> io::Result<bool> {
    match read(board::get().power.usb_present.into()) {
        Ok(present) => Ok(present == "1"),
        Err(e) if e.kind() == io::ErrorKind::NotFound && board::get().power.usb_present_with_cable => Ok(false),
        Err(e) => Err(e),
    }
}

/// The power light: one LED with two channels, which mix.
const LED_GREEN: u32 = 0;
const LED_AMBER: u32 = 1;
/// Plenty for something meant to be glanced at; the MAX77696's range goes up to 127.
const LED_LEVEL: u32 = 15;

/// Sets the power light. Manual mode makes the chip do as it's told:
/// without it, it lights amber on USB by itself and nothing on battery.
pub(super) fn set_led(led: Led) -> io::Result<()> {
    let (green, amber) = match led {
        Led::Off => (0, 0),
        Led::Charging => (0, LED_LEVEL),
        Led::Charged => (LED_LEVEL, 0),
    };
    match board::get().power.leds {
        Leds::Max77696 { device } => {
            for (channel, level) in [(LED_GREEN, green), (LED_AMBER, amber)] {
                fs::write(format!("{device}/max77696-leds.{channel}/manual_mode"), "1")?;
                fs::write(format!("/sys/class/leds/max77696-leds.{channel}/brightness"), level.to_string())?;
            }
        }
        Leds::Classes { green: green_led, amber: amber_led, level } => {
            let lit = |on: u32| if on > 0 { level } else { 0 };
            fs::write(format!("{green_led}/brightness"), lit(green).to_string())?;
            fs::write(format!("{amber_led}/brightness"), lit(amber).to_string())?;
        }
        Leds::Charger => {}
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct CpuFreq {
    pub governor: String,
    pub governors: Vec<String>,
    pub current_khz: u32,
    pub frequencies_khz: Vec<u32>,
}

pub fn cpufreq() -> io::Result<CpuFreq> {
    Ok(CpuFreq {
        governor: read(format!("{CPUFREQ}/scaling_governor"))?,
        governors: read(format!("{CPUFREQ}/scaling_available_governors"))?
            .split_whitespace()
            .map(str::to_owned)
            .collect(),
        current_khz: number(format!("{CPUFREQ}/scaling_cur_freq"))?,
        frequencies_khz: frequencies()?,
    })
}

/// The CPU's frequencies, in kHz. The Kindle 4's `imx` driver doesn't list them, but its
/// statistics have a line for each, the frequency first.
fn frequencies() -> io::Result<Vec<u32>> {
    match read(format!("{CPUFREQ}/scaling_available_frequencies")) {
        Ok(list) => Ok(list.split_whitespace().filter_map(|f| f.parse().ok()).collect()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(first_fields(&read(format!("{CPUFREQ}/stats/time_in_state"))?)),
        Err(e) => Err(e),
    }
}

fn first_fields(text: &str) -> Vec<u32> {
    text.lines().filter_map(|line| line.split_whitespace().next()?.parse().ok()).collect()
}

/// `ondemand`, `powersave`, `performance` or `userspace`.
pub fn set_governor(governor: &str) -> io::Result<()> {
    fs::write(format!("{CPUFREQ}/scaling_governor"), governor)
}

/// Holds the CPU at its top speed, or lets the governor go down to the
/// bottom again.
pub(super) fn set_fast_cpu(fast: bool) -> io::Result<()> {
    let limit = if fast { "cpuinfo_max_freq" } else { "cpuinfo_min_freq" };
    fs::write(format!("{CPUFREQ}/scaling_min_freq"), read(format!("{CPUFREQ}/{limit}"))?)
}

const WAKEUP_COUNT: &str = "/sys/power/wakeup_count";

/// How long to wait for the kernel to say how many wakeup events there have been.
const WAKEUP_COUNT_WITHIN: Duration = Duration::from_secs(2);

/// The kernel's count of wakeup events, for the handshake. Reading it waits for as long as
/// any wakeup event is in progress, with no limit: a driver that never ends one would
/// keep whoever reads there for good, and that's the power controller, with the screen put
/// away for a sleep that isn't coming. So it's read on a thread of its own and given a
/// couple of seconds. One that's still reading is asked again the next time rather than
/// joined by another: the count it comes back with is older, which only makes the
/// handshake stricter.
fn wakeup_count() -> io::Result<String> {
    use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
    static READING: Mutex<Option<Receiver<io::Result<String>>>> = Mutex::new(None);
    let mut reading = READING.lock().unwrap_or_else(|e| e.into_inner());
    let answer = match reading.take() {
        Some(answer) => answer,
        None => {
            let (tell, answer) = channel();
            std::thread::Builder::new().name("wakeup count".into()).spawn(move || {
                let _ = tell.send(read(WAKEUP_COUNT.into()));
            })?;
            answer
        }
    };
    match answer.recv_timeout(WAKEUP_COUNT_WITHIN) {
        Ok(count) => count,
        Err(RecvTimeoutError::Timeout) => {
            *reading = Some(answer);
            Err(io::Error::other(format!("a wakeup event has been in progress for {}s", WAKEUP_COUNT_WITHIN.as_secs())))
        }
        Err(RecvTimeoutError::Disconnected) => Err(io::Error::other("couldn't read the wakeup count")),
    }
}

/// Suspends to RAM until the power button is pressed or, with `wake_after`,
/// the RTC alarm fires. Returns once the system is running again, with
/// whether the alarm had fired by then (if not, the button woke us).
/// The seconds to set the RTC alarm to, to go off no sooner than `after` but for a second:
/// it counts whole seconds from the one it's in, part of which has gone already, so rounding
/// down too would make it early by up to two seconds, and the wake asked for would be taken
/// for a timer's.
fn alarm_seconds(after: Duration) -> u64 {
    after.as_secs_f64().ceil().max(1.0) as u64
}

pub(super) fn suspend(wake_after: Option<Duration>) -> io::Result<bool> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let alarm = board::get().power.wakealarm;

    // The wakeup_count handshake: if a wakeup event arrives between this
    // read and the suspend, writing the count back fails and we stay up
    // instead of sleeping through it. Amazon's 2.6.31 has no count, which came in 2.6.36, and
    // there a wakeup event in between is slept through until the next one.
    let count = match fs::exists(WAKEUP_COUNT)? {
        true => Some(wakeup_count()?),
        false => None,
    };
    let _ = fs::write(alarm, "0");
    if let Some(after) = wake_after {
        fs::write(alarm, format!("+{}", alarm_seconds(after)))?;
    }
    if let Some(count) = count
        && fs::write(WAKEUP_COUNT, &count).is_err()
    {
        let _ = fs::write(alarm, "0");
        return Err(io::Error::other("a wakeup event is in progress"));
    }
    let result = fs::write("/sys/power/state", "mem");
    // The alarm file is emptied once the alarm fires.
    let by_alarm = wake_after.is_some() && read(alarm.into()).is_ok_and(|s| s.is_empty());
    let _ = fs::write(alarm, "0");
    result.map(|()| by_alarm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frequencies_come_from_the_statistics_where_the_driver_lists_none() {
        assert_eq!(first_fields("160000 21381\n800000 3596\n"), [160_000, 800_000]);
    }

    #[test]
    fn the_kindle_4_is_charging_only_while_current_goes_into_the_battery() {
        assert_eq!(yoshi_status(120, true, 60), "Charging");
        assert_eq!(yoshi_status(-63, true, 97), "Not charging", "on USB, using more than the charger gives");
        assert_eq!(yoshi_status(0, true, 100), "Full");
        assert_eq!(yoshi_status(-40, false, 80), "Discharging");
    }

    #[test]
    fn the_alarm_is_never_set_for_less_than_the_time_left() {
        assert_eq!(alarm_seconds(Duration::from_millis(18_900)), 19);
        assert_eq!(alarm_seconds(Duration::from_secs(20)), 20);
        assert_eq!(alarm_seconds(Duration::from_millis(100)), 1);
    }
}
