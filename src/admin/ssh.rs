//! SSH server. Public-key auth against /var/local/dwindle/authorized_keys
//! (re-read on every attempt). This is only the transport: sessions talk to
//! the [`super::shell`], and the `sftp` subsystem serves the filesystem.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use russh::keys::ssh_key::LineEnding;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::{HashAlg, PrivateKey, PublicKey};
use russh::server::{Auth, ChannelOpenHandle, Msg, PublicKeyOffer, Server as _, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId};
use tokio::net::TcpListener;

use super::shell::{self, After};
use super::{repl, sftp};
use crate::power::{self, Needs};
use crate::sys::control::{self, Mode};
use crate::{log, sys::rng};

const HOST_KEY: &str = "/var/local/dwindle/ssh_host_ed25519_key";
const AUTHORIZED_KEYS: &str = "/var/local/dwindle/authorized_keys";
const MAX_STDIN: usize = 40 << 20;

fn host_key() -> io::Result<PrivateKey> {
    if let Ok(key) = PrivateKey::read_openssh_file(HOST_KEY) {
        return Ok(key);
    }
    let mut seed = [0u8; 32];
    rng::read_urandom(&mut seed)?;
    let key = PrivateKey::from(Ed25519Keypair::from_seed(&seed));
    let pem = key.to_openssh(LineEnding::LF).map_err(io::Error::other)?;
    crate::sys::write_atomic(std::path::Path::new(HOST_KEY), pem.as_bytes(), 0o600)?;
    log!("ssh: generated host key {}", key.public_key().fingerprint(HashAlg::Sha256));
    Ok(key)
}

fn authorized(key: &PublicKey) -> bool {
    let Ok(text) = std::fs::read_to_string(AUTHORIZED_KEYS) else {
        log!("ssh: {AUTHORIZED_KEYS} unreadable; nobody can log in");
        return false;
    };
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| PublicKey::from_openssh(l).ok())
        .any(|k| k.key_data() == key.key_data())
}

pub async fn serve(mode: Mode, port: u16) -> io::Result<()> {
    let config = Arc::new(russh::server::Config {
        keys: vec![host_key()?],
        methods: russh::MethodSet::from(&[russh::MethodKind::PublicKey][..]),
        inactivity_timeout: Some(Duration::from_secs(3600)),
        auth_rejection_time: Duration::from_secs(1),
        auth_rejection_time_initial: Some(Duration::ZERO),
        // Messages queued per channel. When a channel's queue is full the
        // session stops reading the socket, so it misses the window adjust
        // the channel is waiting on to send its replies, and both stall.
        // 100 (the default) wedges SFTP clients that keep more requests in
        // flight, such as paramiko's readv.
        channel_buffer_size: 1024,
        // Sessions hold the system awake, so one whose client went away
        // (asleep, or the link gone) must not linger until the inactivity
        // timeout.
        keepalive_interval: Some(Duration::from_secs(30)),
        keepalive_max: 3,
        ..Default::default()
    });
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await?;
    log!("ssh: listening on port {port}");
    Server { mode }.run_on_socket(config, &listener).await
}

#[derive(Clone)]
struct Server {
    mode: Mode,
}

impl russh::server::Server for Server {
    type Handler = Client;

    fn new_client(&mut self, peer: Option<SocketAddr>) -> Client {
        let peer = peer.map_or("?".into(), |p| p.to_string());
        log!("ssh: connection from {peer}");
        // Nobody wants a session cut off by an idle sleep.
        let hold = power::hold(format!("ssh {peer}")).awake();
        Client { mode: self.mode, channels: HashMap::new(), unclaimed: HashMap::new(), hold }
    }

    fn handle_session_error(&mut self, error: russh::Error) {
        log!("ssh: session error: {error}");
    }
}

enum Chan {
    /// No request yet; whether a pty was asked for.
    Idle { pty: bool },
    Shell(repl::Session),
    Exec { command: String, stdin: Vec<u8> },
}

struct Client {
    mode: Mode,
    channels: HashMap<ChannelId, Chan>,
    /// Channels whose request has not arrived yet. SFTP and `log -f` take
    /// theirs over; everything else drops it, since russh queues every
    /// packet for a live `Channel` and an unread one stalls the session.
    unclaimed: HashMap<ChannelId, Channel<Msg>>,
    hold: power::Hold,
}

fn after(mode: Mode, what: After) {
    match what {
        After::Nothing => {}
        After::Reboot => {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(500)).await;
                control::bail(mode, "reboot requested over ssh");
            });
        }
        After::PowerOff => {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(500)).await;
                control::power_off(mode, "power off requested over ssh");
            });
        }
        After::Suspend(wake) => {
            tokio::spawn(async move {
                // Let the reply reach the client before the link goes down.
                tokio::time::sleep(Duration::from_millis(500)).await;
                power::sleep(wake);
            });
        }
    }
}

