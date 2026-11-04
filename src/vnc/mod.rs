//! The screen for anything on the network that speaks VNC: it sees what's on the panel, and
//! its pointer is a finger and its keyboard a keyboard. It's off unless turned on in Settings,
//! and asks for a password if it's been given one.
//!
//! VNC's password check is weak and nothing it sends is encrypted. There's nothing to do
//! about that and still be VNC, which is what it says in Settings, but guessing can be slowed
//! down. What comes before the password is checked is anyone's, so it's limited in time.
//! Nothing here costs anything while it's off, and while nobody's connected it costs a copy
//! of the screen being kept up.

mod rfb;

use std::io;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dwindle_ui::geom::Rect;
use dwindle_ui::input::{KeyEvent, Modifiers};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, mpsc};

use self::rfb::{Encoding, PixelFormat};
use crate::changes::{self, Change};
use crate::net::mdns::{self, Service};
use crate::power::{self, Hold};
use crate::settings::{self, keys};
use crate::sys::rng;
use crate::ui::touch::Phase;
use crate::ui::{self, Mirror};
use crate::{log, net};

const PORT: u16 = 5900;
const MOST_CONNECTIONS: usize = 4;
/// To get as far as having a password checked, before which nothing's held for anyone.
const HANDSHAKE_WITHIN: Duration = Duration::from_secs(30);
/// A client that's stopped taking updates is gone, as far as this goes.
const WRITE_WITHIN: Duration = Duration::from_secs(60);
const MOST_ENCODINGS: usize = 64;
/// What's kept of what a client lists, and what it's allowed to paste at it.
const MOST_CUT_TEXT: u32 = 1 << 20;
/// How long a wrong password takes, and the longest anyone waits after several.
const WRONG_PASSWORD: Duration = Duration::from_secs(1);
const MOST_LOCKED_OUT: Duration = Duration::from_secs(60);

const SECURITY_NONE: u8 = 1;
const SECURITY_VNC: u8 = 2;
const RESULT_OK: u32 = 0;
const RESULT_FAILED: u32 = 1;

/// How many are connected.
static CLIENTS: AtomicUsize = AtomicUsize::new(0);

pub fn clients() -> usize {
    CLIENTS.load(Ordering::Relaxed)
}

/// Counts as connected until it's dropped.
struct Connected;

impl Connected {
    fn new() -> Connected {
        CLIENTS.fetch_add(1, Ordering::Relaxed);
        changes::notify(Change::Services);
        Connected
    }
}

impl Drop for Connected {
    fn drop(&mut self) {
        CLIENTS.fetch_sub(1, Ordering::Relaxed);
        changes::notify(Change::Services);
    }
}

/// What it depends on: being on, with this password if there is one, under this name, and
/// whether it's only for here.
pub fn state() -> Option<(String, String, bool)> {
    settings::get(&keys::VNC_ENABLED).then(|| (settings::get(&keys::VNC_PASSWORD).0.into_owned(), net::hostname(), settings::get(&keys::VNC_LOCAL_ONLY)))
}

/// Answers until this is dropped: on all interfaces, or only on this Kindle itself, for an
/// SSH tunnel to get to, in which case there's nothing to tell the network about.
pub async fn serve((password, name, local_only): (String, String, bool)) -> io::Result<()> {
    let address = if local_only { Ipv4Addr::LOCALHOST } else { Ipv4Addr::UNSPECIFIED };
    let listener = TcpListener::bind((address, PORT)).await?;
    let mirror = ui::mirror().await?;
    let _advertised = (!local_only).then(|| mdns::advertise(Service { instance: name.clone(), kind: "_rfb._tcp", subtypes: &[], port: PORT, txt: Vec::new() }));
    log!("vnc: listening on {address}, port {PORT}");
    let shared = Arc::new(Shared { password, name, mirror, attempts: Mutex::new(Attempts::default()) });
    accept(listener, shared, &ON_THE_SCREEN).await
}

/// Takes connections until this is dropped, and they go with it: turning it off or changing
/// the password has to mean that whoever's connected isn't any more.
async fn accept(listener: TcpListener, shared: Arc<Shared>, input: &'static Input) -> io::Result<()> {
    let slots = Arc::new(Semaphore::new(MOST_CONNECTIONS));
    let mut connections = tokio::task::JoinSet::new();
    loop {
        let (stream, from) = tokio::select! {
            accepted = listener.accept() => accepted?,
            Some(_) = connections.join_next() => continue,
        };
        let Ok(slot) = slots.clone().try_acquire_owned() else { continue };
        let shared = shared.clone();
        connections.spawn(async move {
            let _slot = slot;
            let _connected = Connected::new();
            match connection(stream, &shared, input, from).await {
                Ok(Some(())) => log!("vnc: {from} left"),
                // It got no further than knocking: a client looking around does that many
                // times a second, and every line logged is a write to the eMMC.
                Ok(None) => {}
                Err(e) => log!("vnc: {from}: {e}"),
            }
        });
    }
}

