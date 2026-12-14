//! The panel's waveform, from where Amazon keeps it ([`crate::board::WaveformArea`]): on the
//! Paperwhite 3 and the Kindle 4 a FAT32 filesystem with no partition of its own, in the raw area
//! before p1, on the Kindle basic 10th generation a FAT12 partition. Amazon's initramfs mounts it
//! at `/mnt/wfm` and feeds the waveform to the panel driver at every boot. Our kernel has no
//! initramfs, so after a kexec the driver asks for the waveform as firmware, and this module
//! answers. The Kindle 4 keeps it as `waveform_to_use.gz`, the others as
//! `waveform_to_use/<name>.wrf.gz`.
//!
//! Each panel has its own: two Paperwhites of the same model have had different ones. So the
//! waveform is read from the device each time, never copied anywhere. The area is only ever
//! opened read-only, as it may never be written: without its waveform the panel shows nothing.
//!
//! The filesystem is read here rather than mounted. At 4 MiB at most, read once a boot, reading the
//! filesystem ourselves takes no loop device, no mount point and none of the kernel's FAT code.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

const FOLDER: &str = "waveform_to_use";
const SUFFIX: &str = ".wrf.gz";
/// The Kindle 4's, at the top of the filesystem.
const KINDLE_4S: &str = "waveform_to_use.gz";

/// The waveform's name, and its contents.
pub fn read() -> io::Result<(String, Vec<u8>)> {
    let Some(crate::board::WaveformArea { device, start, end }) = crate::board::get().waveform else {
        return Err(io::Error::new(io::ErrorKind::NotFound, "this board's panel driver reads its waveform itself"));
    };
    let mut area = vec![0; (end - start) as usize];
    File::open(device)?.read_exact_at(&mut area, start)?;
    find(&area).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{device} at {start:#x}: {e}")))
}

/// `waveform_to_use.gz` in `area`, a FAT filesystem, or else the first `waveform_to_use/*.wrf.gz`
/// by name. There's only ever been one.
fn find(area: &[u8]) -> Result<(String, Vec<u8>), String> {
    let fat = Fat::open(area)?;
    let root = fat.root_entries()?;
    if let Some(file) = root.iter().find(|e| !e.folder && e.name.eq_ignore_ascii_case(KINDLE_4S)) {
        return Ok((file.name.clone(), fat.file(file)?));
    }
    let folder = root.iter().find(|e| e.folder && e.name.eq_ignore_ascii_case(FOLDER)).ok_or(format!("no {FOLDER} folder"))?;
    let mut files: Vec<Entry> =
        fat.entries(folder.cluster)?.into_iter().filter(|e| !e.folder && e.name.to_ascii_lowercase().ends_with(SUFFIX)).collect();
    files.sort_by(|a, b| a.name.cmp(&b.name));
    let file = files.into_iter().next().ok_or(format!("no {FOLDER}/*{SUFFIX}"))?;
    let contents = fat.file(&file)?;
    Ok((file.name, contents))
}

/// The sizes of FAT there are, by the width of an entry in the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Fat12,
    Fat16,
    Fat32,
}

/// Where the root directory is: a chain of clusters on FAT32, a fixed area before the data on
/// the others.
enum Root {
    Chain(u32),
    Fixed { at: usize, len: usize },
}

struct Fat<'a> {
    area: &'a [u8],
    kind: Kind,
    table: &'a [u8],
    /// Where cluster 2, the first, starts.
    data: usize,
    cluster: usize,
    /// How many clusters there are; they're numbered from 2.
    clusters: u32,
    root: Root,
}

