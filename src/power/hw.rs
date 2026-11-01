//! The hardware side: battery and charger state from the MAX77696 PMIC,
//! CPU frequency scaling, and suspend to RAM.

use std::fs;
use std::io;
use std::sync::Mutex;
use std::time::Duration;


const BATTERY: &str = "/sys/class/power_supply/max77696-battery";
const CHARGER: &str = "/sys/class/power_supply/max77696-charger";
const CPUFREQ: &str = "/sys/devices/system/cpu/cpu0/cpufreq";
const WAKEALARM: &str = "/sys/class/rtc/rtc0/wakealarm";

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
    /// As the Lab126 driver reports it; reads 75 at room temperature, so
    /// most likely degrees Fahrenheit rather than the documented tenths
    /// of a degree Celsius.
    pub temperature: i32,
    pub cycle_count: u32,
}

pub fn battery() -> io::Result<Battery> {
    Ok(Battery {
        capacity: number(format!("{BATTERY}/capacity"))?,
        status: read(format!("{BATTERY}/status"))?,
        voltage_mv: number(format!("{BATTERY}/voltage_now"))?,
        current_ma: number(format!("{BATTERY}/current_now"))?,
        temperature: number(format!("{BATTERY}/temp"))?,
        cycle_count: number(format!("{BATTERY}/cycle_count"))?,
    })
}

#[derive(Clone, Debug)]
pub struct Charger {
    pub online: bool,
    /// What the PMIC detected on USB: `USB` (a host port), `USB_CDP` (a
    /// charging host port), `USB_DCP` (a wall charger) and so on.
    pub kind: String,
}

pub fn charger() -> io::Result<Charger> {
    Ok(Charger {
        online: read(format!("{CHARGER}/online"))? == "1",
        kind: read(format!("{CHARGER}/type"))?,
    })
}

/// Whether USB is supplying power. The charger itself goes offline once
/// the battery is full, so this asks the PMIC's USB detection instead.
pub fn usb_power() -> io::Result<bool> {
    Ok(read("/sys/class/power_supply/max77696-uic/present".into())? == "1")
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
        frequencies_khz: read(format!("{CPUFREQ}/scaling_available_frequencies"))?
            .split_whitespace()
            .filter_map(|f| f.parse().ok())
            .collect(),
    })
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

/// Suspends to RAM until the power button is pressed or, with `wake_after`,
/// the RTC alarm fires. Returns once the system is running again, with
/// whether the alarm had fired by then (if not, the button woke us).
pub(super) fn suspend(wake_after: Option<Duration>) -> io::Result<bool> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // The wakeup_count handshake: if a wakeup event arrives between this
    // read and the suspend, writing the count back fails and we stay up
    // instead of sleeping through it.
    let count = read("/sys/power/wakeup_count".into())?;
    let _ = fs::write(WAKEALARM, "0");
    if let Some(after) = wake_after {
        fs::write(WAKEALARM, format!("+{}", after.as_secs().max(1)))?;
    }
    if fs::write("/sys/power/wakeup_count", &count).is_err() {
        let _ = fs::write(WAKEALARM, "0");
        return Err(io::Error::other("a wakeup event is in progress"));
    }
    let result = fs::write("/sys/power/state", "mem");
    // The alarm file is emptied once the alarm fires.
    let by_alarm = wake_after.is_some() && read(WAKEALARM.into()).is_ok_and(|s| s.is_empty());
    let _ = fs::write(WAKEALARM, "0");
    result.map(|()| by_alarm)
}
