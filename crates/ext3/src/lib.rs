//! Makes an empty ext3 filesystem, as `mke2fs -t ext3` would, for a chroot's image. Once it's
//! mounted, the kernel does the rest.
//!
//! Its layout: 4 KiB blocks and 128-byte inodes, one inode per 16 KiB, groups of 32768
//! blocks, with copies of the superblock and the group descriptors in groups 0, 1 and the powers
//! of 3, 5 and 7 (`sparse_super`). Features: `has_journal`, `ext_attr`, `dir_index`, `filetype`,
//! `sparse_super` and `large_file`, and nothing else, as Linux 3.0's ext3 has to mount it. No
//! `resize_inode`, so it can't be grown in place. The root directory, `lost+found`, and the
//! journal in inode 8, sized as `mke2fs` sizes it, clean.
//!
//! [`Layout::new`] works out every block that isn't zeros; writing it is then
//! [`Layout::write`], every block in order, [`Layout::write_sparse`] into a new file that
//! reads as zeros already, or [`Layout::write_over`] into a file that holds anything. ext3
//! and e2fsck read only the blocks that the last of these writes, and the journal starts at
//! [`Options::journal_sequence`], so the rest of the image is never looked at.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Seek, SeekFrom, Write};
use std::ops::Range;
use std::os::unix::fs::FileExt;

pub const BLOCK: usize = 4096;
const BLOCKS_PER_GROUP: u32 = (BLOCK * 8) as u32;
const INODE_SIZE: usize = 128;
const INODES_PER_BLOCK: u32 = (BLOCK / INODE_SIZE) as u32;
const BYTES_PER_INODE: u64 = 16384;
const DESCRIPTOR_SIZE: usize = 32;
/// Inodes 1 to 10 are the filesystem's own; 11 is the first anyone can have.
const FIRST_INODE: u32 = 11;
const ROOT_INODE: u32 = 2;
const JOURNAL_INODE: u32 = 8;
const LOST_FOUND_INODE: u32 = 11;
const LOST_FOUND_BLOCKS: u32 = 4;
/// Below this there would be no journal: 16 MiB.
pub const SMALLEST: u64 = 4096 * BLOCK as u64;

const COMPAT_HAS_JOURNAL: u32 = 0x4;
const COMPAT_EXT_ATTR: u32 = 0x8;
const COMPAT_DIR_INDEX: u32 = 0x20;
const INCOMPAT_FILETYPE: u32 = 0x2;
const RO_COMPAT_SPARSE_SUPER: u32 = 0x1;
const RO_COMPAT_LARGE_FILE: u32 = 0x2;

const S_IFDIR: u16 = 0o040000;
const S_IFREG: u16 = 0o100000;
const FT_DIR: u8 = 2;

/// The settings not worked out from the size: its label, ids and time.
#[derive(Clone, Debug)]
pub struct Options {
    /// Up to 16 bytes, as `e2label` shows it.
    pub label: String,
    pub uuid: [u8; 16],
    /// For the hashes of indexed directories.
    pub hash_seed: [u8; 16],
    /// Seconds since 1970, for the inodes and the superblock.
    pub time: u32,
    /// The number of the journal's first transaction. A random one means an old journal's
    /// blocks, left in an image written over another, never pass for the next transaction
    /// when the journal is recovered.
    pub journal_sequence: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Under [`SMALLEST`].
    TooSmall,
    /// Over 16 TiB, as far as 32-bit block numbers go.
    TooBig,
    LabelTooLong,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::TooSmall => write!(f, "an ext3 image needs at least {} MiB", SMALLEST >> 20),
            Error::TooBig => write!(f, "an ext3 image can't be over 16 TiB"),
            Error::LabelTooLong => write!(f, "a label is at most 16 bytes"),
        }
    }
}

impl std::error::Error for Error {}

/// The filesystem, as the blocks that aren't zeros.
pub struct Layout {
    blocks: u32,
    written: BTreeMap<u32, Box<[u8]>>,
    /// The inode tables, which are mostly zeros, but e2fsck reads every inode in them.
    tables: Vec<Range<u32>>,
}

/// How the filesystem is divided up.
struct Geometry {
    blocks: u32,
    groups: u32,
    descriptor_blocks: u32,
    inodes_per_group: u32,
    inode_table_blocks: u32,
}

