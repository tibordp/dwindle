//! Setting the clock over the network: SNTP (RFC 4330), one exchange at a time.
//! Asks whatever `/time/server` says once there's a default route, and every
//! few hours after that. Timers run off the time since boot, so a step here
//! doesn't disturb them.

use std::io;
use std::net::SocketAddr;
use std::sync::LazyLock;
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::sync::Notify;

use crate::changes::{self, Change};
use crate::settings::{self, keys};
use crate::sys::{clock, rng};
use crate::{log, net, power};

const PORT: u16 = 123;
/// Seconds from NTP's epoch, 1900, to Unix's.
const UNIX_EPOCH: u64 = 2_208_988_800;
const PACKET: usize = 48;
/// Leap indicator 0, version 4, mode 3: a client.
const REQUEST: u8 = 0x23;
const MODE_SERVER: u8 = 4;
const UNSYNCHRONIZED: u8 = 3;

const ORIGINATE: usize = 24;
const RECEIVE: usize = 32;
const TRANSMIT: usize = 40;

const REPLY_WITHIN: Duration = Duration::from_secs(3);
const LOOKUP_WITHIN: Duration = Duration::from_secs(10);
/// Servers to try out of those a name gives.
const TRIES: usize = 3;
/// A smaller difference isn't worth a step and a write to the RTC.
const WORTH_STEPPING: Duration = Duration::from_millis(500);
const AGAIN_AFTER: Duration = Duration::from_secs(6 * 3600);
const RETRY_FIRST: Duration = Duration::from_secs(60);
const RETRY_AT_MOST: Duration = Duration::from_secs(3600);

/// The server setting changed.
static CHANGED: LazyLock<Notify> = LazyLock::new(Notify::new);

/// Keeps the clock right, for as long as it runs. Lazy timers: being right is no
/// reason to wake up, but it's the first thing to do after a wake.
pub async fn keep_time() {
    settings::watch("/time", || {
        CHANGED.notify_one();
        changes::notify(Change::Time);
    });
    let mut retry = RETRY_FIRST;
    loop {
        let server = settings::get(&keys::TIME_SERVER).0;
        let wait = if server == "off" {
            AGAIN_AFTER
        } else if let Err(e) = net::online(Duration::from_secs(3600)).await {
            log!("sntp: {e}");
            RETRY_FIRST
        } else {
            match sync(&server).await {
                Ok(()) => {
                    retry = RETRY_FIRST;
                    AGAIN_AFTER
                }
                Err(e) => {
                    log!("sntp: {server}: {e}; trying again in {}s", retry.as_secs());
                    let wait = retry;
                    retry = (retry * 2).min(RETRY_AT_MOST);
                    wait
                }
            }
        };
        tokio::select! {
            _ = power::Timer::new("sntp").after(wait) => {}
            () = CHANGED.notified() => {}
        }
    }
}

