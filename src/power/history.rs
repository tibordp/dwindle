//! The battery's history: its level every so often and around each sleep, kept for two
//! days, and the last sleep's cost. Looking never wakes the system: while it's
//! asleep nothing's recorded, and a chart goes straight across.

use std::collections::VecDeque;
use std::io;
use std::sync::Mutex;
use std::time::Duration;

use super::{Step as PowerStep, Timer, battery, gauge, usb_power};
use crate::sys::clock;

/// Seconds that are kept.
pub const KEPT: i64 = 48 * 3600;
const EVERY: Duration = Duration::from_secs(15 * 60);
/// Between saves while awake: it's a write to the eMMC.
const SAVE_EVERY: Duration = Duration::from_secs(3600);

#[cfg(feature = "persistence")]
const SAVED: &str = "/var/local/dwindle/battery-history";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    /// Unix seconds.
    pub at: i64,
    pub percent: u8,
    pub charger: bool,
}

/// A sleep's length and the charge it used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slept {
    pub took: Duration,
    /// By the fuel gauge, less if it charged meanwhile. It moves in jumps of around 15 mAh,
    /// so this says little about a short sleep.
    pub used_mah: Option<i64>,
}

#[derive(Default)]
struct History {
    samples: VecDeque<Sample>,
    /// Since boot, and the gauge then.
    fell_asleep: Option<(Duration, Option<u32>)>,
    last_sleep: Option<Slept>,
    unsaved: bool,
}

static HISTORY: Mutex<Option<History>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut History) -> T) -> T {
    let mut history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    f(history.get_or_insert_with(History::default))
}

fn charge() -> Option<u32> {
    gauge().ok().map(|g| g.charge_mah)
}

/// The recorded samples, oldest first.
pub fn samples() -> Vec<Sample> {
    with(|h| h.samples.iter().copied().collect())
}

/// As it is right now, to go on the end of [`samples`].
pub fn now() -> Option<Sample> {
    let battery = battery().ok()?;
    Some(Sample { at: clock::now(), percent: battery.capacity.min(100) as u8, charger: usb_power().unwrap_or(false) })
}

pub fn last_sleep() -> Option<Slept> {
    with(|h| h.last_sleep)
}

fn record() {
    let Some(sample) = now() else { return };
    with(|h| {
        h.samples.push_back(sample);
        while h.samples.front().is_some_and(|s| s.at < sample.at - KEPT) {
            h.samples.pop_front();
        }
        h.unsaved = true;
    });
}

fn render(samples: impl IntoIterator<Item = Sample>) -> String {
    samples.into_iter().map(|s| format!("{} {} {}\n", s.at, s.percent, u8::from(s.charger))).collect()
}

/// The samples readable from the saved text.
#[cfg_attr(not(feature = "persistence"), allow(dead_code))]
fn parse(text: &str) -> Vec<Sample> {
    let sample = |line: &str| {
        let mut words = line.split_whitespace();
        Some(Sample { at: words.next()?.parse().ok()?, percent: words.next()?.parse().ok()?, charger: words.next()? == "1" })
    };
    text.lines().filter_map(sample).collect()
}

/// Writes down the new samples. The recovery build keeps nothing, so it knows only this boot.
pub fn save() {
    let text = with(|h| std::mem::take(&mut h.unsaved).then(|| render(h.samples.iter().copied())));
    #[cfg(feature = "persistence")]
    if let Some(text) = text
        && let Err(e) = crate::sys::write_atomic(std::path::Path::new(SAVED), text.as_bytes(), 0o644)
    {
        crate::log!("battery history: {e}");
    }
    #[cfg(not(feature = "persistence"))]
    drop(text);
}

/// Records until it's dropped.
pub async fn run() -> io::Result<()> {
    #[cfg(feature = "persistence")]
    if let Ok(text) = std::fs::read_to_string(SAVED) {
        let oldest = clock::now() - KEPT;
        with(|h| h.samples = parse(&text).into_iter().filter(|s| s.at >= oldest).collect());
    }
    record();
    let mut saved = clock::since_boot();
    let mut ticks = Timer::new("battery").every(EVERY);
    loop {
        let _wake = ticks.tick().await;
        record();
        if clock::since_boot().saturating_sub(saved) >= SAVE_EVERY {
            save();
            saved = clock::since_boot();
        }
    }
}

/// Marks where sleeps begin and end, those the user would call one: the system waking
/// quietly for a timer in between doesn't count.
pub struct Sleep;