impl Geometry {
    fn new(bytes: u64) -> Result<Geometry, Error> {
        if bytes < SMALLEST {
            return Err(Error::TooSmall);
        }
        let mut blocks = u32::try_from(bytes / BLOCK as u64).map_err(|_| Error::TooBig)?;
        loop {
            let groups = blocks.div_ceil(BLOCKS_PER_GROUP);
            let descriptor_blocks = (groups as usize * DESCRIPTOR_SIZE).div_ceil(BLOCK) as u32;
            let inodes = (u64::from(blocks) * BLOCK as u64 / BYTES_PER_INODE).max(u64::from(FIRST_INODE));
            let inodes_per_group = (inodes.div_ceil(u64::from(groups)) as u32).next_multiple_of(INODES_PER_BLOCK).min(BLOCKS_PER_GROUP);
            let geometry = Geometry { blocks, groups, descriptor_blocks, inodes_per_group, inode_table_blocks: inodes_per_group / INODES_PER_BLOCK };
            // A last group too small for its own bitmaps and table, and a little more, is left
            // out, as mke2fs does.
            let last = blocks - (groups - 1) * BLOCKS_PER_GROUP;
            if groups > 1 && last < geometry.overhead(groups - 1) + 50 {
                blocks -= last;
                continue;
            }
            return Ok(geometry);
        }
    }

    fn start(&self, group: u32) -> u32 {
        group * BLOCKS_PER_GROUP
    }

    fn size(&self, group: u32) -> u32 {
        (self.blocks - self.start(group)).min(BLOCKS_PER_GROUP)
    }

    /// Whether a group has copies of the superblock and the descriptors.
    fn has_super(group: u32) -> bool {
        fn power_of(mut n: u32, base: u32) -> bool {
            while n % base == 0 {
                n /= base;
            }
            n == 1
        }
        group <= 1 || power_of(group, 3) || power_of(group, 5) || power_of(group, 7)
    }

    fn overhead(&self, group: u32) -> u32 {
        (if Self::has_super(group) { 1 + self.descriptor_blocks } else { 0 }) + 2 + self.inode_table_blocks
    }

    fn block_bitmap(&self, group: u32) -> u32 {
        self.start(group) + if Self::has_super(group) { 1 + self.descriptor_blocks } else { 0 }
    }

    fn inode_bitmap(&self, group: u32) -> u32 {
        self.block_bitmap(group) + 1
    }

    fn inode_table(&self, group: u32) -> u32 {
        self.block_bitmap(group) + 2
    }

    fn inodes(&self) -> u32 {
        self.groups * self.inodes_per_group
    }

    /// As `ext2fs_default_journal_size`.
    fn journal_blocks(&self) -> u32 {
        match self.blocks {
            0..32768 => 1024,
            32768..262144 => 4096,
            262144..524288 => 8192,
            524288..1048576 => 16384,
            _ => 32768,
        }
    }
}

/// Which blocks are taken, and the next free one.
struct Blocks {
    used: Vec<u64>,
    next: u32,
    count: u32,
}

impl Blocks {
    fn take(&mut self, block: u32) {
        self.used[block as usize / 64] |= 1 << (block % 64);
    }

    fn taken(&self, block: u32) -> bool {
        self.used[block as usize / 64] & (1 << (block % 64)) != 0
    }

    fn allocate(&mut self) -> u32 {
        while self.taken(self.next) {
            self.next += 1;
        }
        assert!(self.next < self.count, "out of blocks while making the filesystem");
        let block = self.next;
        self.take(block);
        block
    }
}