struct Shared {
    password: String,
    name: String,
    mirror: Arc<Mirror>,
    attempts: Mutex<Attempts>,
}

/// Where what comes from a client goes: elsewhere when tested.
struct Input {
    touch: fn(Phase, i32, i32),
    key: fn(KeyEvent),
    /// Keeps the system up while someone's there, as a session over SSH does.
    awake: fn() -> Option<Hold>,
}

static ON_THE_SCREEN: Input = Input { touch: ui::remote_touch, key: ui::remote_key, awake: || Some(power::hold("vnc").awake().low_latency()) };

/// How wrong passwords have been going, for everyone at once: guessing shouldn't be sped up
/// by connecting more.
#[derive(Default)]
struct Attempts {
    failures: u32,
    locked_until: Option<Instant>,
}

impl Attempts {
    fn locked(&self, now: Instant) -> bool {
        self.locked_until.is_some_and(|until| now < until)
    }

    fn failed(&mut self, now: Instant) {
        self.failures = self.failures.saturating_add(1);
        let wait = Duration::from_secs(1u64 << self.failures.min(16)).min(MOST_LOCKED_OUT);
        self.locked_until = Some(now + wait);
    }

    fn succeeded(&mut self) {
        *self = Attempts::default();
    }
}

fn bad(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.into())
}

/// Which of the protocol's versions a client said it is: their minor numbers, which is
/// all that differs here. Anything newer than known is taken as the newest.
fn minor_version(said: &[u8; 12]) -> Option<u32> {
    let text = std::str::from_utf8(said).ok()?;
    let rest = text.strip_prefix("RFB 003.")?.strip_suffix('\n')?;
    let minor: u32 = rest.parse().ok()?;
    match minor {
        8.. => Some(8),
        7 => Some(7),
        3..=6 => Some(3),
        _ => None,
    }
}

/// The handshake, up to and including the password. It says whether that was right, having
/// told the client; there's nothing more to do if it wasn't.
async fn authenticate<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S, shared: &Shared, challenge: [u8; 16]) -> io::Result<bool> {
    stream.write_all(b"RFB 003.008\n").await?;
    let mut said = [0u8; 12];
    stream.read_exact(&mut said).await?;
    let minor = minor_version(&said).ok_or_else(|| bad("a version that isn't one"))?;
    let security = if shared.password.is_empty() { SECURITY_NONE } else { SECURITY_VNC };
    if minor == 3 {
        stream.write_all(&u32::from(security).to_be_bytes()).await?;
    } else {
        stream.write_all(&[1, security]).await?;
        if stream.read_u8().await? != security {
            return Err(bad("it wants another kind of security"));
        }
    }
    if security == SECURITY_NONE {
        // Only the newest version says how that went, when nothing was asked.
        if minor >= 8 {
            stream.write_all(&RESULT_OK.to_be_bytes()).await?;
        }
        return Ok(true);
    }
    stream.write_all(&challenge).await?;
    let mut answer = [0u8; 16];
    stream.read_exact(&mut answer).await?;

    let right = rfb::same(&answer, &rfb::response(&shared.password, &challenge));
    let now = Instant::now();
    let allowed = {
        let mut attempts = shared.attempts.lock().unwrap_or_else(|e| e.into_inner());
        let allowed = right && !attempts.locked(now);
        if allowed {
            attempts.succeeded();
        } else if !attempts.locked(now) {
            attempts.failed(now);
        }
        allowed
    };
    if allowed {
        stream.write_all(&RESULT_OK.to_be_bytes()).await?;
        return Ok(true);
    }
    tokio::time::sleep(WRONG_PASSWORD).await;
    stream.write_all(&RESULT_FAILED.to_be_bytes()).await?;
    if minor >= 8 {
        let why = b"That's not the password, or there have been too many wrong ones lately.";
        stream.write_all(&(why.len() as u32).to_be_bytes()).await?;
        stream.write_all(why).await?;
    }
    Ok(false)
}

/// What's asked of the part sending updates.
enum Asked {
    Format(PixelFormat),
    Encodings(Vec<i32>),
    Update { incremental: bool, rect: Rect },
}

