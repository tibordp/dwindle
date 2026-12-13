//! The status page: the state of the device, its battery, its network and its services,
//! and the tail of the log, a tab each. Only the tab showing is looked at: every half
//! minute, and as soon as anything on it changes.

use std::path::Path;
use std::time::Duration;

use dwindle_ui::component::{Component, Task, Update, component};
use dwindle_ui::text::{FontClass, TextStyle};
use dwindle_ui::theme;
use dwindle_ui::widget::Element;
use dwindle_ui::widgets::{chart, column, expand, facts, page, rule, scroll, tabs, tail, text, turns};
use tokio::sync::broadcast::error::RecvError;

use super::size_text;
use crate::power::history::{self, Slept};
use crate::service::{self, State};
use crate::ui::Request;
use crate::{changes, net::{self, wifi}, power::{self, backlight}, store, sys::{self, clock}, usb};

/// Changes tend to come in bursts (USB coming up is a link, an address
/// and a charger change); wait this long for the rest before looking.
const SETTLE: Duration = Duration::from_millis(300);
/// Log lines to look through for the ones that fit under the status.
const LOG_LINES: usize = 60;

/// Which binary this is, to be told from across the room.
const TITLE: &str = if cfg!(feature = "persistence") { "dwindle" } else { "RECOVERY" };

const TABS: [&str; 5] = ["Device", "Power", "Network", "Services", "Log"];
const DEVICE: usize = 0;
const POWER: usize = 1;
const NETWORK: usize = 2;
const SERVICES: usize = 3;
const LOG: usize = 4;

/// The battery chart: half an hour a step, two days in all.
const CHART_STEP: i64 = 1800;
const CHART_STEPS: usize = (history::KEPT / CHART_STEP) as usize;
const CHART_HEIGHT: i32 = 300;
/// How much of the battery the chart's height stands for at the least, so that a flat
/// day looks flat.
const CHART_LEAST: f32 = 20.0;
/// Shorter sleeps aren't worth working out a current for: the fuel gauge moves in jumps.
const SLEEP_WORTH_MEASURING: Duration = Duration::from_secs(3600);

struct Status;

#[derive(Default)]
struct View {
    tab: usize,
    facts: Vec<(&'static str, String)>,
    /// Facts too long for a row, under the rest: errors, addresses.
    notes: Vec<String>,
    battery: Vec<history::Step>,
    log: Vec<String>,
    /// The Wi-Fi link as last asked of the radio, which can't be waited for here.
    link: Option<wifi::LinkDetails>,
}

impl View {
    fn read(&mut self) {
        let (tab, link) = (self.tab, self.link.take());
        *self = View { tab, link, ..View::default() };
        match tab {
            DEVICE => self.facts = device(),
            POWER => {
                self.battery = battery_chart();
                self.facts = power_facts();
            }
            NETWORK => (self.facts, self.notes) = network(self.link.as_ref()),
            SERVICES => (self.facts, self.notes) = services(),
            _ => self.log = recent_log(),
        }
    }
}

/// The end of the log, as much as could fit on a screen.
pub(super) fn recent_log() -> Vec<String> {
    crate::sys::log::recent(LOG_LINES)
        .into_iter()
        // "[   12.345] text" -> "12.345 text": the padding costs a fifth of the width.
        .map(|line| match line.strip_prefix('[').and_then(|l| l.split_once(']')) {
            Some((time, text)) => format!("{}{text}", time.trim()),
            None => line,
        })
        .collect()
}

/// `msg`, at the next half minute or after a change, whichever comes first.
///
/// Changes count from this call, not from when the task starts, so call it before
/// reading the facts shown: one coming after the read then isn't missed.
pub(super) fn later<M: Send + 'static>(timer: &'static str, msg: M) -> Task<M> {
    let change = next_change();
    Task::future(async move {
        // Lazy: the page needn't be right while nobody can see it, and
        // looking again is no reason to stay awake or keep the light up.
        let into = clock::now().rem_euclid(30) as u64;
        let half_minute = power::Timer::new(timer).after(Duration::from_secs(30 - into));
        tokio::select! {
            _ = half_minute => {}
            () = change => {}
        }
        msg
    })
}

