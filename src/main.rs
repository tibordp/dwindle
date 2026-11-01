//! dwindle: a single-process userland for the Kindle Paperwhite 3.
//!
//! As PID 1 it brings the system up (device nodes, persistent log, USB
//! networking, display), then serves SSH over USB. Run as `dwindle --hosted`
//! under the stock system it skips the boot work and only runs the display,
//! the power button and the network services.

use std::path::Path;
use std::time::Duration;

use dwindle::sys::control::{self, Mode};
#[cfg(feature = "persistence")]
use dwindle::settings;
use dwindle::{admin::ssh, apps, log, net::{self, dhcp, mdns, resolver, sntp, wifi}, power, sys::{self, clock, devices, rng, uevent}, ui};

const POWER_BUTTON: &str = "/dev/input/event0";
const TOUCHSCREEN: &str = "/dev/input/event1";
const FRAMEBUFFER: &str = "/dev/fb0";
const POWER_HOLD: Duration = Duration::from_secs(1);
#[cfg(feature = "persistence")]
const LOG_DIR: &str = "/var/local/dwindle";
#[cfg(feature = "persistence")]
const SETTINGS: &str = "/var/local/dwindle/settings";
const SSH_PORT: u16 = 22;
const HOSTED_SSH_PORT: u16 = 2022;

/// Display and touch modules, in load order.
const MODULES: &[&str] = &[
    "extra/mxc_epdc_eink.ko",
    "kernel/drivers/video/mxc/mxc_epdc_fb.ko",
    "kernel/drivers/input/touchscreen/cyttsp4_i2c.ko",
    "kernel/drivers/input/touchscreen/cyttsp4_core.ko",
    "kernel/drivers/input/touchscreen/cyttsp4_mt_b.ko",
];

struct Args {
    hosted: bool,
    /// Off unless asked for: a hung boot is recovered with the power button.
    deadman: Option<Duration>,
}

fn parse_args() -> Args {
    let mut args = Args { hosted: false, deadman: None };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--hosted" => args.hosted = true,
            "--deadman" => {
                args.deadman = Some(Duration::from_secs(it.next().and_then(|s| s.parse().ok()).unwrap_or(180)))
            }
            _ => log!("ignoring argument {arg:?}"),
        }
    }
    args
}

fn main() {
    let pid1 = std::process::id() == 1;
    let args = parse_args();
    let mode = if pid1 { Mode::Pid1 } else { Mode::Hosted };
    if !pid1 && !args.hosted {
        eprintln!("not PID 1; pass --hosted to run under another init");
        std::process::exit(2);
    }

    std::panic::set_hook(Box::new(move |info| match mode {
        Mode::Pid1 => control::bail(mode, &format!("panic: {info}")),
        Mode::Hosted => log!("panic: {info}"),
    }));

    log!("dwindle {} starting as pid {}", env!("CARGO_PKG_VERSION"), std::process::id());
    control::spawn_deadman(mode, args.deadman);

    if pid1 {
        boot();
    } else {
        #[cfg(feature = "persistence")]
        settings::load(Path::new(SETTINGS));
        power::start(false);
        if Path::new(&format!("/sys/class/net/{}", net::USB_IF)).exists() {
            net::configure_usb();
        }
    }

    // A short press sleeps (and wakes from a quiet wake), a long one offers
    // the power menu; under stock, stock owns the button. Very long, the
    // hardware resets the device, however stuck it is.
    if pid1 {
        control::spawn_power_button(POWER_BUTTON, POWER_HOLD, power::button, ui::power_menu);
    }

    net::watch_links();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap_or_else(|e| control::bail(mode, &format!("tokio runtime: {e}")));

    // The display is not needed to get a shell, so the compositor runs on
    // its own thread and a failure there only gets logged. The apps are
    // tasks; the first is in front at boot.
    let handle = runtime.handle().clone();
    std::thread::Builder::new()
        .name("ui".into())
        .spawn(move || ui::run(FRAMEBUFFER, TOUCHSCREEN, apps::list(), handle, mode))
        .expect("spawn ui");

    runtime.block_on(async {
        tokio::spawn(dhcp::server::serve(net::USB_IF));
        tokio::spawn(wifi::keep_leases());
        if pid1 {
            tokio::spawn(mdns::serve());
            tokio::spawn(sntp::keep_time());
        }
        let port = if pid1 { SSH_PORT } else { HOSTED_SSH_PORT };
        if let Err(e) = ssh::serve(mode, port).await {
            log!("ssh: {e}");
        }
    });

    log!("network services stopped; idle");
    loop {
        std::thread::park();
    }
}

/// Everything a stock boot does before the display works, minus Amazon.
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

    // A crashed PID 1 must reboot rather than hang.
    for (name, value) in [("kernel/panic", "10"), ("kernel/panic_on_oops", "1"), ("kernel/hotplug", "")] {
        if let Err(e) = sys::sysctl(name, value) {
            log!("sysctl {name}: {e}");
        }
    }

    devices::coldplug();
    sys::log::attach_kmsg();
    control::spawn_reaper();

    #[cfg(feature = "persistence")]
    match sys::mount("/dev/mmcblk0p3", "/var/local", "ext3", libc::MS_NOATIME, None) {
        Ok(()) => {
            let _ = std::fs::create_dir_all(LOG_DIR);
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

    if let Err(e) = uevent::spawn() {
        log!("uevent listener: {e}");
    }

    // Before anything that holds or sets timers. It restores the light, as
    // the settings have it (all defaults without /var/local).
    power::start(true);
    power::add_step("screen", ui::Screen);
    power::add_step("usb", net::UsbSleep::default());

    // USB first: it is the way back in if anything after it fails.
    let modules = Path::new("/lib/modules").join(sys::uname_release());
    net::bring_up(&modules);
    wifi::spawn();

    for name in MODULES {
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
        if Path::new("/dev/fb0").exists() {
            let read = |p: &str| std::fs::read_to_string(p).map(|s| s.trim().to_owned()).unwrap_or_else(|e| e.to_string());
            log!(
                "waveform: source {}, version {}",
                read("/proc/eink/waveform/source"),
                read("/proc/eink/waveform/human_version")
            );
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    log!("/dev/fb0 did not appear within 30s");
}