/// One client, until it goes.
async fn connection<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(mut stream: S, shared: &Shared, input: &'static Input, from: std::net::SocketAddr) -> io::Result<Option<()>> {
    let mut challenge = [0u8; 16];
    rng::read_urandom(&mut challenge)?;
    let (width, height) = shared.mirror.size();
    let handshake = async {
        if !authenticate(&mut stream, shared, challenge).await? {
            return Ok::<_, io::Error>(false);
        }
        let _shared_flag = stream.read_u8().await?;
        stream.write_all(&(width as u16).to_be_bytes()).await?;
        stream.write_all(&(height as u16).to_be_bytes()).await?;
        stream.write_all(&PixelFormat::default().encode()).await?;
        stream.write_all(&(shared.name.len() as u32).to_be_bytes()).await?;
        stream.write_all(shared.name.as_bytes()).await?;
        Ok(true)
    };
    let allowed = match tokio::time::timeout(HANDSHAKE_WITHIN, handshake).await {
        Err(_) => return Ok(None),
        Ok(Err(e)) if e.kind() == io::ErrorKind::UnexpectedEof || e.kind() == io::ErrorKind::ConnectionReset => return Ok(None),
        Ok(result) => result?,
    };
    if !allowed {
        return Err(bad("the wrong password"));
    }
    log!("vnc: {from} connected");
    let _awake = (input.awake)();
    let (reader, writer) = tokio::io::split(stream);
    let (asked_tx, asked_rx) = mpsc::channel(32);
    let turned = Arc::new(AtomicBool::new(false));
    let reading = tokio::spawn(read_client(reader, (width, height), turned.clone(), asked_tx, input));
    let _stop_reading = AbortOnDrop(reading);
    send_updates(writer, shared, (width, height), turned, asked_rx).await.map(Some)
}

