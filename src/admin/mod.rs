//! The admin interface: the [`shell`], carried by [`ssh`], which also
//! serves the filesystem over [`sftp`].

pub mod console;
pub mod repl;
pub mod sftp;
pub mod shell;
pub mod ssh;
