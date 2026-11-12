//! A file from the initramfs in an Android boot image, as the Kindle basic 10th generation's
//! kernel partition holds: read in place and never written, for Amazon's panel driver, which
//! their source can't build and which nothing else on the device has a copy of.
//!
//! The boot image is a header in its first page, then the kernel, then the ramdisk, each
//! padded to the page. The ramdisk here is an uncompressed newc cpio archive.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

const MAGIC: &[u8; 8] = b"ANDROID!";
/// A ramdisk bigger than this isn't one.
const MOST_RAMDISK: u32 = 64 << 20;

/// The ramdisk of the boot image at the start of `device`.
pub fn ramdisk(device: &str) -> io::Result<Vec<u8>> {
    let file = File::open(device)?;
    let mut header = [0u8; 48];
    file.read_exact_at(&mut header, 0)?;
    let (offset, size) = locate(&header).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{device}: {e}")))?;
    let mut ramdisk = vec![0; size as usize];
    file.read_exact_at(&mut ramdisk, offset)?;
    Ok(ramdisk)
}

/// Where the ramdisk is, from the boot image's header: its offset and size.
fn locate(header: &[u8]) -> Result<(u64, u32), String> {
    if header.get(..8) != Some(&MAGIC[..]) {
        return Err("not an Android boot image".into());
    }
    let word = |at: usize| u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
    let (kernel, ramdisk, page) = (word(8), word(16), word(36));
    if !page.is_power_of_two() || !(2048..=65536).contains(&page) || ramdisk == 0 || ramdisk > MOST_RAMDISK {
        return Err(format!("a {page}-byte page and a {ramdisk}-byte ramdisk make no sense"));
    }
    let pages = |bytes: u32| u64::from(bytes.div_ceil(page)) * u64::from(page);
    Ok((u64::from(page) + pages(kernel), ramdisk))
}

/// The contents of `name` in the newc cpio `archive`, following a symbolic link if it is one.
pub fn file<'a>(archive: &'a [u8], name: &str) -> Option<&'a [u8]> {
    let mut name = name.trim_start_matches('/').to_owned();
    // A link to a link to a link is as far as it goes.
    for _ in 0..4 {
        let (mode, data) = entries(archive).find(|(n, _, _)| *n == name).map(|(_, mode, data)| (mode, data))?;
        if mode & 0o170000 != 0o120000 {
            return Some(data);
        }
        let target = std::str::from_utf8(data).ok()?;
        name = match target.strip_prefix('/') {
            Some(absolute) => absolute.to_owned(),
            None => match name.rsplit_once('/') {
                Some((dir, _)) => format!("{dir}/{target}"),
                None => target.to_owned(),
            },
        };
    }
    None
}

/// The archive's entries, as name, mode and contents, until its trailer or anything that
/// doesn't read.
fn entries(archive: &[u8]) -> impl Iterator<Item = (&str, u32, &[u8])> {
    let mut at = 0usize;
    std::iter::from_fn(move || {
        let header = archive.get(at..at + 110)?;
        if &header[..6] != b"070701" {
            return None;
        }
        let field = |i: usize| std::str::from_utf8(&header[6 + i * 8..14 + i * 8]).ok().and_then(|s| u32::from_str_radix(s, 16).ok());
        let (mode, size, name_size) = (field(1)?, field(6)? as usize, field(11)? as usize);
        let name_at = at + 110;
        let name = archive.get(name_at..name_at + name_size.checked_sub(1)?)?;
        let name = std::str::from_utf8(name).ok()?;
        let data_at = (name_at + name_size).next_multiple_of(4);
        let data = archive.get(data_at..data_at + size)?;
        at = (data_at + size).next_multiple_of(4);
        (name != "TRAILER!!!").then_some((name, mode, data))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One newc entry.
    fn entry(out: &mut Vec<u8>, name: &str, mode: u32, data: &[u8]) {
        let fields = [0, mode, 0, 0, 1, 0, data.len() as u32, 0, 0, 0, 0, name.len() as u32 + 1, 0];
        out.extend_from_slice(b"070701");
        for f in fields {
            out.extend_from_slice(format!("{f:08X}").as_bytes());
        }
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        out.resize(out.len().next_multiple_of(4), 0);
        out.extend_from_slice(data);
        out.resize(out.len().next_multiple_of(4), 0);
    }

    fn archive() -> Vec<u8> {
        let mut out = Vec::new();
        entry(&mut out, "lib", 0o040755, b"");
        entry(&mut out, "lib/modules/4.1/panel.ko", 0o100644, b"\x7fELF the module");
        entry(&mut out, "lib/modules/panel.ko", 0o120777, b"4.1/panel.ko");
        entry(&mut out, "init", 0o100755, b"#!/bin/sh");
        entry(&mut out, "TRAILER!!!", 0, b"");
        out
    }

    #[test]
    fn a_file_is_found_by_its_name_and_a_link_is_followed() {
        let archive = archive();
        assert_eq!(file(&archive, "/lib/modules/4.1/panel.ko"), Some(&b"\x7fELF the module"[..]));
        assert_eq!(file(&archive, "lib/modules/panel.ko"), Some(&b"\x7fELF the module"[..]));
        assert_eq!(file(&archive, "init"), Some(&b"#!/bin/sh"[..]));
        assert_eq!(file(&archive, "nothing"), None);
        assert_eq!(file(&archive[..200], "init"), None, "a cut-off archive just ends");
    }

    #[test]
    fn the_ramdisk_comes_after_the_header_and_the_kernel_each_a_page_or_more() {
        let mut header = [0u8; 48];
        header[..8].copy_from_slice(MAGIC);
        header[8..12].copy_from_slice(&0x66_f8e8u32.to_le_bytes());
        header[16..20].copy_from_slice(&0x64_3600u32.to_le_bytes());
        header[36..40].copy_from_slice(&2048u32.to_le_bytes());
        assert_eq!(locate(&header), Ok((2048 + 0x67_0000, 0x64_3600)));
        assert!(locate(&[0; 48]).is_err());
    }

    /// From the Kindle basic 10th generation's backup, which isn't in the repository:
    /// `scripts/test.sh bootimage -- --ignored`.
    #[test]
    #[ignore = "needs the device backup in backup_full"]
    fn the_kindle_10s_panel_driver_is_in_its_boot_image() {
        let path = format!("{}/backup_full/kt4/mmcblk1.img", env!("CARGO_MANIFEST_DIR"));
        let image = File::open(&path).unwrap();
        // p1 starts at sector 2048.
        let mut header = [0u8; 48];
        image.read_exact_at(&mut header, 2048 * 512).unwrap();
        let (offset, size) = locate(&header).unwrap();
        let mut ramdisk = vec![0; size as usize];
        image.read_exact_at(&mut ramdisk, 2048 * 512 + offset).unwrap();
        let module = file(&ramdisk, "lib/modules/mxc_epdc_v2_fb.ko").unwrap();
        assert_eq!(&module[..4], b"\x7fELF");
        let vermagic = b"vermagic=4.1.15-lab126 SMP preempt mod_unload modversions ARMv7 p2v8";
        assert!(module.windows(vermagic.len()).any(|w| w == vermagic));
    }
}
