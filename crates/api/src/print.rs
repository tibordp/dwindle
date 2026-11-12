//! `dwindle:print`: being a printer, and the printed pages, which are on the store as
//! files anything with access to it can read.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::client::client;
use crate::raster;

pub const NAME: &str = "dwindle:print@0.1";
/// `() -> bool`, at once.
pub const ENABLED: u16 = 0;

/// The folder on the store.
pub const FOLDER: &str = "Printed";
/// The name a job gave itself, in a file of its own.
pub const NAME_FILE: &str = "name.txt";
/// The extension of kept pages.
pub const PAGE_EXTENSION: &str = "page";

/// Whether it's a printer on the network at the moment.
pub fn enabled() -> bool {
    client().call_now(NAME, ENABLED, &()).unwrap_or_else(|e| panic!("whether it's a printer: {e}"))
}

/// The pages of a job in order.
pub fn pages_in(job: &Path) -> Vec<PathBuf> {
    let mut pages: Vec<PathBuf> = fs::read_dir(job).map(|d| d.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == PAGE_EXTENSION)).collect()).unwrap_or_default();
    pages.sort();
    pages
}

/// Every page there is on the store under `root`, oldest job first, and within each from
/// the first page on.
pub fn pages(root: &Path) -> Vec<PathBuf> {
    let mut jobs: Vec<PathBuf> = fs::read_dir(root.join(FOLDER)).map(|d| d.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()).unwrap_or_default();
    jobs.sort();
    jobs.iter().flat_map(|job| pages_in(job)).collect()
}

/// The name a page's job gave itself and when that was, in Unix seconds, as far as there's
/// any telling.
pub fn job_of(page: &Path) -> (Option<String>, Option<i64>) {
    let Some(job) = page.parent() else { return (None, None) };
    let name = fs::read_to_string(job.join(NAME_FILE)).ok().map(|n| n.trim().chars().take(255).collect());
    let when = job.file_name().and_then(|n| n.to_str()).and_then(|n| n.split('-').next()).and_then(|t| t.parse().ok());
    (name, when)
}

/// A page's size and pixels. Files on the store can be anything by the time they're read.
pub fn read_page(path: &Path) -> io::Result<(u32, u32, Vec<u8>)> {
    raster::read_kept(&fs::read(path)?)
}
