//! A chroot's files as a tar archive, gzipped: the format `chroot import` unpacks into an
//! image, and `chroot export` makes of one. The helper does both as root, on the image alone.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::fs;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Component, Path, PathBuf};

use flate2::Compression;
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;

/// Counts the bytes that go through it.
struct Counted<R> {
    inner: R,
    bytes: u64,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.bytes += n as u64;
        Ok(n)
    }
}

/// An error with its sources, as the tar crate names the step that failed and keeps the cause.
fn chain(e: &dyn std::error::Error) -> String {
    let mut said = e.to_string();
    let mut cause = e.source();
    while let Some(c) = cause {
        said = format!("{said}: {c}");
        cause = c.source();
    }
    said
}

/// How extended attributes go in a tar archive.
const XATTR: &str = "SCHILY.xattr.";

/// The extended attributes this kernel keeps, on ext3: not `system.`, which is ACLs, which it
/// hasn't, nor another system's, such as macOS's `com.apple.`.
fn kept(name: &str) -> bool {
    ["user.", "security.", "trusted."].iter().any(|prefix| name.starts_with(prefix))
}

/// Where in `root` an archive's `name` goes, as the tar crate puts it: nowhere if it would be
/// outside.
fn inside(root: &Path, name: &Path) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    for part in name.components() {
        match part {
            Component::Normal(part) => path.push(part),
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) => return None,
        }
    }
    Some(path)
}

/// Unpacks a tar archive, gzipped or not, into `root`, keeping owners, modes, times, links,
/// device nodes and named pipes, and the extended attributes this kernel has: others, such as macOS's, are left out
/// and named. Nothing in it gets out of `root`. Directories come last, deepest first, so that
/// one without write permission doesn't keep its contents out, as the tar crate does it.
pub fn unpack(input: impl Read, root: &Path) -> io::Result<String> {
    let mut input = BufReader::with_capacity(1 << 16, input);
    let gzipped = input.fill_buf()?.starts_with(&[0x1f, 0x8b]);
    let reader: Box<dyn Read> = if gzipped { Box::new(MultiGzDecoder::new(input)) } else { Box::new(input) };
    let mut counted = Counted { inner: reader, bytes: 0 };
    let mut archive = tar::Archive::new(&mut counted);
    archive.set_preserve_permissions(true);
    archive.set_preserve_ownerships(true);
    archive.set_preserve_mtime(true);
    archive.set_overwrite(true);
    let failed = |e: io::Error| io::Error::new(e.kind(), format!("unpacking: {}", chain(&e)));
    let (mut directories, mut left_out) = (Vec::new(), BTreeSet::new());
    for entry in archive.entries().map_err(failed)? {
        let mut entry = entry.map_err(failed)?;
        let xattrs: Vec<(String, Vec<u8>)> = match entry.pax_extensions().map_err(failed)? {
            Some(extensions) => extensions
                .filter_map(Result::ok)
                .filter_map(|e| Some((e.key().ok()?.strip_prefix(XATTR)?.to_owned(), e.value_bytes().to_vec())))
                .collect(),
            None => Vec::new(),
        };
        let is_directory = entry.header().entry_type() == tar::EntryType::Directory;
        let is_link = entry.header().entry_type() == tar::EntryType::Symlink;
        let target = inside(root, &entry.path().map_err(failed)?);
        if is_directory {
            directories.push((entry, target, xattrs));
            continue;
        }
        // The tar crate writes these as empty files.
        if matches!(entry.header().entry_type(), tar::EntryType::Char | tar::EntryType::Block | tar::EntryType::Fifo) {
            if let Some(target) = target {
                let path = entry.path().map_err(failed)?.into_owned();
                make_node(entry.header(), &target).map_err(|e| io::Error::new(e.kind(), format!("unpacking {}: {e}", path.display())))?;
                set_xattrs(&target, &xattrs, &mut left_out);
            }
            continue;
        }
        if entry.unpack_in(root).map_err(failed)?
            && let Some(target) = target
            && !is_link
        {
            set_xattrs(&target, &xattrs, &mut left_out);
        }
    }
    directories.sort_by(|a, b| b.0.path_bytes().cmp(&a.0.path_bytes()));
    for (mut entry, target, xattrs) in directories {
        if entry.unpack_in(root).map_err(failed)?
            && let Some(target) = target
        {
            set_xattrs(&target, &xattrs, &mut left_out);
        }
    }
    drop(archive);
    let mut said = format!("unpacked {} MiB", counted.bytes.div_ceil(1 << 20));
    if !left_out.is_empty() {
        said += &format!(", leaving out the extended attributes this kernel doesn't keep: {}", left_out.into_iter().collect::<Vec<_>>().join(", "));
    }
    Ok(said)
}

