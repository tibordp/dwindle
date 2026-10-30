//! The frontlight, driven by the PMIC's backlight controller (0..=4095).
//! The last level set is saved and restored on the next boot.

use std::fs;
use std::io;

const DIR: &str = "/sys/class/backlight/max77696-bl";
const SAVED: &str = "/var/local/dwindle/light";

fn read(name: &str) -> io::Result<u32> {
    fs::read_to_string(format!("{DIR}/{name}"))?.trim().parse().map_err(io::Error::other)
}

pub fn max() -> io::Result<u32> {
    read("max_brightness")
}

pub fn get() -> io::Result<u32> {
    read("actual_brightness")
}

/// Sets the level, clamped to [`max`], and saves it for the next boot.
/// Returns the level actually set.
pub fn set(level: u32) -> io::Result<u32> {
    let level = level.min(max()?);
    fs::write(format!("{DIR}/brightness"), level.to_string())?;
    let _ = fs::write(SAVED, level.to_string());
    Ok(level)
}

/// Restores the level saved by [`set`], if any.
pub fn restore() -> io::Result<Option<u32>> {
    match fs::read_to_string(SAVED) {
        Ok(text) => {
            let level = text.trim().parse().map_err(io::Error::other)?;
            set(level).map(Some)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