struct Entry {
    name: String,
    folder: bool,
    cluster: u32,
    size: u32,
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

impl<'a> Fat<'a> {
    fn open(area: &'a [u8]) -> Result<Fat<'a>, String> {
        let boot = area.get(..512).ok_or("too short for a boot sector")?;
        if boot[510..] != [0x55, 0xaa] {
            return Err("no boot sector signature".into());
        }
        let sector = u16_at(boot, 11) as usize;
        let per_cluster = boot[13] as usize;
        let reserved = u16_at(boot, 14) as usize;
        let fats = boot[16] as usize;
        let (total16, total32) = (u16_at(boot, 19) as usize, u32_at(boot, 32) as usize);
        // FAT32 has no fixed root directory and no 16-bit FAT size; the others have both.
        let (root_entries, fat16_sectors) = (u16_at(boot, 17) as usize, u16_at(boot, 22) as usize);
        let fat32 = root_entries == 0 && fat16_sectors == 0;
        if !fat32 && (root_entries == 0 || fat16_sectors == 0) {
            return Err("neither FAT32 nor FAT12 or 16".into());
        }
        let fat_sectors = if fat32 { u32_at(boot, 36) as usize } else { fat16_sectors };
        if !(512..=4096).contains(&sector) || !sector.is_power_of_two() || !per_cluster.is_power_of_two() || fats == 0 {
            return Err(format!("{sector}-byte sectors, {per_cluster} a cluster and {fats} FATs make no sense"));
        }
        let size = (if total16 != 0 { total16 } else { total32 }) * sector;
        let table_start = reserved * sector;
        let table_len = fat_sectors * sector;
        let root_at = table_start + fats * table_len;
        let root_len = (root_entries * 32).div_ceil(sector) * sector;
        let data = root_at + root_len;
        let cluster = per_cluster * sector;
        if size > area.len() || data >= size {
            return Err(format!("a filesystem of {size} bytes, its data from {data}, in {} bytes", area.len()));
        }
        // By the number of clusters, as that's all that tells FAT12 from FAT16.
        let in_data = (size - data) / cluster;
        let kind = match () {
            _ if fat32 => Kind::Fat32,
            _ if in_data < 4085 => Kind::Fat12,
            _ => Kind::Fat16,
        };
        // Only as many clusters as both the data area and the FAT have room for.
        let in_table = match kind {
            Kind::Fat12 => table_len * 2 / 3,
            Kind::Fat16 => table_len / 2,
            Kind::Fat32 => table_len / 4,
        };
        let clusters = in_data.min(in_table.saturating_sub(2)) as u32;
        let root = if fat32 { Root::Chain(u32_at(boot, 44)) } else { Root::Fixed { at: root_at, len: root_len } };
        Ok(Fat { area, kind, table: &area[table_start..table_start + table_len], data, cluster, clusters, root })
    }

    /// The entry for `cluster` in the table, and whether it ends a chain.
    fn next(&self, cluster: u32) -> (u32, bool) {
        let at = cluster as usize;
        match self.kind {
            Kind::Fat12 => {
                let pair = u16_at(self.table, at * 3 / 2);
                let next = u32::from(if at % 2 == 0 { pair & 0x0fff } else { pair >> 4 });
                (next, next >= 0x0ff8)
            }
            Kind::Fat16 => {
                let next = u32::from(u16_at(self.table, at * 2));
                (next, next >= 0xfff8)
            }
            Kind::Fat32 => {
                let next = u32_at(self.table, at * 4) & 0x0fff_ffff;
                (next, next >= 0x0fff_fff8)
            }
        }
    }

    fn root_entries(&self) -> Result<Vec<Entry>, String> {
        match self.root {
            Root::Chain(first) => self.entries(first),
            Root::Fixed { at, len } => Ok(Self::parse_entries(&self.area[at..at + len])),
        }
    }

    fn valid(&self, cluster: u32) -> bool {
        (2..self.clusters + 2).contains(&cluster)
    }

    /// The clusters of the chain from `first`, in order. A chain that goes round, or out of
    /// the filesystem, is an error rather than an endless loop.
    fn chain(&self, first: u32) -> Result<Vec<u32>, String> {
        let mut chain = Vec::new();
        let mut at = first;
        loop {
            if !self.valid(at) {
                return Err(format!("cluster {at} isn't in the filesystem"));
            }
            if chain.len() as u32 >= self.clusters {
                return Err(format!("the chain from cluster {first} goes round"));
            }
            chain.push(at);
            let (next, last) = self.next(at);
            if last {
                return Ok(chain);
            }
            at = next;
        }
    }

    fn clusters_of(&self, first: u32) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        for c in self.chain(first)? {
            let at = self.data + (c as usize - 2) * self.cluster;
            out.extend_from_slice(&self.area[at..at + self.cluster]);
        }
        Ok(out)
    }

    fn file(&self, entry: &Entry) -> Result<Vec<u8>, String> {
        if entry.size == 0 {
            return Ok(Vec::new());
        }
        let mut contents = self.clusters_of(entry.cluster)?;
        if contents.len() < entry.size as usize {
            return Err(format!("{} is {} bytes, but its clusters hold {}", entry.name, entry.size, contents.len()));
        }
        contents.truncate(entry.size as usize);
        Ok(contents)
    }

