//! Which source the binary was built from: the commit, and "-dirty" if the tree had changes
//! that aren't in it, as `DWINDLE_BUILD`. Without git or a repository it's "unknown".

use std::process::Command;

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
}
