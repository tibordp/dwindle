//! The admin interface: the [`shell`], carried by [`ssh`], which also
//! serves the filesystem over [`sftp`].

#[cfg(feature = "persistence")]
mod clean;
pub mod console;
#[cfg(feature = "persistence")]
pub mod logins;
pub mod repl;
pub mod sftp;
pub mod shell;
pub mod ssh;
pub mod terminal;