/// The first change from this call on, and the rest of its burst.
fn next_change() -> impl Future<Output = ()> + Send + 'static {
    let mut changes = changes::subscribe();
    async move {
        loop {
            match changes.recv().await {
                Ok(_) | Err(RecvError::Lagged(_)) => break,
                Err(RecvError::Closed) => std::future::pending::<()>().await,
            }
        }
        tokio::time::sleep(SETTLE).await;
    }
}

#[derive(Clone)]
enum Msg {
    Look,
    Tab(usize),
    /// The tab before or after, round from the last to the first.
    Turn(bool),
    Link(Option<wifi::LinkDetails>),
}

/// The facts shown are read at once; only the Wi-Fi link's details come later, from the radio.
fn ask_radio(tab: usize) -> Task<Msg> {
    if tab == NETWORK { Task::future(async { Msg::Link(wifi::link().await) }) } else { Task::none() }
}

fn look() -> Task<Msg> {
    later("status", Msg::Look)
}

impl Component for Status {
    type State = View;
    type Msg = Msg;
    type Out = Request;

    fn mount(&self, view: &mut View) -> Task<Msg> {
        let next = look();
        view.read();
        Task::batch([next, ask_radio(view.tab)])
    }

    fn update(&self, view: &mut View, msg: Msg) -> Update<Msg, Request> {
        match msg {
            Msg::Look => {
                let next = look();
                view.read();
                Update::task(Task::batch([next, ask_radio(view.tab)]))
            }
            Msg::Tab(tab) => {
                view.tab = tab;
                view.read();
                Update::task(ask_radio(tab))
            }
            Msg::Turn(forward) => {
                let n = TABS.len();
                let tab = if forward { (view.tab + 1) % n } else { (view.tab + n - 1) % n };
                self.update(view, Msg::Tab(tab))
            }
            Msg::Link(link) => {
                if view.link != link {
                    view.link = link;
                    view.read();
                }
                Update::none()
            }
        }
    }

    fn view(&self, view: &View) -> Element<Msg> {
        let screen = column([
            text(TITLE).style(theme::title()).into(),
            expand(page(view.tab as u64, body(view))).into(),
            tabs(TABS, view.tab).on_select(Msg::Tab).into(),
        ])
        .spacing(theme::SPACE_M)
        .padding(theme::SPACE_L);
        // The page buttons go from tab to tab, once a tab's list has no further to scroll.
        turns(screen, Msg::Turn(false), Msg::Turn(true)).into()
    }
}

fn body(view: &View) -> Element<Msg> {
    match view.tab {
        LOG => tail(view.log.clone(), TextStyle { grey: theme::DARK, ..TextStyle::new(FontClass::Mono, 26.0) }).selectable().into(),
        POWER => column([battery_chart_view(&view.battery), facts(view.facts.clone()).into()]).spacing(theme::SPACE_M).into(),
        _ => {
            let notes = view.notes.iter().map(|n| text(n.clone()).style(theme::small()).selectable().into());
            let rows = std::iter::once(facts(view.facts.clone()).stacked(STACKED).into());
            let under = (!view.notes.is_empty()).then(|| rule().strong().into());
            scroll(column(rows.chain(under).chain(notes)).spacing(theme::SPACE_S)).into()
        }
    }
}

fn battery_chart_view(steps: &[history::Step]) -> Element<Msg> {
    let last = steps.len().saturating_sub(1);
    let mut plot = chart(CHART_HEIGHT)
        .line(steps.iter().map(|s| s.percent), CHART_LEAST)
        .bars(steps.iter().map(|s| s.charger.then_some(1.0)), 1.0)
        .label(0, "2 days ago")
        .label(steps.len() / 2, "1 day ago")
        .label(last, "now");
    let shown = |i: &usize| steps[*i].percent.is_some();
    let (first, latest) = ((0..steps.len()).find(|i| shown(i)), (0..steps.len()).rev().find(|i| shown(i)));
    for at in first.into_iter().chain(latest.filter(|l| Some(*l) != first)) {
        plot = plot.mark(at, format!("{:.0}%", steps[at].percent.unwrap_or(0.0)));
    }
    plot.into()
}

pub fn root() -> Element<Request> {
    component(Status)
}

