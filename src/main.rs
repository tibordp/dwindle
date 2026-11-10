//! dwindle: the userland for the Kindle Paperwhite 3.
//!
//! As PID 1 it brings the system up (device nodes, persistent log), then runs
//! its services: USB networking, the display, SSH and the rest. It's also what some
//! apps run as, each in a process of its own.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dwindle::service::{self, Service};
use dwindle::sys::control;
#[cfg(feature = "persistence")]
use dwindle::settings;
use dwindle::{admin::{console, ssh}, apps, log, net::{self, dhcp, mdns, resolver, sntp, wifi}, power, sys::{self, clock, devices, rng, uevent}, ui, usb};

const POWER_BUTTON: &str = "/dev/input/event0";
const TOUCHSCREEN: &str = "/dev/input/event1";
const FRAMEBUFFER: &str = "/dev/fb0";
const POWER_HOLD: Duration = Duration::from_secs(1);
#[cfg(feature = "persistence")]
const LOG_DIR: &str = "/var/local/dwindle";
#[cfg(feature = "persistence")]
const SETTINGS: &str = "/var/local/dwindle/settings";
const SSH_PORT: u16 = 22;

/// Display and touch modules, in load order.
const MODULES: &[&str] = &[
    EINK,
    "kernel/drivers/video/mxc/mxc_epdc_fb.ko",
    "kernel/drivers/input/touchscreen/cyttsp4_i2c.ko",
    "kernel/drivers/input/touchscreen/cyttsp4_core.ko",
    "kernel/drivers/input/touchscreen/cyttsp4_mt_b.ko",
];

/// Amazon's own, which their panel driver needs to load. Ours is built without what it's for,
/// their gentler waveforms, so our kernel's modules have none.
const EINK: &str = "extra/mxc_epdc_eink.ko";

struct Args {
    /// Off unless asked for: a hung boot is recovered with the power button.
    deadman: Option<Duration>,
}

fn parse_args() -> Args {
    let mut args = Args { deadman: None };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--deadman" => {
                args.deadman = Some(Duration::from_secs(it.next().and_then(|s| s.parse().ok()).unwrap_or(180)))
            }
            _ => log!("ignoring argument {arg:?}"),
        }
    }
    args
}

fn main() {
    // An app in a process of its own: see ui::child.
    #[cfg(feature = "apps")]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        match args.split_first().map(|(first, rest)| (first.as_str(), rest)) {
            Some(("app", rest)) => ui::child::main(rest),
            Some(("app-check", [buffer])) => ui::child::check_confinement(buffer),
            #[cfg(feature = "chroots")]
            Some(("chroot-helper", rest)) => dwindle::chroots::helper::main(rest),
            _ => {}
        }
    }
    let args = parse_args();
    if std::process::id() != 1 {
        eprintln!("dwindle only runs as PID 1");
        std::process::exit(2);
    }

    std::panic::set_hook(Box::new(|info| control::bail(&format!("panic: {info}"))));

    log!("dwindle {} starting as pid {}", env!("CARGO_PKG_VERSION"), std::process::id());
    control::spawn_deadman(args.deadman);
    boot();
    // Anything else goes first if the kernel runs out of memory and has to choose.
    #[cfg(feature = "apps")]
    if let Err(e) = std::fs::write("/proc/self/oom_score_adj", "-1000") {
        log!("oom_score_adj: {e}");
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap_or_else(|e| control::bail(&format!("tokio runtime: {e}")));
    // Apps in this process ask for things the same way.
    #[cfg(feature = "apps")]
    dwindle::api::serve_here(runtime.handle().clone());
    log!("booted from {}", std::env::current_exe().map_or_else(|e| e.to_string(), |p| p.display().to_string()));
    service::start(services(runtime.handle().clone()), runtime.handle());
    runtime.block_on(std::future::pending::<()>());
}

/// Everything that runs from here on. USB comes first among what depends on
/// loading modules, as it is the way back in if anything after it fails.
fn services(runtime: tokio::runtime::Handle) -> Vec<Service> {
    vec![
        Service::thread("reaper", control::reap_orphans),
        Service::thread("links", net::watch_links),
        Service::once("usb", || {
            net::bring_up();
            usb::start();
            Ok(())
        })
        .on_sleep(usb::Sleep),
        Service::keyed("usb-mode", || Some(usb::state()), usb::follow).after("usb"),
        Service::keyed("console", || usb::serial_up().then_some(()), |()| console::serve()),
        Service::keyed("dhcp", net::usb_index, |_| dhcp::server::serve(net::USB_IF)),
        Service::keyed("ssh", ssh::state, |()| ssh::serve(SSH_PORT)),
        Service::thread("wifi", wifi::run).after("usb"),
        Service::task("wifi-leases", wifi::keep_leases),
        Service::keyed("mdns-usb", || mdns::state(net::USB_IF), |state| mdns::serve(net::USB_IF, state)),
        Service::keyed("mdns-wifi", || mdns::state(wifi::IFNAME), |state| mdns::serve(wifi::IFNAME, state)),
        Service::keyed("sntp", sntp::server, sntp::keep_time),
        // After `usb`, which brings up `lo`.
        #[cfg(feature = "resolver")]
        Service::task("resolver", net::stub::serve).after("usb"),
        #[cfg(feature = "apps")]
        Service::keyed("print", dwindle::print::state, dwindle::print::serve),
        #[cfg(feature = "apps")]
        Service::keyed("vnc", dwindle::vnc::state, dwindle::vnc::serve),
        Service::task("battery", power::history::run).on_sleep(power::history::Sleep).on_stop(|_| power::history::save()),
        Service::once("panel", bring_up_panel).after("usb"),
        // A short press sleeps (and wakes from a quiet wake), a long one offers
        // the power menu. Very long, the hardware resets the device, however
        // stuck it is.
        Service::thread("powerbutton", || control::watch_power_button(POWER_BUTTON, POWER_HOLD, power::button, ui::power_menu)),
        // The display is not needed to get a shell, so a failure here only
        // gets logged.
        Service::thread("ui", move || ui::run(FRAMEBUFFER, TOUCHSCREEN, apps::shell(), runtime.clone()))
            .after("panel")
            .no_retry()
            .on_sleep(ui::Screen)
            .on_stop(ui::going_down),
    ]
}

