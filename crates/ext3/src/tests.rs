use std::path::{Path, PathBuf};
use std::io::Write as _;
use std::process::Command;

use super::*;

const MIB: u64 = 1 << 20;

fn options() -> Options {
    Options { label: "test".into(), uuid: *b"dwindle-ext3-uid", hash_seed: *b"dwindle-ext3-sed", time: 1_800_000_000, journal_sequence: 0x5eed_0001 }
}

fn temp(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("dwindle-ext3-{}-{name}", std::process::id()))
}

/// Where `tool` is, if it's installed: it is in the Docker image the tests run in, not on a Mac.
fn tool(tool: &str) -> Option<PathBuf> {
    ["/sbin", "/usr/sbin", "/bin", "/usr/bin"].iter().map(|dir| Path::new(dir).join(tool)).find(|p| p.exists())
}

fn make(name: &str, bytes: u64) -> PathBuf {
    let path = temp(name);
    let _ = std::fs::remove_file(&path);
    let mut file = std::fs::File::create_new(&path).unwrap();
    Layout::new(bytes, &options()).unwrap().write_sparse(&mut file).unwrap();
    path
}

fn run(tool: &Path, args: &[&str], image: &Path) -> (bool, String) {
    let out = Command::new(tool).args(args).arg(image).output().unwrap();
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

#[test]
fn it_refuses_what_it_cant_make() {
    assert_eq!(Layout::new(SMALLEST - 1, &options()).err(), Some(Error::TooSmall));
    assert_eq!(Layout::new(1 << 45, &options()).err(), Some(Error::TooBig));
    let long = Options { label: "seventeen-letters".into(), ..options() };
    assert_eq!(Layout::new(SMALLEST, &long).err(), Some(Error::LabelTooLong));
}

#[test]
fn groups_get_copies_of_the_superblock_sparsely() {
    let with: Vec<u32> = (0..60).filter(|g| Geometry::has_super(*g)).collect();
    assert_eq!(with, [0, 1, 3, 5, 7, 9, 25, 27, 49]);
}

#[test]
fn a_last_group_too_small_to_hold_its_own_tables_is_left_out() {
    // 32768 blocks and 20 more: the 20 can't hold a group's bitmaps, table and anything else.
    let g = Geometry::new((32768 + 20) * BLOCK as u64).unwrap();
    assert_eq!((g.blocks, g.groups), (32768, 1));
    let g = Geometry::new((32768 + 2000) * BLOCK as u64).unwrap();
    assert_eq!((g.blocks, g.groups), (32768 + 2000, 2));
}

#[test]
fn the_journal_is_sized_as_mke2fs_sizes_it() {
    let journal = |bytes| Geometry::new(bytes).unwrap().journal_blocks();
    assert_eq!(journal(16 * MIB), 1024);
    assert_eq!(journal(512 * MIB), 4096);
    assert_eq!(journal(1536 * MIB), 8192);
    assert_eq!(journal(3 * 1024 * MIB), 16384);
    assert_eq!(journal(8 * 1024 * MIB), 32768);
}

#[test]
fn writing_every_block_and_writing_sparsely_make_the_same_image() {
    let sparse = make("same", 20 * MIB);
    let mut full = Vec::new();
    let mut said = Vec::new();
    Layout::new(20 * MIB, &options()).unwrap().write(&mut full, |done| said.push(done)).unwrap();
    assert!(std::fs::read(&sparse).unwrap() == full);
    assert_eq!(said, [4 * MIB, 8 * MIB, 12 * MIB, 16 * MIB, 20 * MIB]);
    std::fs::remove_file(sparse).unwrap();
}

/// e2fsck, made to look at everything and to change nothing, finds nothing wrong, at sizes
/// with one group, with copies in 1, 3, 5, 7 and 9, and with the journal needing double
/// indirection.
#[test]
fn e2fsck_finds_nothing_wrong() {
    let Some(e2fsck) = tool("e2fsck") else {
        eprintln!("no e2fsck here; scripts/test.sh has it");
        return;
    };
    for (name, bytes) in [("small", 16 * MIB), ("odd", 100 * MIB + 12345), ("groups", 1300 * MIB), ("big", 5 * 1024 * MIB)] {
        let image = make(name, bytes);
        let (ok, out) = run(&e2fsck, &["-fn"], &image);
        assert!(ok, "{name}: {out}");
        std::fs::remove_file(image).unwrap();
    }
}

/// Fills a new file of `bytes` with what xorshift makes of `seed`.
fn junk(name: &str, bytes: u64, seed: u64) -> PathBuf {
    let path = temp(name);
    let _ = std::fs::remove_file(&path);
    let mut out = std::io::BufWriter::new(std::fs::File::create_new(&path).unwrap());
    let mut x = seed | 1;
    for _ in 0..bytes.div_ceil(8) {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.write_all(&x.to_le_bytes()).unwrap();
    }
    out.into_inner().unwrap().set_len(bytes).unwrap();
    path
}

/// Over random bytes, and over another image with its own journal, which is what FAT gives
/// back when a chroot's image is removed and another made the same size: e2fsck finds
/// nothing wrong, and the journal starts where it's told.
#[test]
fn writing_over_what_was_there_makes_an_image_e2fsck_finds_nothing_wrong_with() {
    let (Some(e2fsck), Some(dumpe2fs)) = (tool("e2fsck"), tool("dumpe2fs")) else {
        eprintln!("no e2fsck here; scripts/test.sh has it");
        return;
    };
    for (name, bytes) in [("over-small", 16 * MIB), ("over-odd", 100 * MIB + 12345), ("over-groups", 1300 * MIB)] {
        let image = junk(name, Layout::new(bytes, &options()).unwrap().bytes(), bytes);
        let file = std::fs::OpenOptions::new().write(true).open(&image).unwrap();
        let mut said = Vec::new();
        Layout::new(bytes, &options()).unwrap().write_over(&file, |done, total| said.push((done, total))).unwrap();
        let (ok, out) = run(&e2fsck, &["-fn"], &image);
        assert!(ok, "{name}: {out}");
        let &(done, total) = said.last().unwrap();
        assert_eq!(done, total);
        // The inode tables, 128 bytes for every 16 KiB, are most of it.
        assert!(total < bytes / 64, "{name}: {total} written");
        std::fs::remove_file(image).unwrap();
    }
    let image = make("over-image", 64 * MIB);
    let old = Options { uuid: *b"an-older-image-x", journal_sequence: 1, ..options() };
    let file = std::fs::OpenOptions::new().write(true).open(&image).unwrap();
    Layout::new(64 * MIB, &old).unwrap().write_over(&file, |_, _| {}).unwrap();
    Layout::new(64 * MIB, &options()).unwrap().write_over(&file, |_, _| {}).unwrap();
    let (ok, out) = run(&e2fsck, &["-fn"], &image);
    assert!(ok, "over an image: {out}");
    let (_, header) = run(&dumpe2fs, &["-h"], &image);
    assert!(header.contains("0x5eed0001"), "the journal's sequence isn't in:\n{header}");
    std::fs::remove_file(image).unwrap();
}

#[test]
fn it_is_what_it_says() {
    let (Some(dumpe2fs), Some(debugfs)) = (tool("dumpe2fs"), tool("debugfs")) else {
        eprintln!("no dumpe2fs here; scripts/test.sh has it");
        return;
    };
    let image = make("says", 64 * MIB);
    let (_, header) = run(&dumpe2fs, &["-h"], &image);
    for line in [
        "Filesystem volume name:   test",
        "Filesystem features:      has_journal ext_attr dir_index filetype sparse_super large_file",
        "Filesystem state:         clean",
        "Block size:               4096",
        "Inode size:\t          128",
        "Total journal size:       4096k",
    ] {
        assert!(header.contains(line), "{line:?} not in:\n{header}");
    }
    let (_, root) = run(&debugfs, &["-R", "ls -l /"], &image);
    assert!(root.contains("lost+found"), "{root}");
    std::fs::remove_file(image).unwrap();
}
