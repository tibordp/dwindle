//! SSH server. In the main build, public keys from /var/local/dwindle/authorized_keys
//! (re-read on every attempt), and a password too if one's been set: see [`super::logins`].
//! In recovery, a password for this boot, shown on the panel. This is only the transport:
//! sessions talk to the [`super::shell`], and the `sftp` subsystem serves the filesystem.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::{HashAlg, PrivateKey, PublicKey};
use russh::server::{Auth, ChannelOpenHandle, Msg, PublicKeyOffer, Server as _, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId};
use tokio::net::TcpListener;

use super::shell::{self, After};
use super::{repl, sftp};
use crate::power::{self, Needs};
use crate::service::{self, Exit};
use crate::{log, sys::rng};

const MAX_STDIN: usize = 40 << 20;
#[cfg(feature = "apps")]
const TUNNEL_CONNECT_WITHIN: Duration = Duration::from_secs(10);

/// Who the server is and who may log in, as kept on /var/local: see [`super::logins`].
#[cfg(feature = "persistence")]
mod identity {
    use russh::keys::ssh_key::LineEnding;

    use super::*;
    use crate::admin::logins::{self, Checked};

    const HOST_KEY: &str = "/var/local/dwindle/ssh_host_ed25519_key";

    pub const METHODS: &[russh::MethodKind] = &[russh::MethodKind::PublicKey, russh::MethodKind::Password];

    /// Not that, but what may be tried, as things are now: a password only while there is
    /// one, so that a client doesn't ask for one there's no point in giving, and again after a
    /// wrong one, as slowly as [`logins`] makes it.
    pub fn reject() -> Auth {
        let methods = if logins::has_password() { METHODS } else { &METHODS[..1] };
        Auth::Reject { proceed_with_methods: Some(russh::MethodSet::from(methods)), partial_success: false }
    }

    /// The host key's fingerprint, for checking what a client is shown the first time: there
    /// even while SSH is off, once the key's been made.
    pub fn host_fingerprint() -> Option<String> {
        static KNOWN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        if let Some(known) = KNOWN.get() {
            return Some(known.clone());
        }
        let key = PrivateKey::read_openssh_file(HOST_KEY).ok()?;
        Some(KNOWN.get_or_init(|| key.public_key().fingerprint(HashAlg::Sha256).to_string()).clone())
    }

    pub fn host_key() -> io::Result<PrivateKey> {
        if let Ok(key) = PrivateKey::read_openssh_file(HOST_KEY) {
            return Ok(key);
        }
        let key = new_host_key()?;
        let pem = key.to_openssh(LineEnding::LF).map_err(io::Error::other)?;
        crate::sys::write_atomic(std::path::Path::new(HOST_KEY), pem.as_bytes(), 0o600)?;
        log!("ssh: generated host key {}", key.public_key().fingerprint(HashAlg::Sha256));
        Ok(key)
    }

    pub fn authorized(key: &PublicKey) -> bool {
        logins::authorized(key)
    }

    pub async fn password_ok(given: &str, peer: &str) -> bool {
        match logins::check_password(given).await {
            Checked::Right => true,
            Checked::Wrong => {
                log!("ssh: the wrong password from {peer}");
                false
            }
            Checked::LockedOut => {
                log!("ssh: a password from {peer} while locked out after wrong ones");
                false
            }
            Checked::NoPassword => false,
        }
    }
}

/// Who the server is and who may log in, with nothing kept anywhere: a host
/// key for this boot, and a password for this boot that the panel shows, so
/// knowing it means being there.
#[cfg(not(feature = "persistence"))]
mod identity {
    use std::sync::LazyLock;

    use super::*;

    pub const METHODS: &[russh::MethodKind] = &[russh::MethodKind::Password];

    /// As russh does: a wrong password is the last for that connection.
    pub fn reject() -> Auth {
        Auth::reject()
    }

    /// Easy to read off a screen and type: no 0, O, 1, l or I.
    const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";