fn put16(buf: &mut [u8], at: usize, v: u16) {
    buf[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn put32(buf: &mut [u8], at: usize, v: u32) {
    buf[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn zeros() -> Box<[u8]> {
    vec![0; BLOCK].into_boxed_slice()
}

struct Inode {
    mode: u16,
    size: u32,
    links: u16,
    /// Every block it has, its indirect ones too.
    blocks: u32,
    pointers: [u32; 15],
}

impl Inode {
    fn write(&self, table: &mut [u8], number: u32, time: u32) {
        let at = (number as usize - 1) * INODE_SIZE;
        let raw = &mut table[at..at + INODE_SIZE];
        put16(raw, 0, self.mode);
        put32(raw, 4, self.size);
        put32(raw, 8, time);
        put32(raw, 12, time);
        put32(raw, 16, time);
        put16(raw, 26, self.links);
        put32(raw, 28, self.blocks * (BLOCK as u32 / 512));
        for (i, pointer) in self.pointers.iter().enumerate() {
            put32(raw, 40 + i * 4, *pointer);
        }
    }
}

/// One directory entry, at `at` in `block`, taking the rest of the block if `last`. Returns
/// where the next one goes.
fn entry(block: &mut [u8], at: usize, inode: u32, name: &[u8], kind: u8, last: bool) -> usize {
    let length = if last { BLOCK - at } else { (8 + name.len()).next_multiple_of(4) };
    put32(block, at, inode);
    put16(block, at + 4, length as u16);
    block[at + 6] = name.len() as u8;
    block[at + 7] = kind;
    block[at + 8..at + 8 + name.len()].copy_from_slice(name);
    at + length
}

/// A file's blocks, allocated with the indirect blocks before the blocks they point to, as
/// mke2fs does. Returns its pointers, and the indirect blocks with their contents.
fn map_file(data: u32, blocks: &mut Blocks) -> ([u32; 15], Vec<(u32, Box<[u8]>)>, u32) {
    const PER: u32 = (BLOCK / 4) as u32;
    assert!(data <= 12 + PER + PER * PER, "a file that big needs triple indirection");
    let mut pointers = [0u32; 15];
    let mut indirect: Vec<(u32, Box<[u8]>)> = Vec::new();
    // Where in `indirect` the single and the double indirect blocks being filled are.
    let (mut single, mut double) = (None::<usize>, None::<usize>);
    for i in 0..data {
        if i == 12 {
            let block = blocks.allocate();
            pointers[12] = block;
            indirect.push((block, zeros()));
            single = Some(indirect.len() - 1);
        } else if i >= 12 + PER {
            let j = i - 12 - PER;
            if j == 0 {
                let block = blocks.allocate();
                pointers[13] = block;
                indirect.push((block, zeros()));
                double = Some(indirect.len() - 1);
            }
            if j % PER == 0 {
                let block = blocks.allocate();
                put32(&mut indirect[double.unwrap()].1, (j / PER) as usize * 4, block);
                indirect.push((block, zeros()));
                single = Some(indirect.len() - 1);
            }
        }
        let block = blocks.allocate();
        match i {
            0..12 => pointers[i as usize] = block,
            _ => {
                let slot = if i < 12 + PER { i - 12 } else { (i - 12 - PER) % PER };
                put32(&mut indirect[single.unwrap()].1, slot as usize * 4, block);
            }
        }
    }
    let used = data + indirect.len() as u32;
    (pointers, indirect, used)
}

impl Layout {
    /// The filesystem for an image of `bytes`, of which it uses whole blocks, and leaves out
    /// a last group too small to be worth having.
    pub fn new(bytes: u64, options: &Options) -> Result<Layout, Error> {
        if options.label.len() > 16 {
            return Err(Error::LabelTooLong);
        }
        let g = Geometry::new(bytes)?;
        let mut written: BTreeMap<u32, Box<[u8]>> = BTreeMap::new();
        let mut blocks = Blocks { used: vec![0; (g.blocks as usize).div_ceil(64)], next: 0, count: g.blocks };
        for group in 0..g.groups {
            let start = g.start(group);
            for block in start..start + g.overhead(group) {
                blocks.take(block);
            }
        }

        // The root, lost+found and the journal, in that order, from the first free block.
        let root_block = blocks.allocate();
        let lost_found: Vec<u32> = (0..LOST_FOUND_BLOCKS).map(|_| blocks.allocate()).collect();
        let journal_blocks = g.journal_blocks();
        let (journal_pointers, indirect, journal_used) = map_file(journal_blocks, &mut blocks);
        let first_journal_block = journal_pointers[0];

        let mut root = zeros();
        let at = entry(&mut root, 0, ROOT_INODE, b".", FT_DIR, false);
        let at = entry(&mut root, at, ROOT_INODE, b"..", FT_DIR, false);
        entry(&mut root, at, LOST_FOUND_INODE, b"lost+found", FT_DIR, true);
        written.insert(root_block, root);
        for (i, block) in lost_found.iter().enumerate() {
            let mut dir = zeros();
            if i == 0 {
                let at = entry(&mut dir, 0, LOST_FOUND_INODE, b".", FT_DIR, false);
                entry(&mut dir, at, ROOT_INODE, b"..", FT_DIR, true);
            } else {
                put16(&mut dir, 4, BLOCK as u16);
            }
            written.insert(*block, dir);
        }
        for (block, content) in indirect {
            written.insert(block, content);
        }

        // The journal's superblock: JBD's, big-endian, empty and clean.
        let mut journal = zeros();
        for (at, v) in [(0, 0xC03B_3998u32), (4, 4), (8, 0), (12, BLOCK as u32), (16, journal_blocks), (20, 1), (24, options.journal_sequence), (28, 0), (64, 1)] {
            journal[at..at + 4].copy_from_slice(&v.to_be_bytes());
        }
        journal[48..64].copy_from_slice(&options.uuid);
        written.insert(first_journal_block, journal);

        // The inodes, all in group 0's first table block.
        let mut table = zeros();
        let dir_pointers = |first: &[u32]| {
            let mut p = [0u32; 15];
            p[..first.len()].copy_from_slice(first);
            p
        };
        Inode { mode: S_IFDIR | 0o755, size: BLOCK as u32, links: 3, blocks: 1, pointers: dir_pointers(&[root_block]) }.write(&mut table, ROOT_INODE, options.time);
        Inode { mode: S_IFDIR | 0o700, size: LOST_FOUND_BLOCKS * BLOCK as u32, links: 2, blocks: LOST_FOUND_BLOCKS, pointers: dir_pointers(&lost_found) }
            .write(&mut table, LOST_FOUND_INODE, options.time);
        let journal_inode = Inode { mode: S_IFREG | 0o600, size: journal_blocks * BLOCK as u32, links: 1, blocks: journal_used, pointers: journal_pointers };
        journal_inode.write(&mut table, JOURNAL_INODE, options.time);
        written.insert(g.inode_table(0), table);

        // The bitmaps and descriptors, now that every block is placed.
        let mut descriptors = vec![0u8; g.descriptor_blocks as usize * BLOCK];
        let mut free_blocks_total = 0u32;
        for group in 0..g.groups {
            let (start, size) = (g.start(group), g.size(group));
            let mut bitmap = zeros();
            let mut used = 0;
            for i in 0..BLOCKS_PER_GROUP {
                // Past the end of the last group counts as used.
                if i >= size || blocks.taken(start + i) {
                    bitmap[i as usize / 8] |= 1 << (i % 8);
                    used += u32::from(i < size);
                }
            }
            written.insert(g.block_bitmap(group), bitmap);
            let used_inodes = if group == 0 { FIRST_INODE } else { 0 };
            let mut inodes = zeros();
            for i in (0..used_inodes).chain(g.inodes_per_group..BLOCK as u32 * 8) {
                inodes[i as usize / 8] |= 1 << (i % 8);
            }
            written.insert(g.inode_bitmap(group), inodes);
            let d = &mut descriptors[group as usize * DESCRIPTOR_SIZE..];
            put32(d, 0, g.block_bitmap(group));
            put32(d, 4, g.inode_bitmap(group));
            put32(d, 8, g.inode_table(group));
            put16(d, 12, (size - used) as u16);
            put16(d, 14, (g.inodes_per_group - used_inodes) as u16);
            put16(d, 16, if group == 0 { 2 } else { 0 });
            free_blocks_total += size - used;
        }

        let mut superblock = [0u8; 1024];
        let s = &mut superblock;
        put32(s, 0, g.inodes());
        put32(s, 4, g.blocks);
        put32(s, 8, g.blocks / 20);
        put32(s, 12, free_blocks_total);
        put32(s, 16, g.inodes() - FIRST_INODE);
        put32(s, 20, 0);
        put32(s, 24, 2);
        put32(s, 28, 2);
        put32(s, 32, BLOCKS_PER_GROUP);
        put32(s, 36, BLOCKS_PER_GROUP);
        put32(s, 40, g.inodes_per_group);
        put32(s, 48, options.time);
        put16(s, 54, 0xffff);
        put16(s, 56, 0xEF53);
        put16(s, 58, 1);
        put16(s, 60, 1);
        put32(s, 64, options.time);
        put32(s, 76, 1);
        put32(s, 84, FIRST_INODE);
        put16(s, 88, INODE_SIZE as u16);
        put32(s, 92, COMPAT_HAS_JOURNAL | COMPAT_EXT_ATTR | COMPAT_DIR_INDEX);
        put32(s, 96, INCOMPAT_FILETYPE);
        put32(s, 100, RO_COMPAT_SPARSE_SUPER | RO_COMPAT_LARGE_FILE);
        s[104..120].copy_from_slice(&options.uuid);
        s[120..120 + options.label.len()].copy_from_slice(options.label.as_bytes());
        put32(s, 224, JOURNAL_INODE);
        s[236..252].copy_from_slice(&options.hash_seed);
        s[252] = 1;
        s[253] = 1;
        put32(s, 264, options.time);
        // A copy of where the journal is, should its inode be lost.
        for (i, pointer) in journal_inode.pointers.iter().enumerate() {
            put32(s, 268 + i * 4, *pointer);
        }
        put32(s, 268 + 16 * 4, journal_inode.size);

        for group in (0..g.groups).filter(|g| Geometry::has_super(*g)) {
            let start = g.start(group);
            let mut first = zeros();
            put16(&mut superblock, 90, group as u16);
            // Group 0's superblock is 1024 bytes in, after the boot block.
            let at = if group == 0 { 1024 } else { 0 };
            first[at..at + 1024].copy_from_slice(&superblock);
            written.insert(start, first);
            for (i, chunk) in descriptors.chunks(BLOCK).enumerate() {
                written.insert(start + 1 + i as u32, chunk.into());
            }
        }
        let tables = (0..g.groups).map(|group| g.inode_table(group)..g.inode_table(group) + g.inode_table_blocks).collect();
        Ok(Layout { blocks: g.blocks, written, tables })
    }

    /// The size of the filesystem, in bytes.
    pub fn bytes(&self) -> u64 {
        u64::from(self.blocks) * BLOCK as u64
    }

    /// Writes every block, from the first, saying how many bytes are done every 4 MiB. This is
    /// for where a file can't have holes, such as FAT, which would write the zeros anyway.
    pub fn write(&self, to: &mut impl Write, mut progress: impl FnMut(u64)) -> io::Result<()> {
        const CHUNK: u32 = 1024;
        let mut buf = vec![0u8; CHUNK as usize * BLOCK];
        for first in (0..self.blocks).step_by(CHUNK as usize) {
            let n = CHUNK.min(self.blocks - first);
            buf.fill(0);
            for (block, content) in self.written.range(first..first + n) {
                let at = (block - first) as usize * BLOCK;
                buf[at..at + BLOCK].copy_from_slice(content);
            }
            to.write_all(&buf[..n as usize * BLOCK])?;
            progress(u64::from(first + n) * BLOCK as u64);
        }
        to.flush()
    }

    /// Writes the blocks ext3 and e2fsck read, into a file of the right size that holds anything:
    /// the blocks that aren't zeros, and the inode tables in full. Says how many bytes of how
    /// many are written, every 4 MiB or so.
    pub fn write_over(&self, to: &std::fs::File, mut progress: impl FnMut(u64, u64)) -> io::Result<()> {
        const CHUNK: usize = 1024;
        let mut blocks: Vec<u32> = self.written.keys().copied().chain(self.tables.iter().flat_map(|t| t.clone())).collect();
        blocks.sort_unstable();
        blocks.dedup();
        let total = blocks.len() as u64 * BLOCK as u64;
        let mut buf = vec![0u8; CHUNK * BLOCK];
        let mut done = 0;
        // Runs of blocks one after the other, up to a chunk at a time.
        let mut rest = blocks.as_slice();
        while let Some(&first) = rest.first() {
            let n = rest.iter().enumerate().take(CHUNK).take_while(|&(i, &b)| b == first + i as u32).count();
            buf[..n * BLOCK].fill(0);
            for (block, content) in self.written.range(first..first + n as u32) {
                let at = (block - first) as usize * BLOCK;
                buf[at..at + BLOCK].copy_from_slice(content);
            }
            to.write_all_at(&buf[..n * BLOCK], u64::from(first) * BLOCK as u64)?;
            done += (n * BLOCK) as u64;
            progress(done, total);
            rest = &rest[n..];
        }
        to.sync_all()
    }

    /// Writes only the blocks that aren't zeros, into a file that reads as zeros already,
    /// such as a new one, which it makes the right size.
    pub fn write_sparse(&self, to: &mut std::fs::File) -> io::Result<()> {
        to.set_len(self.bytes())?;
        for (block, content) in &self.written {
            to.seek(SeekFrom::Start(u64::from(*block) * BLOCK as u64))?;
            to.write_all(content)?;
        }
        to.sync_all()
    }
}

#[cfg(test)]
mod tests;
