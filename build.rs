//! Which source the binary was built from: the commit, and "-dirty" if the tree had changes
//! that aren't in it, as `DWINDLE_BUILD`. Without git or a repository it's "unknown".
//!
//! With the `apps` feature, THIRD-PARTY.md gzipped, as `$OUT_DIR/third-party.md.gz`.
//!
//! With the `kernel` feature, also our kernel and our modules for one platform,
//! `DWINDLE_PLATFORM` (`wario`, the default, `rex` or `yoshi`), from the files `modules/build-kernel.sh`
//! and `modules/build.sh` left in the platform's directory, `kernel/out/<platform>`, as
//! `$OUT_DIR/kernel.rs`: the platform's name, the kernel, and every module by its path under
//! `lib/modules/<release>`. A file that's missing, or a module built for another kernel, fails
//! the build, and the error names the file; that each module dwindle loads is there, a test
//! checks (`sys::modules`).

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Each platform a kernel can be built into dwindle for: its name, and our kernel's release
/// and Amazon's, as their modules' vermagic starts. Its kernel is built to `kernel/out/<name>`.
const PLATFORMS: &[(&str, &str, &str)] = &[("wario", "3.0.35-dwindle", "3.0.35-lab126"), ("rex", "4.1.15-dwindle", "4.1.15-lab126"), ("yoshi", "2.6.31-rt11-dwindle", "2.6.31-rt11-lab126")];

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn main() {
    let build = match git(&["rev-parse", "--short=10", "HEAD"]) {
        Some(commit) if git(&["status", "--porcelain"]).is_some_and(|changes| !changes.is_empty()) => format!("{commit}-dirty"),
        Some(commit) => commit,
        None => "unknown".to_owned(),
    };
    println!("cargo:rustc-env=DWINDLE_BUILD={build}");
    // A commit moves HEAD's ref and the index; a change to the tree is a change to the build.
    // Only the paths that exist: cargo takes a path that isn't as changed, every time. packed-refs
    // comes and goes with git's housekeeping, which changes .git/refs as it does.
    for path in [".git/HEAD", ".git/index", ".git/refs", ".git/packed-refs", "src", "crates", "modules", "Cargo.toml", "Cargo.lock", "build.rs"] {
        if Path::new(path).exists() {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    if std::env::var_os("CARGO_FEATURE_APPS").is_some()
        && let Err(e) = third_party()
    {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
    if std::env::var_os("CARGO_FEATURE_KERNEL").is_some() {
        if let Err(e) = kernel() {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}

/// Writes `$OUT_DIR/third-party.md.gz`: THIRD-PARTY.md, for Settings to show.
fn third_party() -> Result<(), String> {
    use std::io::Write as _;
    println!("cargo:rerun-if-changed=THIRD-PARTY.md");
    let text = fs::read("THIRD-PARTY.md").map_err(|e| format!("THIRD-PARTY.md: {e}. scripts/third-party.sh writes it."))?;
    let dest = Path::new(&std::env::var("OUT_DIR").map_err(|e| e.to_string())?).join("third-party.md.gz");
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    gz.write_all(&text).and_then(|()| gz.finish()).and_then(|bytes| fs::write(&dest, bytes)).map_err(|e| format!("{}: {e}", dest.display()))
}

/// Writes `$OUT_DIR/kernel.rs`.
fn kernel() -> Result<(), String> {
    println!("cargo:rerun-if-env-changed=DWINDLE_PLATFORM");
    println!("cargo:rerun-if-env-changed=DWINDLE_KERNEL_OUT");
    let platform = std::env::var("DWINDLE_PLATFORM").unwrap_or_else(|_| "wario".to_owned());
    let &(platform, ours, amazons) = PLATFORMS.iter().find(|(name, ..)| *name == platform).ok_or_else(|| {
        let names: Vec<&str> = PLATFORMS.iter().map(|(name, ..)| *name).collect();
        format!("DWINDLE_PLATFORM is {platform:?}, and a kernel can be built in for {}", names.join(" or "))
    })?;
    let out = match std::env::var_os("DWINDLE_KERNEL_OUT") {
        Some(dir) => PathBuf::from(dir),
        None => Path::new(&std::env::var("CARGO_MANIFEST_DIR").map_err(|e| e.to_string())?).join("kernel/out").join(platform),
    };
    let id_file = out.join("build-id");
    println!("cargo:rerun-if-changed={}", id_file.display());
    let id = fs::read_to_string(&id_file).map_err(|e| {
        format!(
            "{}: {e}. The kernel feature builds kernel/out/{platform} into dwindle: \
             PLATFORM={platform} modules/build-kernel.sh builds our kernel there, and \
             PLATFORM={platform} modules/build.sh our modules for Amazon's kernel. \
             To build dwindle without our kernel, use --no-default-features --features full.",
            id_file.display()
        )
    })?;
    let id = id.trim();
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{}: {id:?} isn't a build ID", id_file.display()));
    }

    let mut code = String::new();
    let _ = writeln!(code, "// Made by build.rs from {}.", out.display());
    let _ = writeln!(code, "/// The platform the kernel and modules are for, as `DWINDLE_PLATFORM` names it.");
    let _ = writeln!(code, "pub const PLATFORM: &str = {platform:?};");
    let _ = writeln!(code, "/// The kernel build's ID, the last word of its `uname -v`.");
    let _ = writeln!(code, "pub const ID: &str = {id:?};");
    let zimage = out.join("boot/zImage");
    let _ = writeln!(code, "/// Our kernel.");
    let _ = writeln!(code, "pub const ZIMAGE: &[u8] = include_bytes!({:?});", path(&zimage, "modules/build-kernel.sh")?);
    for (list, release, what, script) in [
        ("OURS", ours, "Modules for our kernel", "modules/build-kernel.sh"),
        ("AMAZONS", amazons, "Modules of ours for Amazon's kernel", "modules/build.sh"),
    ] {
        let root = out.join("lib/modules").join(release);
        let mut files = Vec::new();
        walk(&root, &mut files).map_err(|e| format!("{}: {e}. {script} builds the modules there.", root.display()))?;
        files.sort();
        let _ = writeln!(code, "/// {what}, by their path under `lib/modules/{release}`.\npub static {list}: &[(&str, &[u8])] = &[");
        for file in files {
            let image = fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            let vermagic = vermagic(&image).ok_or_else(|| format!("{}: no vermagic", file.display()))?;
            if vermagic.split(' ').next() != Some(release) {
                return Err(format!("{}: its vermagic is {vermagic:?}, not {release}'s", file.display()));
            }
            let name = file.strip_prefix(&root).unwrap().to_string_lossy().into_owned();
            let _ = writeln!(code, "    ({name:?}, include_bytes!({:?})),", path(&file, script)?);
        }
        let _ = writeln!(code, "];");
    }
    let dest = Path::new(&std::env::var("OUT_DIR").map_err(|e| e.to_string())?).join("kernel.rs");
    fs::write(&dest, code).map_err(|e| format!("{}: {e}", dest.display()))
}

/// Every `.ko` under `dir`. A change to any of them, or to `dir`'s entries, runs this again.
fn walk(dir: &Path, files: &mut Vec<PathBuf>) -> std::io::Result<()> {
    println!("cargo:rerun-if-changed={}", dir.display());
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            walk(&path, files)?;
        } else if path.extension().is_some_and(|e| e == "ko") {
            println!("cargo:rerun-if-changed={}", path.display());
            files.push(path);
        }
    }
    Ok(())
}

/// `file`'s path, for `include_bytes!`, if `file` is there. `script` names the script that builds
/// `file`.
fn path(file: &Path, script: &str) -> Result<String, String> {
    println!("cargo:rerun-if-changed={}", file.display());
    if !file.is_file() {
        return Err(format!("{script} builds {}, which is missing.", file.display()));
    }
    Ok(file.to_string_lossy().into_owned())
}

/// The vermagic in a module's `.modinfo`: the kernel the module is built for.
fn vermagic(image: &[u8]) -> Option<String> {
    let key = b"vermagic=";
    let at = image.windows(key.len()).position(|w| w == key)? + key.len();
    let end = image[at..].iter().position(|&b| b == 0)? + at;
    Some(String::from_utf8_lossy(&image[at..end]).into_owned())
}