/// A length of time, as closely as anyone wants to know it.
fn span(d: Duration) -> String {
    match d.as_secs() {
        s @ 0..60 => format!("{s}s"),
        s @ 60..3600 => format!("{}m", s / 60),
        s @ 3600..172_800 => format!("{}h {:02}m", s / 3600, s / 60 % 60),
        s => format!("{}d {}h", s / 86400, s / 3600 % 24),
    }
}

fn room(space: sys::Space) -> String {
    format!("{} free of {}", size_text(space.free), size_text(space.total))
}

fn device() -> Vec<(&'static str, String)> {
    let now = clock::local(clock::now());
    let time = format!("{:04}-{:02}-{:02} {:02}:{:02} {}", now.civil.year, now.civil.month, now.civil.day, now.civil.hour, now.civil.minute, now.zone);
    let up = clock::since_boot();
    let asleep = up.saturating_sub(Duration::from_secs_f64(sys::log::uptime().max(0.0)));
    let mut rows = vec![
        ("Time", time),
        ("Version", format!("{}, build {}", env!("CARGO_PKG_VERSION"), crate::BUILD)),
        ("Kernel", {
            let kernel = kernel(&sys::uname_release(), &sys::uname_version());
            sys::modules::which().map_or(kernel.clone(), |which| format!("{kernel}, {which}"))
        }),
        ("Up for", format!("{}, {} asleep", span(up), span(asleep))),
        ("CPU", power::cpufreq().map_or("unknown".to_owned(), |c| format!("{}, {} MHz", c.governor, c.current_khz / 1000))),
        ("Memory", sys::memory().map_or("unknown".to_owned(), |m| format!("{} of {} in use", size_text(m.used), size_text(m.total)))),
        ("Load", sys::load().map_or("unknown".to_owned(), |(load, processes)| format!("{load}, {processes} processes"))),
        ("Entropy", sys::entropy().map_or("unknown".to_owned(), |bits| format!("{bits} bits"))),
        ("Root", sys::space(Path::new("/")).map_or("unknown".to_owned(), room)),
    ];
    if cfg!(feature = "persistence") {
        rows.push(("Internal", sys::space(Path::new("/var/local")).map_or("unknown".to_owned(), room)));
    }
    if cfg!(feature = "apps") {
        let shared = store::path().and_then(sys::space).map(room);
        rows.push(("Store", shared.unwrap_or_else(|| if usb::active() == usb::Mode::Drive { "shared over USB".to_owned() } else { "not mounted".to_owned() })));
    }
    rows.push(("Lid", power::lid_closed().map_or("unknown", |closed| if closed { "closed" } else { "open" }).to_owned()));
    rows
}

fn battery_chart() -> Vec<history::Step> {
    let mut samples = history::samples();
    samples.extend(history::now());
    history::steps(&samples, clock::now(), CHART_STEP, CHART_STEPS)
}

fn power_facts() -> Vec<(&'static str, String)> {
    let battery = power::battery().ok();
    let gauge = power::gauge().ok();
    let report = power::report();
    let held: Vec<&str> = report.holds.iter().filter(|(_, n, _)| *n != power::Needs::NOTHING).map(|(name, _, _)| name.as_str()).collect();
    let wake = report.timers.iter().filter(|(_, _, wakes)| *wakes).min_by_key(|(_, due, _)| *due);
    vec![
        ("Battery", battery.as_ref().map_or("unknown".to_owned(), |b| format!("{}%, {}", b.capacity, b.status.to_lowercase()))),
        ("Now", battery.as_ref().map_or("unknown".to_owned(), |b| format!("{} mA, {:.2} V, {} °C", b.current_ma, b.voltage_mv as f32 / 1000.0, b.temperature))),
        ("Charge", gauge.map_or("unknown".to_owned(), |g| format!("{} of {} mAh", g.charge_mah, g.full_mah))),
        ("Cycles", battery.map_or("unknown".to_owned(), |b| b.cycle_count.to_string())),
        ("Charger", power::charger().map_or("unknown".to_owned(), |c| if c.online { c.kind } else { "none".to_owned() })),
        ("Last sleep", history::last_sleep().map_or("none yet".to_owned(), slept)),
        ("Light", match (backlight::get(), backlight::max()) {
            (Ok(0), _) => "off".to_owned(),
            (Ok(level), Ok(max)) => format!("{level} of {max}"),
            _ => "unknown".to_owned(),
        }),
        ("State", report.state.clone()),
        ("Held by", if held.is_empty() { "nothing".to_owned() } else { held.join(", ") }),
        ("Next wake", wake.map_or("none".to_owned(), |(name, due, _)| format!("{name}, in {}", span(*due)))),
    ]
}