    static PASSWORD: LazyLock<String> = LazyLock::new(|| {
        let mut bytes = [0u8; 10];
        if let Err(e) = rng::read_urandom(&mut bytes) {
            log!("ssh: no randomness for a password: {e}");
        }
        bytes.iter().map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char).collect()
    });

    pub fn password() -> &'static str {
        &PASSWORD
    }

    pub fn host_key() -> io::Result<PrivateKey> {
        new_host_key()
    }

    pub fn authorized(_: &PublicKey) -> bool {
        false
    }

    pub async fn password_ok(given: &str, _peer: &str) -> bool {
        let want = password().as_bytes();
        given.len() == want.len() && given.bytes().zip(want).fold(0, |acc, (a, b)| acc | (a ^ b)) == 0
    }
}

#[cfg(not(feature = "persistence"))]
pub use identity::password;
#[cfg(feature = "persistence")]
pub use identity::host_fingerprint;

fn new_host_key() -> io::Result<PrivateKey> {
    let mut seed = [0u8; 32];
    rng::read_urandom(&mut seed)?;
    Ok(PrivateKey::from(Ed25519Keypair::from_seed(&seed)))
}

pub async fn serve(port: u16) -> io::Result<()> {
    let config = Arc::new(russh::server::Config {
        keys: vec![identity::host_key()?],
        methods: russh::MethodSet::from(identity::METHODS),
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
    let mut clients = Server;
    let server = clients.run_on_socket(config, &listener);
    let _off = TurnedOff(server.handle());
    server.await
}

/// Whether to listen at all: in the main build, unless it's been turned off, when the shell
/// is still there on a USB serial port, and in recovery. Recovery always listens.
pub fn state() -> Option<()> {
    #[cfg(feature = "persistence")]
    return crate::settings::get(&crate::settings::keys::SSH_ENABLED).then_some(());
    #[cfg(not(feature = "persistence"))]
    Some(())
}

/// Says why to whoever's connected when the service stops, which ends their sessions with it:
/// off means nobody's in.
struct TurnedOff(russh::server::RunningServerHandle);

impl Drop for TurnedOff {
    fn drop(&mut self) {
        log!("ssh: stopped listening, and ended every session");
        self.0.shutdown("SSH has been turned off on this Kindle".to_owned());
    }
}

#[derive(Clone)]
struct Server;

impl russh::server::Server for Server {
    type Handler = Client;

    fn new_client(&mut self, peer: Option<SocketAddr>) -> Client {
        let peer = peer.map_or("?".into(), |p| p.to_string());
        log!("ssh: connection from {peer}");
        // Nobody wants a session cut off by an idle sleep.
        let hold = power::hold(format!("ssh {peer}")).awake();
        Client { peer, channels: HashMap::new(), unclaimed: HashMap::new(), hold }
    }

    fn handle_session_error(&mut self, error: russh::Error) {
        log!("ssh: session error: {error}");
    }
}

/// How much of a file `cat` reads at a time.
const SEND_FILE_CHUNK: usize = 32 * 1024;

enum Chan {
    /// No request yet; whether a pty was asked for.
    Idle { pty: bool },
    Shell(repl::Session),
    Exec { command: String, stdin: Vec<u8> },
}

struct Client {
    peer: String,
    channels: HashMap<ChannelId, Chan>,
    /// Channels whose request has not arrived yet. SFTP, `log -f` and `cat` take
    /// theirs over; everything else drops it, since russh queues every
    /// packet for a live `Channel` and an unread one stalls the session.
    unclaimed: HashMap<ChannelId, Channel<Msg>>,
    hold: power::Hold,
}

pub(super) fn after(what: After) {
    match what {
        After::Nothing => {}
        After::Reboot => {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(500)).await;
                tokio::task::spawn_blocking(|| service::shutdown(Exit::Reboot, "reboot requested from the shell"));
            });
        }
        #[cfg(feature = "kexec")]
        After::Kexec => {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(500)).await;
                tokio::task::spawn_blocking(|| service::shutdown(Exit::Kexec, "kexec requested from the shell"));
            });
        }
        After::PowerOff => {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(500)).await;
                tokio::task::spawn_blocking(|| service::shutdown(Exit::PowerOff, "power off requested from the shell"));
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

