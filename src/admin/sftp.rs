//! SFTP subsystem, so `sftp` and `scp` (which speaks SFTP since OpenSSH 9)
//! work against the whole filesystem. Paths are absolute; the home
//! directory is `/`.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt, PermissionsExt};

use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version,
};
use russh_sftp::server::StatusReply;

use crate::log;

enum Open {
    File { file: fs::File, written: bool },
    Dir(Option<Vec<File>>),
}

#[derive(Default)]
pub struct Session {
    handles: HashMap<String, Open>,
    next: u64,
}

fn reply(e: io::Error) -> StatusReply {
    let code = match e.kind() {
        io::ErrorKind::NotFound => StatusCode::NoSuchFile,
        io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    };
    code.with_message(e.to_string())
}

fn ok(id: u32) -> Status {
    Status { id, status_code: StatusCode::Ok, error_message: "Ok".into(), language_tag: "en-US".into() }
}

fn resolve(path: &str) -> String {
    if path.is_empty() || path == "." { "/".into() } else if path.starts_with('/') { path.into() } else { format!("/{path}") }
}

fn attrs_of(path: &str, follow: bool) -> io::Result<FileAttributes> {
    let meta = if follow { fs::metadata(path)? } else { fs::symlink_metadata(path)? };
    let mut attrs = FileAttributes::from(&meta);
    // The conversion only knows files and directories.
    if meta.file_type().is_symlink() {
        attrs.permissions = Some(std::os::unix::fs::MetadataExt::mode(&meta));
    }
    Ok(attrs)
}

fn set_attrs(path: &str, attrs: &FileAttributes) -> io::Result<()> {
    if let Some(size) = attrs.size {
        fs::OpenOptions::new().write(true).open(path)?.set_len(size)?;
    }
    if let Some(mode) = attrs.permissions {
        fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o7777))?;
    }
    if let (Some(atime), Some(mtime)) = (attrs.atime, attrs.mtime) {
        let times = [
            libc::timespec { tv_sec: atime as _, tv_nsec: 0 },
            libc::timespec { tv_sec: mtime as _, tv_nsec: 0 },
        ];
        let c = std::ffi::CString::new(path).map_err(io::Error::other)?;
        if unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), times.as_ptr(), 0) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

impl Session {
    fn insert(&mut self, open: Open) -> String {
        self.next += 1;
        let handle = self.next.to_string();
        self.handles.insert(handle.clone(), open);
        handle
    }

    fn file(&self, handle: &str) -> Result<&fs::File, StatusReply> {
        match self.handles.get(handle) {
            Some(Open::File { file, .. }) => Ok(file),
            _ => Err(StatusCode::Failure.with_message("bad handle")),
        }
    }
}

impl russh_sftp::server::Handler for Session {
    type Error = StatusReply;

    fn unimplemented(&self) -> StatusReply {
        StatusCode::OpUnsupported.into()
    }