/// Asks the server's addresses in turn, and sets the clock from the first answer.
async fn sync(server: &str) -> io::Result<()> {
    let lookup = tokio::net::lookup_host((server, PORT));
    let addresses: Vec<SocketAddr> = tokio::time::timeout(LOOKUP_WITHIN, lookup)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "looking up the name timed out"))??
        .filter(SocketAddr::is_ipv4)
        .take(TRIES)
        .collect();
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no IPv4 address");
    for address in addresses {
        match ask(address).await {
            Ok(sample) => {
                apply(sample, address);
                return Ok(());
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn apply(sample: Sample, from: SocketAddr) {
    let off = Duration::from_nanos(sample.offset_nanos.unsigned_abs());
    log!("sntp: {from}: clock is off by {}ms, round trip {}ms", sample.offset_nanos / 1_000_000, sample.delay_nanos / 1_000_000);
    if off < WORTH_STEPPING {
        return;
    }
    let now = clock::now_precise();
    let right = if sample.offset_nanos >= 0 { now + off } else { now.saturating_sub(off) };
    match clock::set_precise(right) {
        Ok(()) => {
            log!("sntp: clock set to {}", clock::format(right.as_secs() as i64));
            changes::notify(Change::Time);
        }
        Err(e) => log!("sntp: setting the clock: {e}"),
    }
}

async fn ask(address: SocketAddr) -> io::Result<Sample> {
    let socket = UdpSocket::bind(("0.0.0.0", 0)).await?;
    socket.connect(address).await?;
    let mut noise = [0u8; 2];
    rng::read_urandom(&mut noise)?;
    // The bottom bits are a few microseconds; as noise, they make a reply hard
    // to forge without having seen the question.
    let t1 = to_ntp(clock::now_precise()) & !0xffff | u16::from_ne_bytes(noise) as u64;
    socket.send(&request(t1)).await?;
    let mut reply = [0u8; PACKET + 64];
    let n = tokio::time::timeout(REPLY_WITHIN, socket.recv(&mut reply))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "no reply"))??;
    let t4 = to_ntp(clock::now_precise());
    read_reply(&reply[..n], t1, t4).map_err(|why| io::Error::new(io::ErrorKind::InvalidData, why))
}

/// Unix time as an NTP timestamp: seconds since 1900, then a binary fraction.
fn to_ntp(unix: Duration) -> u64 {
    let fraction = ((unix.subsec_nanos() as u64) << 32) / 1_000_000_000;
    ((unix.as_secs() + UNIX_EPOCH) << 32) | fraction
}

fn request(t1: u64) -> [u8; PACKET] {
    let mut packet = [0u8; PACKET];
    packet[0] = REQUEST;
    packet[TRANSMIT..TRANSMIT + 8].copy_from_slice(&t1.to_be_bytes());
    packet
}

#[derive(Debug, PartialEq)]
struct Sample {
    /// What to add to the clock to make it right.
    offset_nanos: i64,
    delay_nanos: i64,
}

/// The difference between two timestamps, in nanoseconds. Differences are taken
/// wrapping, so this holds across NTP's rollover in 2036.
fn nanos(a: u64, b: u64) -> i64 {
    ((a.wrapping_sub(b) as i64 as i128 * 1_000_000_000) >> 32) as i64
}

/// Checks a reply to a request sent at `t1` and received at `t4`, and works out
/// how far the clock is off.
fn read_reply(p: &[u8], t1: u64, t4: u64) -> Result<Sample, &'static str> {
    if p.len() < PACKET {
        return Err("reply too short");
    }
    let stamp = |at: usize| u64::from_be_bytes(p[at..at + 8].try_into().unwrap());
    if p[0] & 0x7 != MODE_SERVER {
        return Err("not from a server");
    }
    if p[0] >> 6 == UNSYNCHRONIZED {
        return Err("server isn't synchronized");
    }
    if p[1] == 0 {
        return Err("server says to go away");
    }
    if p[1] > 15 {
        return Err("server's stratum is invalid");
    }
    if stamp(ORIGINATE) != t1 {
        return Err("reply isn't to our request");
    }
    let (t2, t3) = (stamp(RECEIVE), stamp(TRANSMIT));
    if t3 == 0 {
        return Err("reply has no time in it");
    }
    Ok(Sample { offset_nanos: nanos(t2, t1) / 2 + nanos(t3, t4) / 2, delay_nanos: nanos(t4, t1) - nanos(t3, t2) })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: u64 = 1 << 32;
    /// 2026, as NTP has it.
    const T: u64 = (1_793_000_000 + UNIX_EPOCH) << 32;

    fn reply(t1: u64, t2: u64, t3: u64) -> [u8; PACKET] {
        let mut p = [0u8; PACKET];
        p[0] = 0x24;
        p[1] = 2;
        p[ORIGINATE..ORIGINATE + 8].copy_from_slice(&t1.to_be_bytes());
        p[RECEIVE..RECEIVE + 8].copy_from_slice(&t2.to_be_bytes());
        p[TRANSMIT..TRANSMIT + 8].copy_from_slice(&t3.to_be_bytes());
        p
    }

    #[test]
    fn a_request_is_a_client_of_version_4_with_its_time() {
        let p = request(T);
        assert_eq!(p[0], 0x23);
        assert_eq!(p[TRANSMIT..TRANSMIT + 8], T.to_be_bytes());
        assert!(p[1..TRANSMIT].iter().all(|b| *b == 0));
    }

    #[test]
    fn the_unix_epoch_is_where_ntp_says_it_is() {
        assert_eq!(to_ntp(Duration::ZERO), UNIX_EPOCH << 32);
        assert_eq!(to_ntp(Duration::from_millis(1500)), ((UNIX_EPOCH + 1) << 32) | (1 << 31));
    }

    #[test]
    fn a_clock_ten_seconds_slow_is_found_with_the_round_trip_taken_out() {
        // A second out and a second back; the server's clock is 10 s ahead,
        // and it takes half a second to answer.
        let t1 = T;
        let t2 = T + 11 * SECOND;
        let t3 = t2 + SECOND / 2;
        let t4 = T + 2 * SECOND + SECOND / 2;
        let s = read_reply(&reply(t1, t2, t3), t1, t4).unwrap();
        assert_eq!(s.offset_nanos, 10_000_000_000);
        assert_eq!(s.delay_nanos, 2_000_000_000);
    }

    #[test]
    fn a_clock_ahead_comes_out_negative() {
        let s = read_reply(&reply(T, T - 100 * SECOND, T - 100 * SECOND), T, T).unwrap();
        assert_eq!(s.offset_nanos, -100_000_000_000);
    }

    #[test]
    fn it_holds_across_the_rollover_in_2036() {
        let t1 = u64::MAX - 5 * SECOND;
        let t2 = t1.wrapping_add(10 * SECOND);
        let s = read_reply(&reply(t1, t2, t2), t1, t1).unwrap();
        assert_eq!(s.offset_nanos, 10_000_000_000);
    }

    #[test]
    fn replies_not_to_be_believed_are_refused() {
        let good = reply(T, T, T);
        assert!(read_reply(&good, T, T).is_ok());
        assert_eq!(read_reply(&good[..47], T, T), Err("reply too short"));
        assert_eq!(read_reply(&good, T + 1, T), Err("reply isn't to our request"));
        let with = |at: usize, v: u8| {
            let mut p = good;
            p[at] = v;
            p
        };
        assert_eq!(read_reply(&with(0, 0x23), T, T), Err("not from a server"));
        assert_eq!(read_reply(&with(0, 0xe4), T, T), Err("server isn't synchronized"));
        assert_eq!(read_reply(&with(1, 0), T, T), Err("server says to go away"));
        assert_eq!(read_reply(&with(1, 16), T, T), Err("server's stratum is invalid"));
        assert_eq!(read_reply(&reply(T, T, 0), T, T), Err("reply has no time in it"));
    }
}