fn modules() -> PathBuf {
    Path::new("/lib/modules").join(sys::uname_release())
}

/// Loads the display and touch drivers, and waits for the panel to show up.
fn bring_up_panel() -> io::Result<()> {
    let modules = modules();
    for name in MODULES {
        if *name == EINK && !modules.join(name).exists() {
            continue;
        }
        match sys::load_module(&modules.join(name), "") {
            Ok(()) => log!("module {name}: loaded"),
            Err(e) => log!("module {name}: {e}"),
        }
    }

    // Let the CPU drop to 396 MHz when idle; the kernel boots at 996.
    match power::set_governor("ondemand") {
        Ok(()) => log!("cpu: ondemand"),
        Err(e) => log!("cpu: {e}"),
    }

    for _ in 0..300 {
        if Path::new(FRAMEBUFFER).exists() {
            let read = |p: &str| std::fs::read_to_string(p).map(|s| s.trim().to_owned()).unwrap_or_else(|e| e.to_string());
            log!(
                "waveform: source {}, version {}",
                read("/proc/eink/waveform/source"),
                read("/proc/eink/waveform/human_version")
            );
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(io::Error::other(format!("{FRAMEBUFFER} did not appear within 30s")))
}

/// What everything else takes for granted.
fn boot() {
    for (src, target, fstype, flags, data) in [
        ("proc", "/proc", "proc", libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, None),
        ("sysfs", "/sys", "sysfs", libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, None),
        ("tmpfs", "/dev", "tmpfs", libc::MS_NOSUID, Some("mode=755")),
    ] {
        if let Err(e) = sys::mount(src, target, fstype, flags, data) {
            log!("mount {target}: {e}");
        }
    }

    // A crashed PID 1 must reboot rather than hang. Modules are ours to load: left
    // to itself, the kernel runs stock's modprobe for an interface that isn't there,
    // and its alias brings back the USB gadget unloaded for a sleep.
    for (name, value) in [("kernel/panic", "10"), ("kernel/panic_on_oops", "1"), ("kernel/hotplug", ""), ("kernel/modprobe", "")] {
        if let Err(e) = sys::sysctl(name, value) {
            log!("sysctl {name}: {e}");
        }
    }

    #[cfg(feature = "apps")]
    for (name, value) in ui::child::NO_SYSV_IPC {
        if let Err(e) = sys::sysctl(name, value) {
            log!("sysctl {name}: {e}");
        }
    }

    devices::coldplug();
    sys::log::attach_kmsg();
    // First, as the kernel it leads to brings everything up again. See sys::kexec.
    #[cfg(feature = "kexec")]
    sys::kexec::into_ours();

    #[cfg(feature = "persistence")]
    // Ordered, which our kernel defaults to and Amazon's doesn't: with theirs, writeback, a
    // file written just before a reset can hold what its blocks had before.
    match sys::mount("/dev/mmcblk0p3", "/var/local", "ext3", libc::MS_NOATIME, Some("data=ordered")) {
        Ok(()) => {
            let _ = std::fs::create_dir_all(LOG_DIR);
            // Keys and settings are in there, and an app has no business in any of it.
            let _ = std::fs::set_permissions(LOG_DIR, std::os::unix::fs::PermissionsExt::from_mode(0o700));
            let current = format!("{LOG_DIR}/boot.log");
            let _ = std::fs::rename(&current, format!("{LOG_DIR}/boot.log.1"));
            if let Err(e) = sys::log::attach_file(Path::new(&current)) {
                log!("log file: {e}");
            }
            rng::seed();
            settings::load(Path::new(SETTINGS));
        }
        Err(e) => log!("mount /var/local: {e}"),
    }
    #[cfg(not(feature = "persistence"))]
    rng::seed_without_disk();
    log!("kernel {}, clock {}", sys::uname_release(), clock::format(clock::now()));
    net::keep_kernel_hostname();
    resolver::start();
    #[cfg(feature = "chroots")]
    dwindle::chroots::boot();

    if let Err(e) = uevent::spawn() {
        log!("uevent listener: {e}");
    }

    // Before anything that holds or sets timers. It restores the light, as
    // the settings have it (all defaults without /var/local).
    power::start();
}