    async fn init(&mut self, _version: u32, _extensions: HashMap<String, String>) -> Result<Version, StatusReply> {
        Ok(Version::new())
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, StatusReply> {
        let path = resolve(&path);
        // Clients ask for the real path of files they are about to create.
        let real = fs::canonicalize(&path).map(|p| p.display().to_string()).unwrap_or(path);
        Ok(Name { id, files: vec![File::dummy(real)] })
    }

    async fn open(&mut self, id: u32, filename: String, pflags: OpenFlags, attrs: FileAttributes) -> Result<Handle, StatusReply> {
        let path = resolve(&filename);
        let mut options = fs::OpenOptions::from(pflags);
        options.mode(attrs.permissions.unwrap_or(0o644) & 0o7777);
        let file = options.open(&path).map_err(reply)?;
        let written = pflags.intersects(OpenFlags::WRITE | OpenFlags::APPEND);
        if written {
            log!("sftp: writing {path}");
        }
        Ok(Handle { id, handle: self.insert(Open::File { file, written }) })
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, StatusReply> {
        match self.handles.remove(&handle) {
            // A file someone uploaded should survive the next hard reset.
            Some(Open::File { file, written: true }) => file.sync_all().map_err(reply)?,
            Some(_) => {}
            None => return Err(StatusCode::Failure.with_message("bad handle")),
        }
        Ok(ok(id))
    }

    async fn read(&mut self, id: u32, handle: String, offset: u64, len: u32) -> Result<Data, StatusReply> {
        let file = self.file(&handle)?;
        let mut data = vec![0; len.min(1 << 18) as usize];
        let n = file.read_at(&mut data, offset).map_err(reply)?;
        if n == 0 {
            return Err(StatusCode::Eof.into());
        }
        data.truncate(n);
        Ok(Data { id, data })
    }

    async fn write(&mut self, id: u32, handle: String, offset: u64, data: Vec<u8>) -> Result<Status, StatusReply> {
        self.file(&handle)?.write_all_at(&data, offset).map_err(reply)?;
        Ok(ok(id))
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, StatusReply> {
        Ok(Attrs { id, attrs: attrs_of(&resolve(&path), false).map_err(reply)? })
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, StatusReply> {
        Ok(Attrs { id, attrs: attrs_of(&resolve(&path), true).map_err(reply)? })
    }

    async fn fstat(&mut self, id: u32, handle: String) -> Result<Attrs, StatusReply> {
        let meta = self.file(&handle)?.metadata().map_err(reply)?;
        Ok(Attrs { id, attrs: FileAttributes::from(&meta) })
    }

    async fn setstat(&mut self, id: u32, path: String, attrs: FileAttributes) -> Result<Status, StatusReply> {
        set_attrs(&resolve(&path), &attrs).map_err(reply)?;
        Ok(ok(id))
    }

    async fn fsetstat(&mut self, id: u32, handle: String, attrs: FileAttributes) -> Result<Status, StatusReply> {
        let file = self.file(&handle)?;
        if let Some(size) = attrs.size {
            file.set_len(size).map_err(reply)?;
        }
        if let Some(mode) = attrs.permissions {
            file.set_permissions(fs::Permissions::from_mode(mode & 0o7777)).map_err(reply)?;
        }
        Ok(ok(id))
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, StatusReply> {
        let path = resolve(&path);
        let mut files = Vec::new();
        for entry in fs::read_dir(&path).map_err(reply)?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let attrs = attrs_of(&entry.path().to_string_lossy(), false).unwrap_or_default();
            files.push(File::new(name, attrs));
        }
        Ok(Handle { id, handle: self.insert(Open::Dir(Some(files))) })
    }

    async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, StatusReply> {
        match self.handles.get_mut(&handle) {
            Some(Open::Dir(files)) => match files.take() {
                Some(files) if !files.is_empty() => Ok(Name { id, files }),
                _ => Err(StatusCode::Eof.into()),
            },
            _ => Err(StatusCode::Failure.with_message("bad handle")),
        }
    }

    async fn remove(&mut self, id: u32, filename: String) -> Result<Status, StatusReply> {
        fs::remove_file(resolve(&filename)).map_err(reply)?;
        Ok(ok(id))
    }

    async fn mkdir(&mut self, id: u32, path: String, attrs: FileAttributes) -> Result<Status, StatusReply> {
        fs::DirBuilder::new()
            .mode(attrs.permissions.unwrap_or(0o755) & 0o7777)
            .create(resolve(&path))
            .map_err(reply)?;
        Ok(ok(id))
    }

    async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, StatusReply> {
        fs::remove_dir(resolve(&path)).map_err(reply)?;
        Ok(ok(id))
    }

    async fn rename(&mut self, id: u32, oldpath: String, newpath: String) -> Result<Status, StatusReply> {
        fs::rename(resolve(&oldpath), resolve(&newpath)).map_err(reply)?;
        Ok(ok(id))
    }

    async fn readlink(&mut self, id: u32, path: String) -> Result<Name, StatusReply> {
        let target = fs::read_link(resolve(&path)).map_err(reply)?;
        Ok(Name { id, files: vec![File::dummy(target.display().to_string())] })
    }

    async fn symlink(&mut self, id: u32, linkpath: String, targetpath: String) -> Result<Status, StatusReply> {
        // OpenSSH sends these swapped relative to the draft; follow OpenSSH.
        std::os::unix::fs::symlink(&linkpath, resolve(&targetpath)).map_err(reply)?;
        Ok(ok(id))
    }
}
