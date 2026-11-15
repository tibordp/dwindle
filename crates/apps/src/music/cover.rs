//! An album's cover, for the page of what's playing: the picture in a track's tags, the front
//! cover if they say which that is, or else a picture beside the track called `cover`,
//! `folder` or `front`, as rippers and other players leave them.

use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use dwindle_ui::image;
use dwindle_ui::surface::Surface;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, MetadataRevision, StandardVisualKey, Visual};
use symphonia::core::probe::Hint;

/// Names a picture of the cover has beside the tracks, without its extension.
const NAMES: &[&str] = &["cover", "folder", "front"];
const EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp"];

/// The cover of the track at `file`, `size` pixels at most either way, in the panel's greys.
pub fn cover(file: &Path, size: i32) -> Option<Arc<Surface>> {
    let bytes = in_tags(file).or_else(|| beside(file))?;
    let size = size.max(1) as u32;
    match image::decode(&bytes, None, (size, size)) {
        Ok(surface) => Some(Arc::new(surface)),
        Err(e) => {
            eprintln!("the cover of {}: {e:?}", file.display());
            None
        }
    }
}

fn in_tags(file: &Path) -> Option<Vec<u8>> {
    let source = MediaSourceStream::new(Box::new(File::open(file).ok()?), Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = file.extension().and_then(|e| e.to_str()) {
        hint.with_extension(extension);
    }
    let mut probed = symphonia::default::get_probe().format(&hint, source, &FormatOptions::default(), &MetadataOptions::default()).ok()?;
    let mut visuals: Vec<Visual> = Vec::new();
    let mut take = |revision: &MetadataRevision| visuals.extend(revision.visuals().iter().cloned());
    if let Some(revision) = probed.metadata.get().as_ref().and_then(|m| m.current()) {
        take(revision);
    }
    if let Some(revision) = probed.format.metadata().current() {
        take(revision);
    }
    let front = visuals.iter().position(|v| v.usage == Some(StandardVisualKey::FrontCover)).unwrap_or(0);
    (!visuals.is_empty()).then(|| visuals.swap_remove(front).data.into_vec())
}

fn beside(file: &Path) -> Option<Vec<u8>> {
    let folder = file.parent()?;
    let entries = std::fs::read_dir(folder).ok()?;
    let mut found: Vec<(usize, std::path::PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let stem = path.file_stem()?.to_str()?.to_lowercase();
            let extension = path.extension()?.to_str()?.to_lowercase();
            let rank = NAMES.iter().position(|n| *n == stem)?;
            EXTENSIONS.contains(&extension.as_str()).then_some((rank, path))
        })
        .collect();
    found.sort();
    std::fs::read(&found.first()?.1).ok()
}