impl PowerStep for Sleep {
    fn sleep(&self) {
        record();
        save();
        with(|h| h.fell_asleep = Some((clock::since_boot(), charge())));
    }

    fn wake(&self) {
        let woke = (clock::since_boot(), charge());
        with(|h| {
            if let Some(from) = h.fell_asleep.take() {
                h.last_sleep = Some(slept(from, woke));
            }
        });
        record();
    }
}

fn slept(from: (Duration, Option<u32>), to: (Duration, Option<u32>)) -> Slept {
    let used_mah = from.1.zip(to.1).map(|(before, after)| i64::from(before) - i64::from(after));
    Slept { took: to.0.saturating_sub(from.0), used_mah }
}

/// One step of a chart.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Step {
    pub percent: Option<f32>,
    pub charger: bool,
}

/// `samples`, oldest first, as `count` steps of `each` seconds ending at `now`: each has the
/// last level recorded in it, and those with none between two that do are filled in with a
/// straight line. The charger counts for a step if it was seen on in it, or on both sides of
/// a gap.
pub fn steps(samples: &[Sample], now: i64, each: i64, count: usize) -> Vec<Step> {
    let mut steps = vec![Step::default(); count];
    let start = now - each * count as i64;
    for s in samples.iter().filter(|s| s.at >= start && s.at <= now) {
        let i = (((s.at - start) / each) as usize).min(count - 1);
        steps[i].percent = Some(f32::from(s.percent));
        steps[i].charger |= s.charger;
    }
    let known: Vec<usize> = (0..count).filter(|&i| steps[i].percent.is_some()).collect();
    for pair in known.windows(2) {
        let [a, b] = *pair else { continue };
        let (Some(from), Some(to)) = (steps[a].percent, steps[b].percent) else { continue };
        let charger = steps[a].charger && steps[b].charger;
        for (i, step) in steps.iter_mut().enumerate().take(b).skip(a + 1) {
            step.percent = Some(from + (to - from) * (i - a) as f32 / (b - a) as f32);
            step.charger = charger;
        }
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(at: i64, percent: u8, charger: bool) -> Sample {
        Sample { at, percent, charger }
    }

    #[test]
    fn what_is_saved_reads_back_and_garbage_is_skipped() {
        let samples = vec![sample(100, 87, false), sample(200, 88, true)];
        assert_eq!(parse(&render(samples.clone())), samples);
        assert_eq!(parse("nonsense\n100 87\n100 87 0\n"), vec![sample(100, 87, false)]);
    }

    #[test]
    fn a_step_has_its_last_level_and_a_gap_is_a_straight_line() {
        let samples = [sample(1000, 90, false), sample(1050, 80, false), sample(1350, 50, false)];
        let steps = steps(&samples, 1400, 100, 5);
        let levels: Vec<Option<f32>> = steps.iter().map(|s| s.percent).collect();
        assert_eq!(levels, [None, Some(80.0), Some(70.0), Some(60.0), Some(50.0)]);
    }

    #[test]
    fn nothing_is_made_up_outside_what_was_recorded() {
        let steps = steps(&[sample(350, 50, false)], 500, 100, 5);
        assert_eq!(steps.iter().filter(|s| s.percent.is_some()).count(), 1);
        assert_eq!(steps[3].percent, Some(50.0));
    }

    #[test]
    fn samples_outside_the_window_are_left_out() {
        let steps = steps(&[sample(-1, 10, false), sample(501, 20, false)], 500, 100, 5);
        assert!(steps.iter().all(|s| s.percent.is_none()));
    }

    #[test]
    fn the_charger_counts_across_a_gap_only_if_on_at_both_ends() {
        let on = steps(&[sample(0, 10, true), sample(250, 40, true)], 500, 100, 5);
        assert!(on[1].charger);
        let off = steps(&[sample(0, 10, true), sample(250, 40, false)], 500, 100, 5);
        assert!(!off[1].charger);
        assert!(off[0].charger);
    }

    #[test]
    fn a_sleep_is_how_long_and_how_much() {
        let from = (Duration::from_secs(100), Some(1443));
        let to = (Duration::from_secs(43693), Some(1408));
        assert_eq!(slept(from, to), Slept { took: Duration::from_secs(43593), used_mah: Some(35) });
        assert_eq!(slept((from.0, None), to).used_mah, None);
    }
}