/// A device node or a named pipe, as `header` has it, with its owner, mode and time.
fn make_node(header: &tar::Header, path: &Path) -> io::Result<()> {
    let kind = match header.entry_type() {
        tar::EntryType::Char => libc::S_IFCHR,
        tar::EntryType::Block => libc::S_IFBLK,
        _ => libc::S_IFIFO,
    };
    let (major, minor) = (header.device_major()?.unwrap_or(0), header.device_minor()?.unwrap_or(0));
    let mode = header.mode()? & 0o7777;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // Something there already goes, as the tar crate does with files it unpacks over.
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::remove_dir(path)?,
        Ok(_) => fs::remove_file(path)?,
        Err(_) => {}
    }
    let c = CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let check = |r: libc::c_int| if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) };
    check(unsafe { libc::mknod(c.as_ptr(), kind | mode, libc::makedev(major, minor)) })?;
    check(unsafe { libc::lchown(c.as_ptr(), header.uid()? as libc::uid_t, header.gid()? as libc::gid_t) })?;
    // After the owner, which clears setuid, and as the umask had no say.
    check(unsafe { libc::chmod(c.as_ptr(), mode) })?;
    let when = libc::timespec { tv_sec: header.mtime()? as _, tv_nsec: 0 };
    check(unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), [when, when].as_ptr(), libc::AT_SYMLINK_NOFOLLOW) })
}

fn set_xattrs(path: &Path, xattrs: &[(String, Vec<u8>)], left_out: &mut BTreeSet<String>) {
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else { return };
    for (name, value) in xattrs {
        let set = kept(name)
            && CString::new(name.as_str())
                .is_ok_and(|n| unsafe { libc::lsetxattr(path.as_ptr(), n.as_ptr(), value.as_ptr().cast(), value.len(), 0) } == 0);
        if !set {
            left_out.insert(name.clone());
        }
    }
}