/// How long, and the current it worked out at if there's any telling.
fn slept(sleep: Slept) -> String {
    let took = span(sleep.took);
    match sleep.used_mah {
        Some(used) if used > 0 && sleep.took >= SLEEP_WORTH_MEASURING => format!("{took}, about {:.0} mA", used as f32 / (sleep.took.as_secs_f32() / 3600.0)),
        _ => took,
    }
}

/// The kernel by its release, build number and date: "3.0.35-lab126 #8, 1 Aug 2023" from
/// `uname -v`'s "#8 PREEMPT Tue Aug 1 12:49:59 UTC 2023", or all of it if it's put otherwise.
fn kernel(release: &str, version: &str) -> String {
    let words: Vec<&str> = version.split_whitespace().collect();
    match words.as_slice() {
        // Ours: "#1 PREEMPT dwindle <commit> <build ID>", and before build IDs, without one.
        [number, .., ours, commit, _id] if *ours == "dwindle" => format!("{release} {number}, dwindle {commit}"),
        [number, .., ours, commit] if *ours == "dwindle" => format!("{release} {number}, dwindle {commit}"),
        [number, .., month, day, _time, _zone, year] if number.starts_with('#') => format!("{release} {number}, {day} {month} {year}"),
        _ => format!("{release} {version}"),
    }
}

/// The traffic through `name`, in and out, in bytes or in packets.
fn traffic(name: &str, packets: bool) -> String {
    net::traffic(name).map_or("none".to_owned(), |t| match packets {
        false => format!("{} in, {} out", size_text(t.rx_bytes), size_text(t.tx_bytes)),
        true => format!("{} in, {} out", t.rx_packets, t.tx_packets),
    })
}

/// Errors and drops on `name`, if there are any.
fn losses(label: &str, name: &str) -> Option<String> {
    let t = net::traffic(name)?;
    let counts = [(t.rx_errors, "errors in"), (t.tx_errors, "errors out"), (t.rx_dropped, "dropped in"), (t.tx_dropped, "dropped out")];
    let lost: Vec<String> = counts.iter().filter(|(n, _)| *n > 0).map(|(n, what)| format!("{n} {what}")).collect();
    (!lost.is_empty()).then(|| format!("{label}: {}", lost.join(", ")))
}

/// The labels of rows too long to sit beside their labels, whose values go under them.
const STACKED: &[&str] = &["IPv6"];

/// An interface's IPv6 addresses, a global one and a link-local one, a line each: always two
/// lines, so that the lines under them stay put, or none without IPv6 in the kernel.
fn ipv6_lines(name: &str) -> String {
    let Some(addresses) = net::ipv6_prefixes(name) else { return "not in this kernel".to_owned() };
    let (local, global): (Vec<_>, Vec<_>) = addresses.iter().partition(|(a, _)| a.segments()[0] & 0xffc0 == 0xfe80);
    let line = |found: &[&(std::net::Ipv6Addr, u8)], none: &str| match found {
        [] => none.to_owned(),
        [(a, prefix)] => format!("{a}/{prefix}"),
        [(a, prefix), more @ ..] => format!("{a}/{prefix}, and {} more", more.len()),
    };
    format!("{}\n{}", line(&global, "no global address"), line(&local, "no link-local address"))
}

/// The link-local address alone, which is all USB has: short enough to sit beside its label.
fn link_local(name: &str) -> String {
    match net::ipv6_prefixes(name) {
        None => "not in this kernel".to_owned(),
        Some(addresses) => addresses.iter().find(|(a, _)| a.segments()[0] & 0xffc0 == 0xfe80).map_or("none".to_owned(), |(a, _)| a.to_string()),
    }
}

/// The name servers in use, whichever way they were chosen.
fn name_servers() -> String {
    let servers: Vec<String> = net::resolver::upstreams().iter().map(ToString::to_string).collect();
    if servers.is_empty() { "none".to_owned() } else { servers.join(", ") }
}

