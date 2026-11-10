//! Which source the binary was built from: the commit, and "-dirty" if the tree had changes
//! that aren't in it, as `DWINDLE_BUILD`. Without git or a repository it's "unknown".
//!
//! With the `kernel` feature, also our kernel and every module dwindle loads, from what
//! `modules/build-kernel.sh` and `modules/build.sh` left in `kernel/out`, as
//! `$OUT_DIR/kernel.rs`: a constant for each, which the code names, so that a module it needs
//! and the kernel build didn't make doesn't build. Anything missing or for another kernel fails
//! the build, saying what.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Our kernel's release, and Amazon's, as their modules' vermagic starts.
const OURS: &str = "3.0.35-dwindle";
const AMAZONS: &str = "3.0.35-lab126";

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
    // A commit moves HEAD's ref and the index; a change to the tree is a change to what's built.
    for path in [".git/HEAD", ".git/index", ".git/refs", ".git/packed-refs", "src", "crates", "modules", "Cargo.toml", "Cargo.lock", "build.rs"] {
        println!("cargo:rerun-if-changed={path}");
    }
    if std::env::var_os("CARGO_FEATURE_KERNEL").is_some() {
        if let Err(e) = kernel() {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}

/// Writes `$OUT_DIR/kernel.rs`.
fn kernel() -> Result<(), String> {
    println!("cargo:rerun-if-env-changed=DWINDLE_KERNEL_OUT");
    let out = match std::env::var_os("DWINDLE_KERNEL_OUT") {
        Some(dir) => PathBuf::from(dir),
        None => Path::new(&std::env::var("CARGO_MANIFEST_DIR").map_err(|e| e.to_string())?).join("kernel/out"),
    };
    let id_file = out.join("build-id");
    println!("cargo:rerun-if-changed={}", id_file.display());
    let id = fs::read_to_string(&id_file).map_err(|e| {
        format!(
            "{}: {e}. The kernel feature builds our kernel into dwindle: modules/build-kernel.sh and \
             modules/build.sh make it. To build without it, --no-default-features --features full.",
            id_file.display()
        )
    })?;
    let id = id.trim();
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{}: {id:?} isn't a build ID", id_file.display()));
    }

    let mut code = String::new();
    let _ = writeln!(code, "// Made by build.rs from {}.", out.display());
    let _ = writeln!(code, "/// The kernel build's ID, the last word of its `uname -v`.");
    let _ = writeln!(code, "pub const ID: &str = {id:?};");
    let zimage = out.join("boot/zImage");
    let _ = writeln!(code, "/// Our kernel.");
    let _ = writeln!(code, "pub const ZIMAGE: &[u8] = include_bytes!({:?});", path(&zimage)?);
    for (module, release, what) in [
        ("ours", OURS, "Modules for our kernel"),
        ("amazons", AMAZONS, "Modules of ours for Amazon's kernel"),
    ] {
        let root = out.join("lib/modules").join(release);
        let mut files = Vec::new();
        walk(&root, &mut files).map_err(|e| format!("{}: {e}", root.display()))?;
        files.sort();
        let _ = writeln!(code, "/// {what}, by their path under `lib/modules/{release}`.\npub mod {module} {{");
        for file in files {
            let image = fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            let vermagic = vermagic(&image).ok_or_else(|| format!("{}: no vermagic", file.display()))?;
            if vermagic.split(' ').next() != Some(release) {
                return Err(format!("{}: its vermagic is {vermagic:?}, not {release}'s", file.display()));
            }
            let name = file.strip_prefix(&root).unwrap().to_string_lossy().to_uppercase().replace(|c: char| !c.is_ascii_alphanumeric(), "_");
            let _ = writeln!(code, "    pub const {name}: &[u8] = include_bytes!({:?});", path(&file)?);
        }
        let _ = writeln!(code, "}}");
    }
    let dest = Path::new(&std::env::var("OUT_DIR").map_err(|e| e.to_string())?).join("kernel.rs");
    fs::write(&dest, code).map_err(|e| format!("{}: {e}", dest.display()))
}

/// Every `.ko` under `dir`, each to be rebuilt on.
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

fn path(file: &Path) -> Result<String, String> {
    println!("cargo:rerun-if-changed={}", file.display());
    if !file.is_file() {
        return Err(format!("{} is missing: modules/build-kernel.sh makes it", file.display()));
    }
    Ok(file.to_string_lossy().into_owned())
}

/// What a module's `.modinfo` says it's for.
fn vermagic(image: &[u8]) -> Option<String> {
    let key = b"vermagic=";
    let at = image.windows(key.len()).position(|w| w == key)? + key.len();
    let end = image[at..].iter().position(|&b| b == 0)? + at;
    Some(String::from_utf8_lossy(&image[at..end]).into_owned())
}