    /// A directory's entries, with long names where they're there and belong to the entry.
    fn entries(&self, first: u32) -> Result<Vec<Entry>, String> {
        Ok(Self::parse_entries(&self.clusters_of(first)?))
    }

    fn parse_entries(raw: &[u8]) -> Vec<Entry> {
        let mut entries = Vec::new();
        let mut long: Vec<u16> = Vec::new();
        let mut long_sum = None;
        for e in raw.chunks_exact(32) {
            match e[0] {
                0 => break,
                0xe5 => {
                    long.clear();
                    long_sum = None;
                    continue;
                }
                _ => {}
            }
            let attributes = e[11];
            if attributes & 0x3f == 0x0f {
                // A long name's entries come in reverse order: the last piece first, marked 0x40.
                if e[0] & 0x40 != 0 {
                    long.clear();
                    long_sum = Some(e[13]);
                }
                let piece: Vec<u16> = [1..11, 14..26, 28..32].into_iter().flat_map(|r| e[r].chunks_exact(2).map(|c| u16_at(c, 0))).collect();
                long.splice(0..0, piece);
                continue;
            }
            let short = &e[..11];
            let sum = short.iter().fold(0u8, |sum, &b| sum.rotate_right(1).wrapping_add(b));
            let name = if !long.is_empty() && long_sum == Some(sum) {
                let end = long.iter().position(|&c| c == 0).unwrap_or(long.len());
                char::decode_utf16(long[..end].iter().copied()).map(|c| c.unwrap_or('\u{fffd}')).collect()
            } else {
                let base = String::from_utf8_lossy(&short[..8]).trim_end().to_owned();
                let ext = String::from_utf8_lossy(&short[8..]).trim_end().to_owned();
                if ext.is_empty() { base } else { format!("{base}.{ext}") }
            };
            long.clear();
            long_sum = None;
            // The volume's label, and `.` and `..`.
            if attributes & 0x08 != 0 || name == "." || name == ".." {
                continue;
            }
            let cluster = (u32::from(u16_at(e, 20)) << 16) | u32::from(u16_at(e, 26));
            entries.push(Entry { name, folder: attributes & 0x10 != 0, cluster, size: u32_at(e, 28) });
        }
        entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECTOR: usize = 1024;
    const CLUSTER: usize = 16 * SECTOR;

    /// A FAT32 filesystem laid out as the Kindle's is: 1 KiB sectors, 16 to a cluster, 32
    /// reserved, two one-sector FATs.
    struct Image {
        bytes: Vec<u8>,
    }

    impl Image {
        fn new() -> Image {
            let mut bytes = vec![0; 3836 * SECTOR];
            let b = &mut bytes[..512];
            b[..3].copy_from_slice(&[0xeb, 0x58, 0x90]);
            b[3..11].copy_from_slice(b"mkdosfs\0");
            b[11..13].copy_from_slice(&(SECTOR as u16).to_le_bytes());
            b[13] = 16;
            b[14..16].copy_from_slice(&32u16.to_le_bytes());
            b[16] = 2;
            b[19..21].copy_from_slice(&3836u16.to_le_bytes());
            b[36..40].copy_from_slice(&1u32.to_le_bytes());
            b[44..48].copy_from_slice(&2u32.to_le_bytes());
            b[0x52..0x5a].copy_from_slice(b"FAT32   ");
            b[510] = 0x55;
            b[511] = 0xaa;
            let mut image = Image { bytes };
            image.link(&[2]);
            image
        }

        fn link(&mut self, chain: &[u32]) {
            for (i, &c) in chain.iter().enumerate() {
                let next = chain.get(i + 1).copied().unwrap_or(0x0fff_ffff);
                let at = 32 * SECTOR + c as usize * 4;
                self.bytes[at..at + 4].copy_from_slice(&next.to_le_bytes());
            }
        }

        fn cluster(&mut self, c: u32) -> &mut [u8] {
            let at = 34 * SECTOR + (c as usize - 2) * CLUSTER;
            &mut self.bytes[at..at + CLUSTER]
        }

        /// Writes the entries for `name` at `slot` in directory cluster `dir`, a long name
        /// first when it isn't 8.3, and returns the next free slot.
        fn entry(&mut self, dir: u32, slot: usize, name: &str, short: &[u8; 11], folder: bool, first: u32, size: u32) -> usize {
            let sum = short.iter().fold(0u8, |sum, &b| sum.rotate_right(1).wrapping_add(b));
            let mut units: Vec<u16> = name.encode_utf16().collect();
            units.push(0);
            while units.len() % 13 != 0 {
                units.push(0xffff);
            }
            // `.` and `..` have none.
            let pieces: Vec<&[u16]> = if name.starts_with('.') { Vec::new() } else { units.chunks(13).collect() };
            let mut slot = slot;
            for (n, piece) in pieces.iter().enumerate().rev() {
                let e = &mut self.cluster(dir)[slot * 32..slot * 32 + 32];
                e[0] = (n as u8 + 1) | if n == pieces.len() - 1 { 0x40 } else { 0 };
                e[11] = 0x0f;
                e[13] = sum;
                let at = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
                for (&a, &u) in at.iter().zip(piece.iter()) {
                    e[a..a + 2].copy_from_slice(&u.to_le_bytes());
                }
                slot += 1;
            }
            let e = &mut self.cluster(dir)[slot * 32..slot * 32 + 32];
            e[..11].copy_from_slice(short);
            e[11] = if folder { 0x10 } else { 0x20 };
            e[20..22].copy_from_slice(&((first >> 16) as u16).to_le_bytes());
            e[26..28].copy_from_slice(&(first as u16).to_le_bytes());
            e[28..32].copy_from_slice(&size.to_le_bytes());
            slot + 1
        }

        /// A file at `chain`, its clusters filled with `contents` in order.
        fn put(&mut self, chain: &[u32], contents: &[u8]) {
            self.link(chain);
            for (&c, piece) in chain.iter().zip(contents.chunks(CLUSTER)) {
                self.cluster(c)[..piece.len()].copy_from_slice(piece);
            }
        }

        /// The Kindle's layout: `images` beside `waveform_to_use`, which holds `files`.
        fn kindle(files: &[(&str, &[u8; 11], &[u32], &[u8])]) -> Image {
            let mut image = Image::new();
            let slot = image.entry(2, 0, "waveform_to_use", b"WAVEFO~1   ", true, 3, 0);
            image.entry(2, slot, "images", b"IMAGES     ", true, 11, 0);
            image.link(&[3]);
            image.link(&[11]);
            let mut slot = image.entry(3, 0, ".", b".          ", true, 3, 0);
            slot = image.entry(3, slot, "..", b"..         ", true, 0, 0);
            for &(name, short, chain, contents) in files {
                slot = image.entry(3, slot, name, short, false, chain[0], contents.len() as u32);
                if !contents.is_empty() {
                    image.put(chain, contents);
                }
            }
            image
        }
    }

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 7 % 251) as u8).collect()
    }

    #[test]
    fn the_waveform_is_found_by_its_long_name() {
        let contents = pattern(112_121);
        let image = Image::kindle(&[("320_R111_AE5021_ED060KD1C2_TC.wrf.gz", b"320_R1~1GZ ", &[4, 5, 6, 7, 8, 9, 10], &contents)]);
        let (name, found) = find(&image.bytes).unwrap();
        assert_eq!(name, "320_R111_AE5021_ED060KD1C2_TC.wrf.gz");
        assert!(found == contents);
    }

    #[test]
    fn a_file_in_clusters_out_of_order_is_read_in_its_chain_order() {
        let contents = pattern(3 * CLUSTER - 5);
        let image = Image::kindle(&[("a.wrf.gz", b"A       GZ ", &[9, 4, 20], &contents)]);
        assert!(find(&image.bytes).unwrap().1 == contents);
    }

    #[test]
    fn the_kindle_4s_is_found_at_the_top() {
        let contents = pattern(62_197);
        let mut image = Image::new();
        let slot = image.entry(2, 0, "images", b"IMAGES     ", true, 3, 0);
        image.link(&[3]);
        image.entry(2, slot, "waveform_to_use.gz", b"WAVEFO~1GZ ", false, 4, contents.len() as u32);
        image.put(&[4, 5, 6, 7], &contents);
        assert_eq!(find(&image.bytes).unwrap(), ("waveform_to_use.gz".to_owned(), contents));
    }

    #[test]
    fn of_two_the_first_by_name_is_taken() {
        let image = Image::kindle(&[("b.wrf.gz", b"B       GZ ", &[4], b"bbb"), ("a.wrf.gz", b"A       GZ ", &[5], b"aaa")]);
        assert_eq!(find(&image.bytes).unwrap(), ("a.wrf.gz".to_owned(), b"aaa".to_vec()));
    }

    #[test]
    fn a_long_name_that_isnt_the_entrys_is_not_taken_for_it() {
        // A long name left from a file since renamed by something unaware of them.
        let mut image = Image::kindle(&[("x.wrf.gz", b"X       GZ ", &[4], b"xxx")]);
        image.cluster(3)[3 * 32..3 * 32 + 11].copy_from_slice(b"X       TXT");
        assert_eq!(find(&image.bytes).unwrap_err(), "no waveform_to_use/*.wrf.gz");
    }

    #[test]
    fn a_chain_that_goes_round_is_an_error() {
        let mut image = Image::kindle(&[("a.wrf.gz", b"A       GZ ", &[4, 5], &pattern(2 * CLUSTER))]);
        let at = 32 * SECTOR + 5 * 4;
        image.bytes[at..at + 4].copy_from_slice(&4u32.to_le_bytes());
        assert!(find(&image.bytes).unwrap_err().contains("goes round"));
    }

    #[test]
    fn a_file_longer_than_its_clusters_is_an_error() {
        let mut image = Image::kindle(&[("a.wrf.gz", b"A       GZ ", &[4], b"aaa")]);
        // The file's size, in the entry after `.`, `..` and the file's long name.
        image.cluster(3)[3 * 32 + 28..3 * 32 + 32].copy_from_slice(&(CLUSTER as u32 + 1).to_le_bytes());
        assert!(find(&image.bytes).unwrap_err().contains("its clusters hold"));
    }

    #[test]
    fn a_cluster_outside_the_filesystem_is_an_error() {
        let mut image = Image::kindle(&[("a.wrf.gz", b"A       GZ ", &[100_000], b"")]);
        image.cluster(3)[3 * 32 + 28..3 * 32 + 32].copy_from_slice(&1u32.to_le_bytes());
        assert!(find(&image.bytes).unwrap_err().contains("isn't in the filesystem"));
    }

    #[test]
    fn a_filesystem_that_isnt_fat_is_an_error() {
        assert!(find(&[0; 100]).is_err());
        assert!(find(&vec![0; 4 * 1024 * 1024]).unwrap_err().contains("signature"));
        // A fixed root directory, and no 16-bit FAT size to go with it.
        let mut image = Image::kindle(&[]);
        image.bytes[17] = 1;
        assert_eq!(find(&image.bytes).unwrap_err(), "neither FAT32 nor FAT12 or 16");
    }

    #[test]
    fn with_no_waveform_it_says_so() {
        assert_eq!(find(&Image::kindle(&[]).bytes).unwrap_err(), "no waveform_to_use/*.wrf.gz");
        assert_eq!(find(&Image::new().bytes).unwrap_err(), "no waveform_to_use folder");
    }

    /// Each device's own, from the backups in `backup_full`, which aren't in the repository:
    /// `scripts/test.sh waveform -- --ignored`.
    #[test]
    #[ignore = "needs the device backups in backup_full"]
    fn each_backup_has_its_own_panels_waveform() {
        // The Kindle basic 10th generation's is a FAT12 partition, p2, at sector 34816.
        let paperwhite = crate::board::wario::MUSCAT.waveform.as_ref().unwrap();
        for (image, offset, len, expected, size) in [
            ("mmcblk0.img", paperwhite.start, paperwhite.end - paperwhite.start, "320_R111_AE5021_ED060KD1C2_TC.wrf.gz", 112_121),
            ("dwindle.img", paperwhite.start, paperwhite.end - paperwhite.start, "320_R171_AE4741_ED060KD1C3_TC.wrf.gz", 111_142),
            ("kt4/mmcblk1.img", 34_816 * 512, crate::board::rex::JAEGER.waveform.as_ref().unwrap().end, "320_R275_AE1161_ED060SH2U1_TC.wrf.gz", 45_085),
        ] {
            let path = format!("{}/backup_full/{image}", env!("CARGO_MANIFEST_DIR"));
            let mut area = vec![0; len as usize];
            File::open(&path).unwrap().read_exact_at(&mut area, offset).unwrap();
            let (name, contents) = find(&area).unwrap();
            assert_eq!((name.as_str(), contents.len()), (expected, size), "{image}");
            assert_eq!(contents[..2], [0x1f, 0x8b], "{image}: not gzip");
        }
    }
}
