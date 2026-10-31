//! The frontlight, driven by the PMIC's backlight controller (0..=4095).
//! This is only the hardware: the power controller decides the level, from
//! the one the user chose ([`crate::power::set_light`]) and how idle we are.

use std::fs;
use std::io;

const DIR: &str = "/sys/class/backlight/max77696-bl";

fn read(name: &str) -> io::Result<u32> {
    fs::read_to_string(format!("{DIR}/{name}"))?.trim().parse().map_err(io::Error::other)
}

pub fn max() -> io::Result<u32> {
    read("max_brightness")
}

pub fn get() -> io::Result<u32> {
    read("actual_brightness")
}

/// Sets the level, clamped to [`max`]. Returns the level actually set.
pub fn set(level: u32) -> io::Result<u32> {
    let level = level.min(max()?);
    fs::write(format!("{DIR}/brightness"), level.to_string())?;
    Ok(level)
}