/// `cat PATH`: the file as it's read, only as fast as the client takes it, so
/// that its size doesn't matter, until the end or the client hanging up.
async fn send_file(channel: Channel<Msg>, path: String) {
    let (mut incoming, outgoing) = channel.split();
    let copied = async {
        let file = tokio::fs::File::open(&path).await?;
        let mut file = tokio::io::BufReader::with_capacity(SEND_FILE_CHUNK, file);
        tokio::io::copy_buf(&mut file, &mut outgoing.make_writer()).await
    };
    let hung_up = async {
        while let Some(msg) = incoming.wait().await {
            if matches!(msg, russh::ChannelMsg::Close) {
                break;
            }
        }
    };
    let status = tokio::select! {
        copied = copied => match copied {
            Ok(_) => 0,
            Err(e) => {
                let _ = outgoing.extended_data_bytes(1, format!("cat: {e}\n").into_bytes()).await;
                1
            }
        },
        () = hung_up => return,
    };
    let _ = outgoing.exit_status(status).await;
    let _ = outgoing.eof().await;
    let _ = outgoing.close().await;
}

impl Client {
    /// Sends what a shell session answered, and ends it if it's over.
    fn answer(&mut self, channel: ChannelId, reply: repl::Reply, session: &mut Session) -> Result<(), russh::Error> {
        if !reply.output.is_empty() {
            session.data(channel, reply.output)?;
        }
        for what in reply.after {
            after(what);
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
        session.data(channel, out.bytes)?;
        session.exit_status_request(channel, out.status)?;
        session.eof(channel)?;
        session.close(channel)?;
        after(out.after);
        Ok(())
    }
}

impl russh::server::Handler for Client {
    type Error = russh::Error;

    /// What a client asks first, to hear what it may try.
    async fn auth_none(&mut self, _user: &str) -> Result<Auth, Self::Error> {
        Ok(identity::reject())
    }

    async fn auth_publickey_offered(&mut self, _user: &str, offer: PublicKeyOffer<'_>) -> Result<Auth, Self::Error> {
        Ok(if identity::authorized(offer.public_key) { Auth::Accept } else { identity::reject() })
    }

    async fn auth_publickey(&mut self, user: &str, key: VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        if identity::authorized(key.public_key) {
            log!("ssh: {user} logged in with {}", key.public_key.fingerprint(HashAlg::Sha256));
            Ok(Auth::Accept)
        } else {
            Ok(identity::reject())
        }
    }

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        if identity::password_ok(password, &self.peer).await {
            log!("ssh: {user} logged in with the password");
            Ok(Auth::Accept)
        } else {
            Ok(identity::reject())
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

    /// `ssh -L`: a connection from here to wherever's asked, for someone who could do as
    /// much with the shell anyway. The channel is only accepted once that's connected, so
    /// that a client hears it if it can't.
    #[cfg(feature = "apps")]
    #[allow(clippy::too_many_arguments)]
    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        let host = host_to_connect.to_owned();
        let Ok(port) = u16::try_from(port_to_connect) else {
            reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
            return Ok(());
        };
        tokio::spawn(async move {
            let connected = tokio::time::timeout(TUNNEL_CONNECT_WITHIN, tokio::net::TcpStream::connect((host.as_str(), port))).await;
            let mut target = match connected {
                Ok(Ok(target)) => target,
                Ok(Err(e)) => {
                    log!("ssh: tunnel to {host}:{port}: {e}");
                    reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
                    return;
                }
                Err(_) => {
                    log!("ssh: tunnel to {host}:{port}: it took too long");
                    reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
                    return;
                }
            };
            reply.accept().await;
            // It's over when either end is, and that's all there is to say.
            let _ = tokio::io::copy_bidirectional(&mut channel.into_stream(), &mut target).await;
        });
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
        let pty = matches!(self.channels.get(&channel), Some(Chan::Idle { pty: true }));
        if pty && shell::wants_raw_stdout(&command) {
            self.channels.remove(&channel);
            session.data(channel, format!("{command}: that's an image, for a file or a pipe: run it without a terminal\n").into_bytes())?;
            session.exit_status_request(channel, 1)?;
            session.eof(channel)?;
            session.close(channel)
        } else if shell::wants_follow(&command) {
            self.channels.remove(&channel);
            if let Some(handle) = handle {
                tokio::spawn(follow(handle));
            }
            Ok(())
        } else if let Some(path) = shell::file_to_send(&command) {
            self.channels.remove(&channel);
            log!("shell: {command}");
            if let Some(handle) = handle {
                tokio::spawn(send_file(handle, path));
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