/// The extended attributes of `path` this kernel keeps, to go in an archive.
fn xattrs_of(path: &Path) -> Vec<(String, Vec<u8>)> {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else { return Vec::new() };
    let mut names = vec![0u8; 4096];
    let n = unsafe { libc::llistxattr(c.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
    if n <= 0 {
        return Vec::new();
    }
    names[..n as usize]
        .split(|b| *b == 0)
        .filter_map(|name| std::str::from_utf8(name).ok().filter(|n| kept(n)))
        .filter_map(|name| {
            let n = CString::new(name).ok()?;
            let mut value = vec![0u8; 65536];
            let length = unsafe { libc::lgetxattr(c.as_ptr(), n.as_ptr(), value.as_mut_ptr().cast(), value.len()) };
            (length >= 0).then(|| {
                value.truncate(length as usize);
                (name.to_owned(), value)
            })
        })
        .collect()
}

/// Writes everything in `root` that's on the filesystem `root` is, as a gzipped tar archive to
/// `output`: files, directories, links, devices and pipes, with their owners, modes, times and
/// extended attributes, file capabilities among them. A file with more than one name goes in
/// once, under the first, and its other names as hard links to it. Sockets are left out.
pub fn pack(output: impl Write, root: &Path) -> io::Result<String> {
    let gzipped = GzEncoder::new(BufWriter::with_capacity(1 << 16, output), Compression::default());
    let mut builder = tar::Builder::new(gzipped);
    builder.follow_symlinks(false);
    builder.mode(tar::HeaderMode::Complete);
    let device = fs::symlink_metadata(root)?.dev();
    let mut walked = Walked::default();
    walk(root, Path::new(""), device, &mut builder, &mut walked)?;
    let count = walked.count;
    let mut out = builder.into_inner()?.finish()?;
    out.flush()?;
    Ok(format!("packed {count} entries"))
}

/// Everything under `dir`, named as `name` is in the archive, on `device`, in name order so that
/// the same image gives the same archive.
/// The walk's progress so far.
#[derive(Default)]
struct Walked {
    count: usize,
    /// The name each file with more than one went in under, by its inode. Not a HashMap, which
    /// would want random numbers: in the helper's namespace, there's no `/dev/urandom` to fall
    /// back on, on a kernel without `getrandom`.
    linked: BTreeMap<u64, PathBuf>,
}

fn walk<W: Write>(dir: &Path, name: &Path, device: u64, builder: &mut tar::Builder<W>, walked: &mut Walked) -> io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<io::Result<_>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        // Something mounted in there isn't the image's.
        if meta.dev() != device || meta.file_type().is_socket() {
            continue;
        }
        let inside = name.join(entry.file_name());
        walked.count += 1;
        // Another name for a file that's in already: a hard link to where it went in.
        if !meta.is_dir() && meta.nlink() > 1 {
            if let Some(first) = walked.linked.get(&meta.ino()) {
                let mut header = tar::Header::new_gnu();
                header.set_metadata_in_mode(&meta, tar::HeaderMode::Complete);
                header.set_entry_type(tar::EntryType::Link);
                header.set_size(0);
                builder.append_link(&mut header, &inside, first).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
                continue;
            }
            walked.linked.insert(meta.ino(), inside.clone());
        }
        let xattrs = xattrs_of(&path);
        if !xattrs.is_empty() {
            let keys: Vec<String> = xattrs.iter().map(|(name, _)| format!("{XATTR}{name}")).collect();
            builder.append_pax_extensions(keys.iter().map(String::as_str).zip(xattrs.iter().map(|(_, v)| v.as_slice())))?;
        }
        let kind = meta.file_type();
        let special = if kind.is_char_device() {
            Some(tar::EntryType::Char)
        } else if kind.is_block_device() {
            Some(tar::EntryType::Block)
        } else if kind.is_fifo() {
            Some(tar::EntryType::Fifo)
        } else {
            None
        };
        let appended = match special {
            // The tar crate names these by their path here rather than in the archive, and then
            // refuses that for being absolute.
            Some(entry_type) => {
                let mut header = tar::Header::new_gnu();
                header.set_metadata_in_mode(&meta, tar::HeaderMode::Complete);
                header.set_entry_type(entry_type);
                header.set_size(0);
                header.set_device_major(libc::major(meta.rdev()))?;
                header.set_device_minor(libc::minor(meta.rdev()))?;
                builder.append_data(&mut header, &inside, io::empty())
            }
            None => builder.append_path_with_name(&path, &inside),
        };
        appended.map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        if meta.is_dir() {
            walk(&path, &inside, device, builder, walked)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("dwindle-archive-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn what_goes_out_comes_back_as_it_was() {
        let from = temp("from");
        fs::create_dir_all(from.join("etc/apk")).unwrap();
        fs::write(from.join("etc/apk/world"), "lynx\n").unwrap();
        fs::write(from.join("bin-sh"), "#!\n").unwrap();
        fs::set_permissions(from.join("bin-sh"), fs::Permissions::from_mode(0o4755)).unwrap();
        symlink("bin-sh", from.join("sh")).unwrap();
        fs::hard_link(from.join("etc/apk/world"), from.join("world-again")).unwrap();
        let mut archive = Vec::new();
        let said = pack(&mut archive, &from).unwrap();
        assert_eq!(said, "packed 6 entries");
        // In once, then as a link to where it went in.
        let mut listed = tar::Archive::new(MultiGzDecoder::new(&archive[..]));
        let link = listed.entries().unwrap().map(Result::unwrap).find(|e| e.path().unwrap() == Path::new("world-again")).unwrap();
        assert_eq!(link.header().entry_type(), tar::EntryType::Link);
        assert_eq!(link.link_name().unwrap().unwrap(), Path::new("etc/apk/world"));
        assert_eq!(&archive[..2], [0x1f, 0x8b]);

        let to = temp("to");
        unpack(&archive[..], &to).unwrap();
        assert_eq!(fs::read_to_string(to.join("etc/apk/world")).unwrap(), "lynx\n");
        assert_eq!(fs::symlink_metadata(to.join("bin-sh")).unwrap().permissions().mode() & 0o7777, 0o4755);
        assert_eq!(fs::read_link(to.join("sh")).unwrap(), Path::new("bin-sh"));
        let (one, other) = (fs::metadata(to.join("etc/apk/world")).unwrap(), fs::metadata(to.join("world-again")).unwrap());
        assert_eq!((one.ino(), one.nlink()), (other.ino(), 2));
        fs::remove_dir_all(from).unwrap();
        fs::remove_dir_all(to).unwrap();
    }

    #[test]
    fn a_plain_tar_will_do_and_nothing_gets_out() {
        let mut plain = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(2);
        header.set_mode(0o644);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        plain.append_data(&mut header.clone(), "inside", &b"ok"[..]).unwrap();
        // Entries a hostile archive might hold, which the tar crate won't write itself.
        let mut escape = header.clone();
        escape.as_old_mut().name[..9].copy_from_slice(b"../escape");
        escape.set_cksum();
        plain.append(&escape, &b"no"[..]).unwrap();
        let archive = plain.into_inner().unwrap();

        let root = temp("plain");
        let into = root.join("root");
        fs::create_dir(&into).unwrap();
        unpack(&archive[..], &into).unwrap();
        assert_eq!(fs::read_to_string(into.join("inside")).unwrap(), "ok");
        assert!(!root.join("escape").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn extended_attributes_linux_keeps_go_through_and_others_are_named() {
        let mut builder = tar::Builder::new(Vec::new());
        builder.append_pax_extensions([("SCHILY.xattr.user.colour", &b"blue"[..]), ("SCHILY.xattr.com.apple.provenance", &b"\x01\x02"[..])]).unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_size(2);
        header.set_mode(0o644);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        builder.append_data(&mut header, "tagged", &b"ok"[..]).unwrap();
        let archive = builder.into_inner().unwrap();

        let root = temp("xattrs");
        // Not every filesystem a test runs on has user.* attributes.
        let probe = root.join("probe");
        fs::write(&probe, "").unwrap();
        let c = CString::new(probe.as_os_str().as_bytes()).unwrap();
        if unsafe { libc::lsetxattr(c.as_ptr(), c"user.probe".as_ptr(), b"1".as_ptr().cast(), 1, 0) } != 0 {
            eprintln!("no user.* attributes here");
            return;
        }
        fs::remove_file(&probe).unwrap();
        let said = unpack(&archive[..], &root).unwrap();
        assert!(said.ends_with("leaving out the extended attributes this kernel doesn't keep: com.apple.provenance"), "{said}");
        assert_eq!(xattrs_of(&root.join("tagged")), [("user.colour".to_owned(), b"blue".to_vec())]);

        let mut again = Vec::new();
        pack(&mut again, &root).unwrap();
        let mut archive = tar::Archive::new(MultiGzDecoder::new(&again[..]));
        let mut entry = archive.entries().unwrap().next().unwrap().unwrap();
        let carried: Vec<(String, Vec<u8>)> =
            entry.pax_extensions().unwrap().unwrap().map(|e| e.unwrap()).map(|e| (e.key().unwrap().to_owned(), e.value_bytes().to_vec())).collect();
        assert_eq!(carried, [("SCHILY.xattr.user.colour".to_owned(), b"blue".to_vec())]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn device_nodes_and_pipes_come_back_as_such() {
        let from = temp("nodes-from");
        let c = |p: &Path| CString::new(p.as_os_str().as_bytes()).unwrap();
        // The test runs as root in Docker, which may make nodes; elsewhere, it can't.
        if unsafe { libc::mknod(c(&from.join("null")).as_ptr(), libc::S_IFCHR | 0o666, libc::makedev(1, 3)) } != 0 {
            eprintln!("can't make device nodes here");
            return;
        }
        assert_eq!(unsafe { libc::mknod(c(&from.join("disk")).as_ptr(), libc::S_IFBLK | 0o660, libc::makedev(179, 4)) }, 0);
        assert_eq!(unsafe { libc::mkfifo(c(&from.join("pipe")).as_ptr(), 0o600) }, 0);
        // As they're meant to be, whatever the umask made of them.
        for (name, mode) in [("null", 0o666), ("disk", 0o660)] {
            fs::set_permissions(from.join(name), fs::Permissions::from_mode(mode)).unwrap();
        }
        let mut archive = Vec::new();
        pack(&mut archive, &from).unwrap();

        let to = temp("nodes-to");
        unpack(&archive[..], &to).unwrap();
        let null = fs::symlink_metadata(to.join("null")).unwrap();
        assert!(null.file_type().is_char_device());
        assert_eq!((libc::major(null.rdev()), libc::minor(null.rdev()), null.mode() & 0o7777), (1, 3, 0o666));
        let disk = fs::symlink_metadata(to.join("disk")).unwrap();
        assert!(disk.file_type().is_block_device());
        assert_eq!((libc::major(disk.rdev()), libc::minor(disk.rdev()), disk.mode() & 0o7777), (179, 4, 0o660));
        assert!(fs::symlink_metadata(to.join("pipe")).unwrap().file_type().is_fifo());
        fs::remove_dir_all(from).unwrap();
        fs::remove_dir_all(to).unwrap();
    }
}