struct AbortOnDrop(tokio::task::JoinHandle<io::Result<()>>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// `rect` of as much as is on a screen this big.
fn on_screen(rect: Rect, (width, height): (i32, i32)) -> Rect {
    rect.intersect(&Rect::new(0, 0, width, height))
}

/// Sends what's changed, each time the client's asked for that. It's asked for one update at
/// a time, so one that can't keep up gets what's changed all at once, not a backlog.
///
/// What's showing may be meant to be seen on its side, and a client that can take a change of
/// size then sees it that way, which `turned` says for what's reading its pointer. What's
/// changed is always kept track of as it is on the screen.
async fn send_updates<W: AsyncWrite + Unpin>(mut writer: W, shared: &Shared, screen: (i32, i32), turned: Arc<AtomicBool>, mut asked: mpsc::Receiver<Asked>) -> io::Result<()> {
    let watcher = shared.mirror.watch();
    let mut table = PixelFormat::default().table();
    let mut encoding = Encoding::Raw;
    let mut stream = rfb::Stream::default();
    let mut can_resize = false;
    let mut wanted = false;
    let all = Rect::new(0, 0, screen.0, screen.1);
    loop {
        tokio::select! {
            got = asked.recv() => match got {
                None => return Ok(()),
                Some(Asked::Format(format)) => {
                    table = format.table();
                    if format.wants_colour_map() {
                        write(&mut writer, &rfb::grey_colour_map()).await?;
                    }
                    watcher.mark(all);
                }
                Some(Asked::Encodings(offered)) => {
                    encoding = rfb::choose_encoding(&offered);
                    can_resize = rfb::can_resize(&offered);
                }
                Some(Asked::Update { incremental, rect }) => {
                    wanted = true;
                    if !incremental {
                        let rect = if turned.load(Ordering::SeqCst) { rfb::from_landscape(on_screen(rect, (screen.1, screen.0)), screen.1) } else { on_screen(rect, screen) };
                        if !rect.is_empty() {
                            watcher.mark(rect);
                        }
                    }
                }
            },
            () = watcher.changed.notified(), if wanted => {
                let turn = can_resize && shared.mirror.is_landscape();
                if turn != turned.swap(turn, Ordering::SeqCst) {
                    // All it can do next is ask for what's there, at the new size.
                    let (width, height) = if turn { (screen.1, screen.0) } else { screen };
                    write(&mut writer, &rfb::resized(width, height)).await?;
                    wanted = false;
                    watcher.mark(all);
                    continue;
                }
                let rects: Vec<(Rect, Vec<u8>)> = watcher
                    .take()
                    .into_iter()
                    .map(|r| on_screen(r, screen))
                    .filter(|r| !r.is_empty())
                    .map(|r| {
                        if turn {
                            let turned_rect = rfb::to_landscape(r, screen.1);
                            (turned_rect, shared.mirror.pixels_landscape(turned_rect))
                        } else {
                            (r, shared.mirror.pixels(r))
                        }
                    })
                    .collect();
                if !rects.is_empty() {
                    wanted = false;
                    let update = tokio::task::block_in_place(|| rfb::update(&rects, encoding, &table, &mut stream));
                    write(&mut writer, &update).await?;
                }
            }
        }
    }
}

async fn write<W: AsyncWrite + Unpin>(writer: &mut W, bytes: &[u8]) -> io::Result<()> {
    match tokio::time::timeout(WRITE_WITHIN, writer.write_all(bytes)).await {
        Ok(result) => result,
        Err(_) => Err(bad("it stopped taking updates")),
    }
}

/// A pointer, as a finger: down while its first button is.
struct Pointer {
    touch: fn(Phase, i32, i32),
    down: Option<(i32, i32)>,
}

impl Pointer {
    fn event(&mut self, pressed: bool, x: i32, y: i32) {
        match (self.down, pressed) {
            (None, true) => (self.touch)(Phase::Down, x, y),
            (Some(at), true) if at != (x, y) => (self.touch)(Phase::Move, x, y),
            (Some(_), false) => (self.touch)(Phase::Up, x, y),
            _ => {}
        }
        self.down = pressed.then_some((x, y));
    }
}

impl Drop for Pointer {
    /// A client going away mid-press shouldn't leave a finger on the screen.
    fn drop(&mut self) {
        if let Some((x, y)) = self.down {
            (self.touch)(Phase::Up, x, y);
        }
    }
}

/// What a client says, until it's gone. Everything here has come from whoever knew the
/// password, which still isn't a reason to trust the numbers.
async fn read_client<R: AsyncRead + Unpin>(mut reader: R, (width, height): (i32, i32), turned: Arc<AtomicBool>, asked: mpsc::Sender<Asked>, input: &Input) -> io::Result<()> {
    let mut pointer = Pointer { touch: input.touch, down: None };
    let mut modifiers = Modifiers::default();
    loop {
        let kind = match reader.read_u8().await {
            Ok(kind) => kind,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e),
        };
        let wanted = match kind {
            0 => {
                let mut bytes = [0u8; 19];
                reader.read_exact(&mut bytes).await?;
                let mut format = [0u8; 16];
                format.copy_from_slice(&bytes[3..]);
                Some(Asked::Format(PixelFormat::parse(&format).ok_or_else(|| bad("a pixel format that can't be done"))?))
            }
            2 => {
                let _padding = reader.read_u8().await?;
                let count = usize::from(reader.read_u16().await?);
                let mut offered = Vec::with_capacity(count.min(MOST_ENCODINGS));
                for _ in 0..count {
                    let encoding = reader.read_i32().await?;
                    if offered.len() < MOST_ENCODINGS {
                        offered.push(encoding);
                    }
                }
                Some(Asked::Encodings(offered))
            }
            3 => {
                let incremental = reader.read_u8().await? != 0;
                let (x, y, w, h) = (reader.read_u16().await?, reader.read_u16().await?, reader.read_u16().await?, reader.read_u16().await?);
                Some(Asked::Update { incremental, rect: Rect::new(x.into(), y.into(), w.into(), h.into()) })
            }
            4 => {
                let down = reader.read_u8().await? != 0;
                let _padding = reader.read_u16().await?;
                let keysym = reader.read_u32().await?;
                if let Some(key) = rfb::key_event(keysym, down, &mut modifiers) {
                    (input.key)(key);
                }
                None
            }
            5 => {
                let buttons = reader.read_u8().await?;
                let (x, y) = (i32::from(reader.read_u16().await?), i32::from(reader.read_u16().await?));
                let (x, y) = if turned.load(Ordering::SeqCst) { (y.min(width - 1), height - 1 - x.min(height - 1)) } else { (x.min(width - 1), y.min(height - 1)) };
                pointer.event(buttons & 1 != 0, x, y);
                None
            }
            6 => {
                let mut padding = [0u8; 3];
                reader.read_exact(&mut padding).await?;
                let length = reader.read_u32().await?;
                if length > MOST_CUT_TEXT {
                    return Err(bad("too much text to paste"));
                }
                let copied = tokio::io::copy(&mut (&mut reader).take(u64::from(length)), &mut tokio::io::sink()).await?;
                if copied < u64::from(length) {
                    return Ok(());
                }
                None
            }
            other => return Err(bad(format!("a message of type {other}"))),
        };
        if let Some(wanted) = wanted {
            if asked.send(wanted).await.is_err() {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use dwindle_ui::surface::Surface;
    use tokio::io::DuplexStream;

    use super::*;

    const PASSWORD: &str = "secret";

    fn shared() -> Arc<Shared> {
        let mut screen = Surface::new(40, 30, 255);
        screen.pixels[0] = 7;
        Arc::new(Shared { password: PASSWORD.into(), name: "dwindle".into(), mirror: Arc::new(Mirror::new(screen)), attempts: Mutex::new(Attempts::default()) })
    }

    static TOUCHES: Mutex<Vec<(u8, i32, i32)>> = Mutex::new(Vec::new());
    static KEYS: AtomicU32 = AtomicU32::new(0);

    static FOR_TESTS: Input = Input {
        touch: |phase, x, y| {
            let kind = match phase {
                Phase::Down => 0,
                Phase::Move => 1,
                Phase::Up => 2,
            };
            TOUCHES.lock().unwrap().push((kind, x, y));
        },
        key: |_| {
            KEYS.fetch_add(1, Ordering::SeqCst);
        },
        awake: || None,
    };

    fn start(shared: &Arc<Shared>) -> DuplexStream {
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        let shared = shared.clone();
        tokio::spawn(async move {
            let _ = connection(theirs, &shared, &FOR_TESTS, "127.0.0.1:1".parse().unwrap()).await;
        });
        ours
    }

    /// The handshake as a client does it, up to the result.
    async fn log_in(client: &mut DuplexStream, version: &[u8; 12], password: &str) -> u32 {
        let mut said = [0u8; 12];
        client.read_exact(&mut said).await.unwrap();
        assert_eq!(&said, b"RFB 003.008\n");
        client.write_all(version).await.unwrap();
        if version == b"RFB 003.003\n" {
            assert_eq!(client.read_u32().await.unwrap(), u32::from(SECURITY_VNC));
        } else {
            let mut offered = [0u8; 2];
            client.read_exact(&mut offered).await.unwrap();
            assert_eq!(offered, [1, SECURITY_VNC]);
            client.write_all(&[SECURITY_VNC]).await.unwrap();
        }
        let mut challenge = [0u8; 16];
        client.read_exact(&mut challenge).await.unwrap();
        client.write_all(&rfb::response(password, &challenge)).await.unwrap();
        client.read_u32().await.unwrap()
    }

    /// As far as being able to ask for things.
    async fn connected(shared: &Arc<Shared>) -> DuplexStream {
        let mut client = start(shared);
        assert_eq!(log_in(&mut client, b"RFB 003.008\n", PASSWORD).await, RESULT_OK);
        client.write_all(&[1]).await.unwrap();
        assert_eq!((client.read_u16().await.unwrap(), client.read_u16().await.unwrap()), (40, 30));
        let mut format = [0u8; 16];
        client.read_exact(&mut format).await.unwrap();
        assert_eq!(PixelFormat::parse(&format), Some(PixelFormat::default()));
        let length = client.read_u32().await.unwrap();
        let mut name = vec![0; length as usize];
        client.read_exact(&mut name).await.unwrap();
        assert_eq!(name, b"dwindle");
        client
    }

    async fn ask_for_update(client: &mut DuplexStream, incremental: bool) {
        let mut message = vec![3, u8::from(incremental), 0, 0, 0, 0];
        message.extend_from_slice(&[0, 40, 0, 30]);
        client.write_all(&message).await.unwrap();
    }

    /// One update of one or more raw rectangles, as (rect, BGRX bytes).
    async fn read_update(client: &mut DuplexStream) -> Vec<(u16, u16, u16, u16, Vec<u8>)> {
        assert_eq!(client.read_u16().await.unwrap(), 0);
        let count = client.read_u16().await.unwrap();
        let mut rects = Vec::new();
        for _ in 0..count {
            let (x, y, w, h) = (client.read_u16().await.unwrap(), client.read_u16().await.unwrap(), client.read_u16().await.unwrap(), client.read_u16().await.unwrap());
            assert_eq!(client.read_i32().await.unwrap(), 0, "raw");
            let mut pixels = vec![0; usize::from(w) * usize::from(h) * 4];
            client.read_exact(&mut pixels).await.unwrap();
            rects.push((x, y, w, h, pixels));
        }
        rects
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn stopping_hangs_up_on_whoever_is_connected_and_says_no_to_more() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let serving = tokio::spawn(accept(listener, shared(), &FOR_TESTS));
        let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
        let mut said = [0u8; 12];
        client.read_exact(&mut said).await.unwrap();
        serving.abort();
        let _ = serving.await;
        let mut rest = Vec::new();
        let hung_up = tokio::time::timeout(Duration::from_secs(2), client.read_to_end(&mut rest)).await;
        assert!(hung_up.is_ok(), "it's still connected");
        assert!(tokio::net::TcpStream::connect(address).await.is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_right_password_gets_the_screen() {
        let shared = shared();
        let mut client = connected(&shared).await;
        ask_for_update(&mut client, false).await;
        let rects = read_update(&mut client).await;
        assert_eq!(rects.len(), 1);
        let (x, y, w, h, pixels) = &rects[0];
        assert_eq!((*x, *y, *w, *h), (0, 0, 40, 30));
        assert_eq!(pixels[..8], [7, 7, 7, 0, 255, 255, 255, 0]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn with_no_password_anyone_just_gets_the_screen() {
        for (version, says_result) in [(b"RFB 003.008\n", true), (b"RFB 003.007\n", false), (b"RFB 003.003\n", false)] {
            let shared = Arc::new(Shared { password: String::new(), ..Arc::into_inner(shared()).unwrap() });
            let mut client = start(&shared);
            let mut said = [0u8; 12];
            client.read_exact(&mut said).await.unwrap();
            client.write_all(version).await.unwrap();
            if version == b"RFB 003.003\n" {
                assert_eq!(client.read_u32().await.unwrap(), u32::from(SECURITY_NONE));
            } else {
                let mut offered = [0u8; 2];
                client.read_exact(&mut offered).await.unwrap();
                assert_eq!(offered, [1, SECURITY_NONE]);
                client.write_all(&[SECURITY_NONE]).await.unwrap();
            }
            if says_result {
                assert_eq!(client.read_u32().await.unwrap(), RESULT_OK);
            }
            client.write_all(&[1]).await.unwrap();
            assert_eq!((client.read_u16().await.unwrap(), client.read_u16().await.unwrap()), (40, 30), "{version:?}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn with_a_password_it_wont_settle_for_no_security() {
        let shared = shared();
        let mut client = start(&shared);
        let mut said = [0u8; 12];
        client.read_exact(&mut said).await.unwrap();
        client.write_all(b"RFB 003.008\n").await.unwrap();
        let mut offered = [0u8; 2];
        client.read_exact(&mut offered).await.unwrap();
        client.write_all(&[SECURITY_NONE]).await.unwrap();
        let mut rest = Vec::new();
        client.read_to_end(&mut rest).await.unwrap();
        assert!(rest.is_empty(), "nothing for it");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_older_versions_of_the_protocol_get_in_too() {
        for version in [b"RFB 003.003\n", b"RFB 003.007\n", b"RFB 003.889\n"] {
            let shared = shared();
            let mut client = start(&shared);
            assert_eq!(log_in(&mut client, version, PASSWORD).await, RESULT_OK, "{version:?}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_wrong_password_gets_nothing_and_says_why() {
        let shared = shared();
        let mut client = start(&shared);
        assert_eq!(log_in(&mut client, b"RFB 003.008\n", "guess").await, RESULT_FAILED);
        let length = client.read_u32().await.unwrap();
        let mut why = vec![0; length as usize];
        client.read_exact(&mut why).await.unwrap();
        assert!(String::from_utf8(why).unwrap().contains("password"));
        let mut rest = Vec::new();
        assert_eq!(client.read_to_end(&mut rest).await.unwrap(), 0, "and then it's over");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn after_a_wrong_password_even_the_right_one_has_to_wait() {
        let shared = shared();
        let mut client = start(&shared);
        assert_eq!(log_in(&mut client, b"RFB 003.008\n", "guess").await, RESULT_FAILED);
        let mut client = start(&shared);
        assert_eq!(log_in(&mut client, b"RFB 003.008\n", PASSWORD).await, RESULT_FAILED);
    }

    #[test]
    fn lockouts_get_longer_and_stop_getting_longer_and_end() {
        let now = Instant::now();
        let mut attempts = Attempts::default();
        assert!(!attempts.locked(now));
        attempts.failed(now);
        assert!(attempts.locked(now));
        assert!(!attempts.locked(now + Duration::from_secs(3)));
        for _ in 0..40 {
            attempts.failed(now);
        }
        assert!(attempts.locked(now + MOST_LOCKED_OUT - Duration::from_secs(1)));
        assert!(!attempts.locked(now + MOST_LOCKED_OUT));
        attempts.succeeded();
        assert!(!attempts.locked(now));
    }

    #[test]
    fn versions_are_only_what_they_should_be() {
        assert_eq!(minor_version(b"RFB 003.008\n"), Some(8));
        assert_eq!(minor_version(b"RFB 003.889\n"), Some(8));
        assert_eq!(minor_version(b"RFB 003.007\n"), Some(7));
        assert_eq!(minor_version(b"RFB 003.003\n"), Some(3));
        assert_eq!(minor_version(b"RFB 003.001\n"), None);
        assert_eq!(minor_version(b"RFB 004.000\n"), None);
        assert_eq!(minor_version(b"HTTP/1.1 200"), None);
        assert_eq!(minor_version(&[0xff; 12]), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn only_whats_changed_gets_sent_and_only_when_asked() {
        let shared = shared();
        let mut client = connected(&shared).await;
        ask_for_update(&mut client, false).await;
        read_update(&mut client).await;
        // Nothing's asked for yet, so this waits.
        shared.mirror.updated(Rect::new(2, 3, 1, 1), &[9]);
        tokio::time::sleep(Duration::from_millis(50)).await;
        ask_for_update(&mut client, true).await;
        let rects = read_update(&mut client).await;
        let (x, y, w, h, pixels) = &rects[0];
        assert_eq!((*x, *y, *w, *h), (2, 3, 1, 1));
        assert_eq!(pixels[..3], [9, 9, 9]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_client_can_ask_for_hextile_and_for_fewer_bits() {
        let shared = shared();
        let mut client = connected(&shared).await;
        let mut format = vec![0, 0, 0, 0];
        let mut grey = [0u8; 16];
        grey[0] = 8;
        grey[1] = 8;
        format.extend_from_slice(&grey);
        client.write_all(&format).await.unwrap();
        let mut map = vec![0u8; 6 + 256 * 6];
        client.read_exact(&mut map).await.unwrap();
        assert_eq!(map[0], 1, "the colour map it needs");
        client.write_all(&[2, 0, 0, 1, 0, 0, 0, 5]).await.unwrap();
        ask_for_update(&mut client, true).await;
        assert_eq!(client.read_u16().await.unwrap(), 0);
        assert!(client.read_u16().await.unwrap() >= 1);
        let mut rect = [0u8; 8];
        client.read_exact(&mut rect).await.unwrap();
        assert_eq!(client.read_i32().await.unwrap(), 5);
    }

    /// Touches for the test of turning alone, as tests run at the same time.
    static TURNED_TOUCHES: Mutex<Vec<(u8, i32, i32)>> = Mutex::new(Vec::new());

    static FOR_TURNING: Input = Input {
        touch: |phase, x, y| TURNED_TOUCHES.lock().unwrap().push((u8::from(phase == Phase::Up), x, y)),
        key: |_| {},
        awake: || None,
    };

    /// Waits for the screen to change size.
    async fn read_resize(client: &mut DuplexStream) -> (u16, u16) {
        assert_eq!(client.read_u16().await.unwrap(), 0);
        assert_eq!(client.read_u16().await.unwrap(), 1);
        let (x, y) = (client.read_u16().await.unwrap(), client.read_u16().await.unwrap());
        assert_eq!((x, y), (0, 0));
        let size = (client.read_u16().await.unwrap(), client.read_u16().await.unwrap());
        assert_eq!(client.read_i32().await.unwrap(), -223);
        size
    }

    async fn offer(client: &mut DuplexStream, encodings: &[i32]) {
        let mut message = vec![2, 0];
        message.extend_from_slice(&(encodings.len() as u16).to_be_bytes());
        for encoding in encodings {
            message.extend_from_slice(&encoding.to_be_bytes());
        }
        client.write_all(&message).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_landscape_app_turns_the_view_and_the_pointer_and_back() {
        let shared = shared();
        let (mut client, theirs) = tokio::io::duplex(1 << 20);
        let serving = shared.clone();
        tokio::spawn(async move {
            let _ = connection(theirs, &serving, &FOR_TURNING, "127.0.0.1:1".parse().unwrap()).await;
        });
        assert_eq!(log_in(&mut client, b"RFB 003.008\n", PASSWORD).await, RESULT_OK);
        client.write_all(&[1]).await.unwrap();
        let mut init = [0u8; 4 + 16 + 4 + 7];
        client.read_exact(&mut init).await.unwrap();
        offer(&mut client, &[-223, 0]).await;
        ask_for_update(&mut client, false).await;
        read_update(&mut client).await;

        shared.mirror.set_landscape(true);
        ask_for_update(&mut client, true).await;
        assert_eq!(read_resize(&mut client).await, (30, 40));
        let mut full = vec![3, 0, 0, 0, 0, 0];
        full.extend_from_slice(&[0, 30, 0, 40]);
        client.write_all(&full).await.unwrap();
        let rects = read_update(&mut client).await;
        let (_, _, w, h, pixels) = &rects[0];
        assert_eq!((*w, *h), (30, 40));
        // The screen's top left, where the 7 is, is the turned view's top right.
        assert_eq!(pixels[29 * 4..29 * 4 + 3], [7, 7, 7]);
        assert_eq!(pixels[..3], [255, 255, 255]);

        // Its pointer goes the same way: its top right is the screen's top left.
        client.write_all(&[5, 1, 0, 29, 0, 0, 5, 0, 0, 0, 0, 39]).await.unwrap();
        for _ in 0..200 {
            if TURNED_TOUCHES.lock().unwrap().len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(TURNED_TOUCHES.lock().unwrap()[..2], [(0, 0, 0), (1, 39, 29)]);

        // A change on the screen comes out turned too.
        shared.mirror.updated(Rect::new(2, 3, 1, 1), &[9]);
        ask_for_update(&mut client, true).await;
        let rects = read_update(&mut client).await;
        let (x, y, w, h, pixels) = &rects[0];
        assert_eq!((*x, *y, *w, *h), (26, 2, 1, 1));
        assert_eq!(pixels[..3], [9, 9, 9]);

        shared.mirror.set_landscape(false);
        ask_for_update(&mut client, true).await;
        assert_eq!(read_resize(&mut client).await, (40, 30));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_client_that_cant_change_size_stays_as_it_is() {
        let shared = shared();
        let mut client = connected(&shared).await;
        offer(&mut client, &[0]).await;
        ask_for_update(&mut client, false).await;
        read_update(&mut client).await;
        shared.mirror.set_landscape(true);
        ask_for_update(&mut client, true).await;
        let rects = read_update(&mut client).await;
        assert_eq!((rects[0].2, rects[0].3), (40, 30));
    }

    /// Waits for the touches expected, as they come from the other side of a task.
    async fn touches_after(count: usize) -> Vec<(u8, i32, i32)> {
        for _ in 0..200 {
            {
                let touches = TOUCHES.lock().unwrap();
                if touches.len() >= count {
                    return touches.clone();
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        TOUCHES.lock().unwrap().clone()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn its_pointer_is_a_finger_its_keys_are_keys_and_leaving_lifts_the_finger() {
        TOUCHES.lock().unwrap().clear();
        let shared = shared();
        let mut client = connected(&shared).await;
        let pointer = |buttons: u8, x: u16, y: u16| {
            let (x, y) = (x.to_be_bytes(), y.to_be_bytes());
            [5, buttons, x[0], x[1], y[0], y[1]]
        };
        // Moving with nothing held is nothing, then press, drag and let go.
        for message in [pointer(0, 1, 1), pointer(1, 2, 2), pointer(1, 3, 3), pointer(1, 3, 3), pointer(0, 4, 4)] {
            client.write_all(&message).await.unwrap();
        }
        // A press off the edge stays on the screen, and is still down when it leaves.
        client.write_all(&pointer(1, 9999, 9999)).await.unwrap();
        client.write_all(&[4, 1, 0, 0, 0, 0, 0, b'a']).await.unwrap();
        assert_eq!(touches_after(4).await, [(0, 2, 2), (1, 3, 3), (2, 4, 4), (0, 39, 29)]);
        drop(client);
        assert_eq!(touches_after(5).await[4], (2, 39, 29));
        assert!(KEYS.load(Ordering::SeqCst) >= 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn nonsense_ends_it_and_nothing_worse() {
        for bad in [&[99u8][..], &[0, 0, 0, 0, 24, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[6, 0, 0, 0, 0xff, 0xff, 0xff, 0xff]] {
            let shared = shared();
            let mut client = connected(&shared).await;
            client.write_all(bad).await.unwrap();
            let mut rest = Vec::new();
            let read = tokio::time::timeout(Duration::from_secs(2), client.read_to_end(&mut rest)).await;
            assert!(read.is_ok(), "it should have hung up on {bad:?}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn talking_rubbish_before_the_password_gets_nowhere() {
        let shared = shared();
        let mut client = start(&shared);
        let mut said = [0u8; 12];
        client.read_exact(&mut said).await.unwrap();
        client.write_all(b"GET / HTTP/1").await.unwrap();
        let mut rest = Vec::new();
        client.read_to_end(&mut rest).await.unwrap();
        assert!(rest.is_empty());
    }
}
