//! dwindle: the userland for the Kindle Paperwhite 3.
//!
//! As PID 1 it brings the system up (device nodes, persistent log), then runs
//! its services: USB networking, the display, SSH and the rest. It's also the binary some
//! apps run as, each in a process of its own.

use std::io;
use std::path::Path;
use std::time::Duration;

use dwindle::service::{self, Service};
use dwindle::sys::control;
#[cfg(feature = "persistence")]
use dwindle::settings;
use dwindle::{admin::{console, ssh}, apps, board, log, net::{self, dhcp, mdns, resolver, sntp, wifi}, power, sys::{self, clock, devices, modules, rng, uevent}, ui, usb};

const POWER_HOLD: Duration = Duration::from_secs(1);
#[cfg(feature = "persistence")]
const LOG_DIR: &str = "/var/local/dwindle";
#[cfg(feature = "persistence")]
const SETTINGS: &str = "/var/local/dwindle/settings";
const SSH_PORT: u16 = 22;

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
    if let Err(e) = sys::set_oom_score(-1000) {
        log!("oom score: {e}");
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

/// Everything that runs from here on. USB comes first among the services that depend on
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
        Service::thread("wifi", wifi::run).after("usb").on_sleep(wifi::Sleep),
        // On if the setting says, and from then on as it does.
        #[cfg(feature = "bluetooth")]
        Service::once("bluetooth", || {
            dwindle::bluetooth::start();
            Ok(())
        }),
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
        Service::thread("powerbutton", || match board::get().power_button() {
            board::PowerButton::Input(path) => control::watch_power_button(path, POWER_HOLD, power::button, ui::power_menu),
            // The button's presses and holds come with the kernel's events: see sys::uevent.
            board::PowerButton::Uevent(_) => Ok(()),
        }),
        // The display is not needed to get a shell, so a failure here only
        // gets logged.
        Service::thread("ui", move || ui::run(apps::shell(), runtime.clone()))
            .after("panel")
            .no_retry()
            .on_sleep(ui::Screen)
            .on_stop(ui::going_down),
    ]
}

/// Loads the display and touch drivers, and waits for the panel to show up.
fn bring_up_panel() -> io::Result<()> {
    let amazons = modules::Kernel::running() == modules::Kernel::Amazons;
    let panel = &board::get().panel;
    if let Some(driver) = &panel.amazons_driver
        && !amazons
        && let Err(e) = load_amazons_panel_driver(driver)
    {
        log!("panel: Amazon's driver: {e}");
    }
    for (module, params) in panel.modules {
        if module.name == modules::EINK.name && !amazons {
            continue;
        }
        match modules::load(module, params) {
            Ok(()) => log!("module {}: loaded", module.name),
            Err(e) => log!("module {e}"),
        }
    }

    // Let the CPU drop to 396 MHz when idle; the kernel boots at 996.
    match power::set_governor("ondemand") {
        Ok(()) => log!("cpu: ondemand"),
        Err(e) => log!("cpu: {e}"),
    }

    for _ in 0..300 {
        if Path::new(panel.framebuffer).exists() {
            let read = |p: &str| std::fs::read_to_string(p).map(|s| s.trim().to_owned());
            match read("/proc/eink/waveform/human_version") {
                Ok(version) => log!(
                    "waveform: source {}, version {version}",
                    read("/proc/eink/waveform/source").unwrap_or_else(|e| e.to_string())
                ),
                // The Kindle 4's driver, eink_fb, has only its version.
                Err(_) => match read("/proc/eink_fb/waveform_version") {
                    Ok(version) => log!("waveform: version {version}"),
                    Err(e) => log!("waveform: version: {e}"),
                },
            }
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(io::Error::other(format!("{} did not appear within 30s", panel.framebuffer)))
}

/// Amazon's panel driver, into a kernel of ours, which can't build it: from the initramfs in
/// the boot image, with its version checks waived (`modules/README.md` says why that's safe),
/// and the waveform's partition mounted read-only where it reads the waveform from.
fn load_amazons_panel_driver(driver: &board::AmazonsPanel) -> io::Result<()> {
    let (name, _) = sys::waveform::read()?;
    let partition = board::get().waveform.as_ref().ok_or_else(|| io::Error::other("the board has no waveform area"))?.device;
    match sys::mount(partition, driver.waveform_at, "vfat", libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, None) {
        Ok(()) => {}
        Err(e) if e.raw_os_error() == Some(libc::EBUSY) => {}
        Err(e) => return Err(io::Error::new(e.kind(), format!("mounting {partition} at {}: {e}", driver.waveform_at))),
    }
    let ramdisk = sys::bootimage::ramdisk(driver.boot_image)?;
    let module = sys::bootimage::file(&ramdisk, driver.module)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("no {} in {}'s initramfs", driver.module, driver.boot_image)))?;
    sys::load_module_image_unchecked(module, &format!("waveform={name}"))?;
    log!("panel: Amazon's driver loaded, {} bytes, with the waveform {name}", module.len());
    Ok(())
}

/// The mounts, kernel settings and device nodes everything else takes for granted.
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
    // Warm before anything that might hang, the kexec included, so that the kernel's log is
    // there to read after the watchdog's reset.
    if let Some(path) = board::get().power.warm_watchdog
        && let Err(e) = std::fs::write(path, "1")
    {
        log!("watchdog: making its reset warm: {e}");
    }
    // First, as the kernel it leads to brings everything up again. See sys::kexec.
    #[cfg(feature = "kernel")]
    sys::kexec::into_ours();

    #[cfg(feature = "persistence")]
    // Ordered, which our kernel defaults to and Amazon's doesn't: with theirs, writeback, a
    // file written just before a reset can hold its blocks' old data.
    match sys::mount(board::get().disk.data, "/var/local", "ext3", libc::MS_NOATIME, Some("data=ordered")) {
        Ok(()) => {
            let _ = std::fs::create_dir_all(LOG_DIR);
            // Keys and settings are in there, and an app has no business in any of it.
            let _ = std::fs::set_permissions(LOG_DIR, std::os::unix::fs::PermissionsExt::from_mode(0o700));
            let current = format!("{LOG_DIR}/boot.log");
            let _ = std::fs::rename(&current, format!("{LOG_DIR}/boot.log.1"));
            if let Err(e) = sys::log::attach_file(Path::new(&current)) {
                log!("log file: {e}");
            }
            let kernel = format!("{LOG_DIR}/kernel.log");
            let _ = std::fs::rename(&kernel, format!("{LOG_DIR}/kernel.log.1"));
            if let Err(e) = sys::log::keep_kernel_log(Path::new(&kernel)) {
                log!("kernel log file: {e}");
            }
            // The kernel's log as it was at an orderly reboot, before kernel.log took its place.
            let _ = std::fs::remove_file(format!("{LOG_DIR}/dmesg.log"));
            rng::seed();
            settings::load(Path::new(SETTINGS));
        }
        Err(e) => log!("mount /var/local: {e}"),
    }
    #[cfg(not(feature = "persistence"))]
    rng::seed_without_disk();
    log!("{}, kernel {}, clock {}", board::get().name, sys::uname_release(), clock::format(clock::now()));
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