/// `log -f`: the recent log, then every new line until the client hangs up.
async fn follow(mut channel: Channel<Msg>) {
    let mut lines = crate::sys::log::subscribe();
    let mut backlog = crate::sys::log::recent(20).join("\n");
    backlog.push('\n');
    if channel.data_bytes(backlog.into_bytes()).await.is_err() {
        return;
    }
    loop {
        tokio::select! {
            line = lines.recv() => match line {
                Ok(line) => {
                    if channel.data_bytes(line.as_bytes().to_vec()).await.is_err() {
                        return;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    let _ = channel.data_bytes(format!("[{n} lines dropped]\n").into_bytes()).await;
                }
                Err(_) => return,
            },
            // EOF only means the client has no stdin to send (ssh -n, or
            // stdin from /dev/null); keep going until the channel closes.
            msg = channel.wait() => match msg {
                Some(russh::ChannelMsg::Close) | None => break,
                _ => {}
            },
        }
    }
    let _ = channel.exit_status(0).await;
    let _ = channel.close().await;
}

impl Client {
    /// Sends what a shell session answered, and ends it if it's over.
    fn answer(&mut self, channel: ChannelId, reply: repl::Reply, session: &mut Session) -> Result<(), russh::Error> {
        if !reply.output.is_empty() {
            session.data(channel, reply.output)?;
        }
        for what in reply.after {
            after(self.mode, what);
        }
        if reply.done {
            self.channels.remove(&channel);
            session.exit_status_request(channel, reply.status)?;
            session.eof(channel)?;
            session.close(channel)?;
        }
        Ok(())
    }

    async fn finish_exec(&self, channel: ChannelId, command: &str, stdin: &[u8], session: &mut Session) -> Result<(), russh::Error> {
        let out = shell::run(command, stdin).await;
        session.data(channel, out.text.into_bytes())?;
        session.exit_status_request(channel, out.status)?;
        session.eof(channel)?;
        session.close(channel)?;
        after(self.mode, out.after);
        Ok(())
    }
}

impl russh::server::Handler for Client {
    type Error = russh::Error;

    async fn auth_publickey_offered(&mut self, _user: &str, offer: PublicKeyOffer<'_>) -> Result<Auth, Self::Error> {
        Ok(if authorized(offer.public_key) { Auth::Accept } else { Auth::reject() })
    }

    async fn auth_publickey(&mut self, user: &str, key: VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        if authorized(key.public_key) {
            log!("ssh: {user} logged in with {}", key.public_key.fingerprint(HashAlg::Sha256));
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), Chan::Idle { pty: false });
        self.unclaimed.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _cols: u32,
        _rows: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some(Chan::Idle { pty }) = self.channels.get_mut(&channel) {
            *pty = true;
        }
        session.channel_success(channel)
    }

    async fn shell_request(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        self.unclaimed.remove(&channel);
        session.channel_success(channel)?;
        // Someone is typing: Wi-Fi power saving would add 100 ms to every key.
        self.hold.set(self.hold.needs() | Needs::LOW_LATENCY);
        let pty = matches!(self.channels.get(&channel), Some(Chan::Idle { pty: true }));
        let term = repl::Session::new(pty);
        let greeting = term.greeting();
        self.channels.insert(channel, Chan::Shell(term));
        session.data(channel, greeting)
    }

    async fn exec_request(&mut self, channel: ChannelId, data: &[u8], session: &mut Session) -> Result<(), Self::Error> {
        let command = String::from_utf8_lossy(data).into_owned();
        let handle = self.unclaimed.remove(&channel);
        session.channel_success(channel)?;
        if shell::wants_follow(&command) {
            self.channels.remove(&channel);
            if let Some(handle) = handle {
                tokio::spawn(follow(handle));
            }
            Ok(())
        } else if shell::wants_stdin(&command) {
            self.channels.insert(channel, Chan::Exec { command, stdin: Vec::new() });
            Ok(())
        } else {
            self.finish_exec(channel, &command, &[], session).await
        }
    }

    async fn data(&mut self, channel: ChannelId, data: &[u8], session: &mut Session) -> Result<(), Self::Error> {
        match self.channels.get_mut(&channel) {
            Some(Chan::Exec { stdin, .. }) => {
                if stdin.len() + data.len() > MAX_STDIN {
                    self.channels.remove(&channel);
                    session.data(channel, b"stdin too large\n".to_vec())?;
                    session.exit_status_request(channel, 1)?;
                    session.close(channel)?;
                } else {
                    stdin.extend_from_slice(data);
                }
            }
            Some(Chan::Shell(term)) => {
                let reply = term.feed(data).await;
                self.answer(channel, reply, session)?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn subsystem_request(&mut self, channel: ChannelId, name: &str, session: &mut Session) -> Result<(), Self::Error> {
        let handle = self.unclaimed.remove(&channel);
        match (name, handle) {
            ("sftp", Some(handle)) => {
                self.channels.remove(&channel);
                session.channel_success(channel)?;
                log!("ssh: sftp session");
                russh_sftp::server::run(handle.into_stream(), sftp::Session::default()).await;
            }
            _ => {
                log!("ssh: unknown subsystem {name:?}");
                session.channel_failure(channel)?;
            }
        }
        Ok(())
    }

    async fn channel_eof(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        match self.channels.get_mut(&channel) {
            Some(Chan::Shell(term)) => {
                let reply = term.eof().await;
                self.answer(channel, reply, session)?;
            }
            Some(Chan::Exec { .. }) => {
                if let Some(Chan::Exec { command, stdin }) = self.channels.remove(&channel) {
                    self.finish_exec(channel, &command, &stdin, session).await?;
                }
            }
            _ => {
                self.channels.remove(&channel);
            }
        }
        Ok(())
    }
}