fn network(link: Option<&wifi::LinkDetails>) -> (Vec<(&'static str, String)>, Vec<String>) {
    let mut rows = Vec::new();
    #[cfg(not(feature = "persistence"))]
    rows.push(("SSH", format!("root@{}, password {}", net::KINDLE_IP, crate::admin::ssh::password())));
    let status = wifi::status();
    let (state, ssid, signal) = match &status {
        wifi::Status::Connected { ssid, signal_dbm, .. } => {
            let now = link.and_then(|l| l.signal_dbm).or(*signal_dbm);
            ("connected".to_owned(), ssid.clone(), now.map_or("unknown".to_owned(), |d| format!("{d} dBm")))
        }
        wifi::Status::Searching(ssid) | wifi::Status::Connecting(ssid) => (status.to_string(), ssid.clone(), "none".to_owned()),
        other => (other.to_string(), "none".to_owned(), "none".to_owned()),
    };
    let ipv4 = |name| net::ipv4_prefix(name).map_or("none".to_owned(), |(ip, prefix)| format!("{ip}/{prefix}"));
    let router6 = if net::ipv6() { net::ipv6_routers(wifi::IFNAME).first().map_or("none".to_owned(), |r| r.to_string()) } else { "not in this kernel".to_owned() };
    let mode = usb::active();
    rows.extend([
        ("Name", net::hostname()),
        ("Wi-Fi", state),
        ("Network", ssid),
        ("Signal", signal),
        ("Channel", link.map_or("none".to_owned(), |l| match wifi::channel(l.freq_mhz) {
            Some(channel) => format!("{channel}, {} MHz", l.freq_mhz),
            None => format!("{} MHz", l.freq_mhz),
        })),
        ("Bitrate", link.and_then(|l| l.bitrate_kbps).map_or("unknown".to_owned(), |kbps| format!("{:.1} Mbit/s", kbps as f32 / 1000.0))),
        ("MAC", link.map_or_else(|| std::fs::read_to_string(format!("/sys/class/net/{}/address", wifi::IFNAME)).map_or("unknown".to_owned(), |m| m.trim().to_owned()), |l| l.mac.clone())),
        ("IPv4", ipv4(wifi::IFNAME)),
        ("IPv4 router", link.and_then(|l| l.router).map_or("none".to_owned(), |r| r.to_string())),
        ("IPv6", ipv6_lines(wifi::IFNAME)),
        ("IPv6 router", router6),
        ("DNS", name_servers()),
        ("Traffic", traffic(wifi::IFNAME, false)),
        ("Packets", traffic(wifi::IFNAME, true)),
        ("Last failure", wifi::last_failure().unwrap_or_else(|| "none".to_owned())),
        ("USB", match mode {
            usb::Mode::Network => "network",
            usb::Mode::Drive => "drive",
            usb::Mode::Serial => "serial console",
            usb::Mode::Charge => "charge only",
            usb::Mode::Hid => "HID",
        }
        .to_owned()),
        ("USB link", if net::usb_connected() { "up" } else { "down" }.to_owned()),
        ("USB IPv4", ipv4(net::USB_IF)),
        ("USB IPv6", link_local(net::USB_IF)),
        ("USB traffic", traffic(net::USB_IF, false)),
        ("USB packets", traffic(net::USB_IF, true)),
        ("Lost", {
            let lost: Vec<String> = [losses("Wi-Fi", wifi::IFNAME), losses("USB", net::USB_IF)].into_iter().flatten().collect();
            if lost.is_empty() { "nothing".to_owned() } else { lost.join("; ") }
        }),
    ]);
    (rows, Vec::new())
}

fn services() -> (Vec<(&'static str, String)>, Vec<String>) {
    let mut rows = Vec::new();
    #[cfg(feature = "apps")]
    {
        let pages = store::path().map(|root| dwindle_api::print::pages(root).len());
        rows.push(("Printer", match (crate::print::state(), pages) {
            (None, _) => "off".to_owned(),
            (Some(_), Some(pages)) => format!("on, {pages} pages"),
            (Some(_), None) => "on".to_owned(),
        }));
        rows.push(("VNC", crate::vnc::state().map_or("off".to_owned(), |(_, _, local_only)| {
            let clients = crate::vnc::clients();
            format!("on, {}, {clients} connected", if local_only { "this Dwindle only" } else { "all interfaces" })
        })));
    }
    let reports = service::reports();
    rows.extend(reports.iter().map(|r| (r.name, service_state(&r.state, r.lasted(), r.failures))));
    let notes = reports
        .iter()
        .filter_map(|r| Some(format!("{}: {} failures, last: {}", r.name, r.failures, r.last_error.as_ref()?)))
        .collect();
    (rows, notes)
}

/// On one line with the service: its state, and whether to look further down.
fn service_state(state: &State, lasted: Duration, failures: u32) -> String {
    let doing = match state {
        State::Failed(_) => state.to_string(),
        _ => format!("{state} for {}", span(lasted)),
    };
    match failures {
        0 => doing,
        1 => format!("{doing}, 1 failure"),
        n => format!("{doing}, {n} failures"),
    }
}

#[cfg(test)]
mod tests {
    use dwindle_ui::runtime::Ui;

    use super::*;

    #[tokio::test]
    async fn a_change_before_the_wait_starts_still_counts() {
        let change = next_change();
        changes::notify(changes::Change::Lid);
        tokio::time::timeout(Duration::from_secs(5), change).await.expect("the change was missed");
    }

    #[test]
    fn a_service_says_if_it_has_failed() {
        let lasted = Duration::from_secs(125);
        assert_eq!(service_state(&State::Running, lasted, 0), "running for 2m");
        assert_eq!(service_state(&State::Running, lasted, 1), "running for 2m, 1 failure");
        assert_eq!(service_state(&State::Failed(None), lasted, 3), "failed, 3 failures");
    }

    #[test]
    fn a_kernel_is_its_release_number_and_date() {
        assert_eq!(kernel("3.0.35-lab126", "#8 PREEMPT Tue Aug 1 12:49:59 UTC 2023"), "3.0.35-lab126 #8, 1 Aug 2023");
        assert_eq!(kernel("3.0.35-lab126", "#1 PREEMPT dwindle be0eea0072"), "3.0.35-lab126 #1, dwindle be0eea0072");
        assert_eq!(kernel("3.0.35-dwindle", "#1 PREEMPT dwindle be0eea0072-dirty c33abffe"), "3.0.35-dwindle #1, dwindle be0eea0072-dirty");
        assert_eq!(kernel("6.1.0", "something else"), "6.1.0 something else");
    }

    #[test]
    fn spans_read_in_the_units_that_suit_them() {
        assert_eq!(span(Duration::from_secs(12)), "12s");
        assert_eq!(span(Duration::from_secs(125)), "2m");
        assert_eq!(span(Duration::from_secs(6300)), "1h 45m");
        assert_eq!(span(Duration::from_secs(200_000)), "2d 7h");
    }

    #[test]
    fn a_long_sleep_says_what_it_drew_and_a_short_one_doesnt() {
        assert_eq!(slept(Slept { took: Duration::from_secs(43593), used_mah: Some(35) }), "12h 06m, about 3 mA");
        assert_eq!(slept(Slept { took: Duration::from_secs(600), used_mah: Some(15) }), "10m");
        assert_eq!(slept(Slept { took: Duration::from_secs(43593), used_mah: Some(-20) }), "12h 06m");
        assert_eq!(slept(Slept { took: Duration::from_secs(43593), used_mah: None }), "12h 06m");
    }

    /// Writes how the tabs look as PGM files where `STATUS_SCREENS` says, to look at:
    /// `cargo test --lib -- --ignored status_screens`.
    #[test]
    #[ignore]
    fn status_screens() {
        let dir = std::env::var("STATUS_SCREENS").unwrap();
        let rows = |pairs: &[(&'static str, &str)]| pairs.iter().map(|(l, v)| (*l, (*v).to_owned())).collect::<Vec<_>>();
        let save = |name: &str, view: View| {
            let mut ui = Ui::new(Status.view(&view), 1072, 1448);
            ui.render();
            let frame = ui.frame();
            let mut out = format!("P5\n{} {}\n255\n", frame.width, frame.height).into_bytes();
            for y in 0..frame.height {
                out.extend((0..frame.width).map(|x| frame.get(x, y)));
            }
            std::fs::write(format!("{dir}/{name}.pgm"), out).unwrap();
        };
        save(
            "device",
            View {
                tab: DEVICE,
                facts: rows(&[
                    ("Time", "2026-11-04 19:39 CET"),
                    ("Version", "0.1.0, build 736f581c2a-dirty"),
                    ("Kernel", "3.0.35-lab126 #8, 1 Aug 2023"),
                    ("Up for", "1h 45m, 34m asleep"),
                    ("CPU", "ondemand, 396 MHz"),
                    ("Memory", "43.2 MB of 527 MB in use"),
                    ("Load", "0.05 0.15 0.19, 65 processes"),
                    ("Entropy", "3377 bits"),
                    ("Root", "438 MB free of 470 MB"),
                    ("Internal", "41.0 MB free of 62.0 MB"),
                    ("Store", "1.12 GB free of 1.30 GB"),
                    ("Lid", "open"),
                ]),
                ..View::default()
            },
        );
        let samples: Vec<history::Sample> = (0..190)
            .map(|i| {
                let charger = (120..135).contains(&i);
                let percent = if i < 120 { 95 - i * 3 / 10 } else if i < 135 { 59 + (i - 120) * 2 } else { 89 - (i - 135) / 5 };
                history::Sample { at: i as i64 * 900, percent: percent as u8, charger }
            })
            .filter(|s| !(40 * 900..75 * 900).contains(&s.at))
            .collect();
        save(
            "power",
            View {
                tab: POWER,
                battery: history::steps(&samples, 190 * 900, CHART_STEP, CHART_STEPS),
                facts: rows(&[
                    ("Battery", "78%, discharging"),
                    ("Now", "-118 mA, 4.02 V, 24 °C"),
                    ("Charge", "1098 of 1408 mAh"),
                    ("Cycles", "41"),
                    ("Charger", "none"),
                    ("Last sleep", "12h 06m, about 3 mA"),
                    ("Light", "12 of 24"),
                    ("State", "awake, light on"),
                    ("Held by", "wifi, ui"),
                    ("Next wake", "wifi-leases, in 3h 12m"),
                ]),
                ..View::default()
            },
        );
        save(
            "network",
            View {
                tab: NETWORK,
                facts: rows(&[
                    ("Name", "dwindle"),
                    ("Wi-Fi", "connected"),
                    ("Network", "Home"),
                    ("Signal", "-58 dBm"),
                    ("Channel", "6, 2437 MHz"),
                    ("Bitrate", "65.0 Mbit/s"),
                    ("MAC", "00:fc:8b:d2:25:52"),
                    ("IPv4", "192.168.0.64/24"),
                    ("IPv4 router", "192.168.0.1"),
                    ("IPv6", "2a02:8084:2162:c580:2fc:8bff:fed2:2552/64\nfe80::2fc:8bff:fed2:2552/64"),
                    ("IPv6 router", "fe80::9698:8fff:fe5e:e14c"),
                    ("DNS", "192.168.0.1"),
                    ("Traffic", "12.3 MB in, 1.20 MB out"),
                    ("Packets", "10234 in, 2345 out"),
                    ("Last failure", "none"),
                    ("USB", "network"),
                    ("USB link", "up"),
                    ("USB IPv4", "192.168.15.244/24"),
                    ("USB IPv6", "fe80::64:77ff:fe6e:1"),
                    ("USB traffic", "1.02 MB in, 3.40 MB out"),
                    ("USB packets", "4120 in, 3980 out"),
                    ("Lost", "Wi-Fi: 3 dropped in"),
                ]),
                ..View::default()
            },
        );
        let names = ["reaper", "links", "usb", "usb-mode", "console", "dhcp", "ssh", "wifi", "wifi-leases", "mdns-usb", "mdns-wifi", "sntp", "print", "vnc", "panel", "powerbutton", "battery", "ui"];
        let mut lines = vec![("Printer", "on, 12 pages".to_owned()), ("VNC", "on, all interfaces, 1 connected".to_owned())];
        lines.extend(names.iter().map(|n| (*n, "running for 1h 45m".to_owned())));
        save(
            "services",
            View { tab: SERVICES, facts: lines, notes: vec!["wifi: 2 failures, last: the radio's firmware did not answer".to_owned()], ..View::default() },
        );
        save("log", View { tab: LOG, log: (0..60).map(|i| format!("{i}.123 power: woke after 12.3s (not the alarm)")).collect(), ..View::default() });
    }
}
