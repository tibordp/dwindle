//! The kernel's 802.11 configuration interface, over generic netlink: the
//! few commands a FullMAC station needs (scan, connect, keys) and the
//! events it reports. Values are from `include/uapi/linux/nl80211.h`; the
//! ABI only ever appends, so they hold for this 3.0-era compat-wireless.

use std::io;
use std::time::Duration;

use crate::net::netlink::{Attrs, Message, Parsed, Socket};

pub const CMD_GET_WIPHY: u8 = 1;
pub const CMD_GET_STATION: u8 = 17;
pub const CMD_NEW_KEY: u8 = 11;
pub const CMD_SET_KEY: u8 = 10;
pub const CMD_GET_SCAN: u8 = 32;
pub const CMD_TRIGGER_SCAN: u8 = 33;
pub const CMD_NEW_SCAN_RESULTS: u8 = 34;
pub const CMD_SCAN_ABORTED: u8 = 35;
pub const CMD_AUTHENTICATE: u8 = 37;
pub const CMD_CONNECT: u8 = 46;
pub const CMD_DISCONNECT: u8 = 48;
pub const CMD_SET_POWER_SAVE: u8 = 61;
pub const CMD_EXTERNAL_AUTH: u8 = 127;

const ATTR_WIPHY_NAME: u16 = 2;
const ATTR_IFINDEX: u16 = 3;
const ATTR_MAC: u16 = 6;
const ATTR_KEY_DATA: u16 = 7;
const ATTR_KEY_IDX: u16 = 8;
const ATTR_KEY_CIPHER: u16 = 9;
const ATTR_KEY_SEQ: u16 = 10;
const ATTR_KEY_DEFAULT: u16 = 11;
const ATTR_STA_INFO: u16 = 21;
const ATTR_WIPHY_FREQ: u16 = 38;
const ATTR_IE: u16 = 42;
const ATTR_MAX_NUM_SCAN_SSIDS: u16 = 43;
const ATTR_SCAN_SSIDS: u16 = 45;
const ATTR_BSS: u16 = 47;
const ATTR_SUPPORTED_COMMANDS: u16 = 50;
const ATTR_SSID: u16 = 52;
const ATTR_AUTH_TYPE: u16 = 53;
const ATTR_REASON_CODE: u16 = 54;
const ATTR_KEY_TYPE: u16 = 55;
const ATTR_CIPHER_SUITES: u16 = 57;
const ATTR_TIMED_OUT: u16 = 65;
const ATTR_PRIVACY: u16 = 70;
const ATTR_DISCONNECTED_BY_AP: u16 = 71;
const ATTR_STATUS_CODE: u16 = 72;
const ATTR_CIPHER_SUITES_PAIRWISE: u16 = 73;
const ATTR_CIPHER_SUITE_GROUP: u16 = 74;
const ATTR_WPA_VERSIONS: u16 = 75;
const ATTR_AKM_SUITES: u16 = 76;
const ATTR_PS_STATE: u16 = 93;
const ATTR_FEATURE_FLAGS: u16 = 143;

const BSS_BSSID: u16 = 1;
const BSS_FREQUENCY: u16 = 2;
const BSS_CAPABILITY: u16 = 5;
const BSS_INFORMATION_ELEMENTS: u16 = 6;
const BSS_SIGNAL_MBM: u16 = 7;
const BSS_STATUS: u16 = 9;
const BSS_SEEN_MS_AGO: u16 = 10;

const STA_INFO_SIGNAL: u16 = 7;
const STA_INFO_TX_BITRATE: u16 = 8;
const RATE_INFO_BITRATE: u16 = 1;
const RATE_INFO_BITRATE32: u16 = 5;

const AUTHTYPE_OPEN_SYSTEM: u32 = 0;
const KEYTYPE_GROUP: u32 = 0;
const KEYTYPE_PAIRWISE: u32 = 1;
const WPA_VERSION_2: u32 = 2;
const FEATURE_SAE: u32 = 1 << 5;

/// Cipher and AKM suites, as nl80211 and the RSN element number them.
pub const CIPHER_TKIP: u32 = 0x000f_ac02;
pub const CIPHER_CCMP: u32 = 0x000f_ac04;
pub const CIPHER_BIP_CMAC: u32 = 0x000f_ac06;
pub const AKM_PSK: u32 = 0x000f_ac02;

pub struct Wiphy {
    pub name: String,
    pub commands: Vec<u32>,
    pub ciphers: Vec<u32>,
    pub max_scan_ssids: u8,
    pub features: u32,
}

impl Wiphy {
    /// SAE needs either the supplicant driving authentication (SME in
    /// userspace) or the driver handing it out (external auth), and WPA3
    /// needs management frame protection on top.
    pub fn wpa3(&self) -> String {
        let sme = self.commands.contains(&(CMD_AUTHENTICATE as u32));
        let external = self.commands.contains(&(CMD_EXTERNAL_AUTH as u32));
        let sae = self.features & FEATURE_SAE != 0;
        let mfp = self.ciphers.contains(&CIPHER_BIP_CMAC);
        format!(
            "WPA3: {} (userspace SME {}, external auth {}, SAE feature {}, BIP-CMAC {})",
            if (sme && sae || external) && mfp { "possible" } else { "not supported" },
            yes(sme),
            yes(external),
            yes(sae),
            yes(mfp)
        )
    }
}

/// A reported signal in dBm. The driver now and then reports an impossible
/// one (158 dBm), which taken at face value is the strongest AP around.
fn signal_dbm(mbm: i32) -> Option<i32> {
    Some(mbm / 100).filter(|&dbm| dbm < 0)
}

/// A signal for showing.
pub fn signal(dbm: Option<i32>) -> String {
    dbm.map_or("?".to_owned(), |d| d.to_string())
}

fn yes(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

#[derive(Clone, Debug)]
pub struct Bss {
    pub bssid: [u8; 6],
    pub freq: u32,
    /// `None` if the driver's reading can't be right.
    pub signal_dbm: Option<i32>,
    pub capability: u16,
    pub ies: Vec<u8>,
    pub associated: bool,
    pub seen_ms_ago: u32,
}

impl Bss {
    /// An information element's body, by id.
    pub fn ie(&self, id: u8) -> Option<&[u8]> {
        elements(&self.ies).find(|(i, _)| *i == id).map(|(_, body)| body)
    }

    pub fn ssid(&self) -> Vec<u8> {
        self.ie(0).unwrap_or_default().to_vec()
    }

    pub fn privacy(&self) -> bool {
        self.capability & 0x10 != 0
    }

    /// The vendor WPA (version 1) element, if the AP advertises it.
    pub fn wpa1(&self) -> bool {
        elements(&self.ies).any(|(id, body)| id == 221 && body.starts_with(&[0x00, 0x50, 0xf2, 0x01]))
    }
}

/// Information elements as (id, body).
pub fn elements(mut ies: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    std::iter::from_fn(move || {
        let [id, len, rest @ ..] = ies else { return None };
        let body = rest.get(..*len as usize)?;
        let id = *id;
        ies = &rest[*len as usize..];
        Some((id, body))
    })
}

pub fn mac(m: &[u8; 6]) -> String {
    m.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

pub enum Event {
    ScanDone,
    ScanAborted,
    /// The result of a connect: an 802.11 status code, 0 for success. `request_rsn` is the RSN
    /// element the association request carried, where the driver wrote the element rather than
    /// taking dwindle's, as the AR6003's firmware does: see [`super::wext`].
    Connect { status: u16, bssid: Option<[u8; 6]>, timed_out: bool, request_rsn: Option<Vec<u8>> },
    Disconnect { reason: u16, by_ap: bool },
    Other(u8),
}

pub struct Nl80211 {
    sock: Socket,
    family: u16,
    groups: Vec<(String, u32)>,
}

fn bssid_of(attrs: &Parsed, kind: u16) -> Option<[u8; 6]> {
    attrs.get(kind)?.try_into().ok()
}

impl Nl80211 {
    pub fn open() -> io::Result<Nl80211> {
        let mut sock = Socket::open()?;
        let (family, groups) = sock.resolve("nl80211")?;
        Ok(Nl80211 { sock, family, groups })
    }

    /// Another socket for the same family, listening to `groups` (such as
    /// "scan" and "mlme").
    pub fn events(&self, groups: &[&str]) -> io::Result<Events> {
        let sock = Socket::open()?;
        for name in groups {
            let (_, id) = self
                .groups
                .iter()
                .find(|(n, _)| n == name)
                .ok_or_else(|| io::Error::other(format!("nl80211 has no {name} group")))?;
            sock.join(*id)?;
        }
        Ok(Events { sock, family: self.family })
    }

    fn request(&mut self, cmd: u8, dump: bool, attrs: Attrs) -> io::Result<Vec<Message>> {
        self.sock.request(self.family, cmd, dump, attrs)
    }

    pub fn wiphy(&mut self) -> io::Result<Wiphy> {
        let replies = self.request(CMD_GET_WIPHY, true, Attrs::new())?;
        let reply = replies.first().ok_or_else(|| io::Error::other("no wiphy"))?;
        let a = reply.parsed();
        let list = |kind| -> Vec<u32> {
            match a.get(kind) {
                Some(raw) if kind == ATTR_CIPHER_SUITES => {
                    raw.chunks_exact(4).map(|c| u32::from_ne_bytes(c.try_into().unwrap())).collect()
                }
                Some(_) => a.nested(kind).map(|n| n.all().filter_map(|(_, v)| Some(u32::from_ne_bytes(v.get(..4)?.try_into().ok()?))).collect()).unwrap_or_default(),
                None => Vec::new(),
            }
        };
        Ok(Wiphy {
            name: a.get(ATTR_WIPHY_NAME).map(|n| String::from_utf8_lossy(n).trim_end_matches('\0').to_owned()).unwrap_or_default(),
            commands: list(ATTR_SUPPORTED_COMMANDS),
            ciphers: list(ATTR_CIPHER_SUITES),
            max_scan_ssids: a.u8(ATTR_MAX_NUM_SCAN_SSIDS).unwrap_or(0),
            features: a.u32(ATTR_FEATURE_FLAGS).unwrap_or(0),
        })
    }

    /// The link to `bssid` as the driver reports it now: the signal, in dBm, and the rate it
    /// sends at, in kbit/s.
    pub fn station(&mut self, ifindex: u32, bssid: &[u8; 6]) -> io::Result<(Option<i32>, Option<u32>)> {
        let replies = self.request(CMD_GET_STATION, false, Attrs::new().u32(ATTR_IFINDEX, ifindex).bytes(ATTR_MAC, bssid))?;
        let reply = replies.first().ok_or_else(|| io::Error::other("no station"))?;
        let a = reply.parsed();
        let info = a.nested(ATTR_STA_INFO).ok_or_else(|| io::Error::other("no station info"))?;
        let signal = info.u8(STA_INFO_SIGNAL).map(|s| s as i8 as i32).filter(|&dbm| dbm < 0);
        let rate = info.nested(STA_INFO_TX_BITRATE).and_then(|r| r.u32(RATE_INFO_BITRATE32).or(r.u16(RATE_INFO_BITRATE).map(u32::from)));
        Ok((signal, rate.map(|units| units * 100)))
    }

    /// Starts a scan, probing for `ssids` by name besides the wildcard
    /// (needed to find hidden ones). The result is announced as
    /// [`Event::ScanDone`].
    pub fn trigger_scan(&mut self, ifindex: u32, ssids: &[&[u8]]) -> io::Result<()> {
        let mut attrs = Attrs::new().bytes(1, &[]);
        for (i, ssid) in ssids.iter().enumerate() {
            attrs = attrs.bytes(i as u16 + 2, ssid);
        }
        let ssids = attrs;
        self.request(CMD_TRIGGER_SCAN, false, Attrs::new().u32(ATTR_IFINDEX, ifindex).nested(ATTR_SCAN_SSIDS, ssids))?;
        Ok(())
    }

    pub fn scan_results(&mut self, ifindex: u32) -> io::Result<Vec<Bss>> {
        let replies = self.request(CMD_GET_SCAN, true, Attrs::new().u32(ATTR_IFINDEX, ifindex))?;
        let mut out = Vec::new();
        for reply in &replies {
            let a = reply.parsed();
            let Some(bss) = a.nested(ATTR_BSS) else { continue };
            let Some(bssid) = bssid_of(&bss, BSS_BSSID) else { continue };
            out.push(Bss {
                bssid,
                freq: bss.u32(BSS_FREQUENCY).unwrap_or(0),
                signal_dbm: bss.i32(BSS_SIGNAL_MBM).and_then(signal_dbm),
                capability: bss.u16(BSS_CAPABILITY).unwrap_or(0),
                ies: bss.get(BSS_INFORMATION_ELEMENTS).unwrap_or_default().to_vec(),
                associated: bss.u32(BSS_STATUS) == Some(1),
                seen_ms_ago: bss.u32(BSS_SEEN_MS_AGO).unwrap_or(0),
            });
        }
        Ok(out)
    }

    /// Associates with `bss` for WPA2-PSK; `rsn_ie` (a whole element, id
    /// and length included) goes into the association request, and the
    /// same bytes must go into message 2 of the handshake.
    pub fn connect(&mut self, ifindex: u32, bss: &Bss, pairwise: u32, group: u32, rsn_ie: &[u8]) -> io::Result<()> {
        let attrs = Attrs::new()
            .u32(ATTR_IFINDEX, ifindex)
            .bytes(ATTR_SSID, &bss.ssid())
            .bytes(ATTR_MAC, &bss.bssid)
            .u32(ATTR_WIPHY_FREQ, bss.freq)
            .u32(ATTR_AUTH_TYPE, AUTHTYPE_OPEN_SYSTEM)
            .flag(ATTR_PRIVACY)
            .u32(ATTR_WPA_VERSIONS, WPA_VERSION_2)
            .u32(ATTR_CIPHER_SUITES_PAIRWISE, pairwise)
            .u32(ATTR_CIPHER_SUITE_GROUP, group)
            .u32(ATTR_AKM_SUITES, AKM_PSK)
            .bytes(ATTR_IE, rsn_ie);
        self.request(CMD_CONNECT, false, attrs)?;
        Ok(())
    }

    /// Associates with `bss`, an open network: no privacy and no keys, so the link is up as
    /// soon as the association is.
    pub fn connect_open(&mut self, ifindex: u32, bss: &Bss) -> io::Result<()> {
        let attrs = Attrs::new()
            .u32(ATTR_IFINDEX, ifindex)
            .bytes(ATTR_SSID, &bss.ssid())
            .bytes(ATTR_MAC, &bss.bssid)
            .u32(ATTR_WIPHY_FREQ, bss.freq)
            .u32(ATTR_AUTH_TYPE, AUTHTYPE_OPEN_SYSTEM);
        self.request(CMD_CONNECT, false, attrs)?;
        Ok(())
    }

    pub fn disconnect(&mut self, ifindex: u32, reason: u16) -> io::Result<()> {
        self.request(CMD_DISCONNECT, false, Attrs::new().u32(ATTR_IFINDEX, ifindex).u16(ATTR_REASON_CODE, reason))?;
        Ok(())
    }

    /// Installs a key: pairwise when `peer` is given, group otherwise.
    /// `seq` is the receive sequence counter to start from.
    pub fn new_key(&mut self, ifindex: u32, peer: Option<&[u8; 6]>, idx: u8, cipher: u32, key: &[u8], seq: Option<&[u8]>) -> io::Result<()> {
        let mut attrs = Attrs::new()
            .u32(ATTR_IFINDEX, ifindex)
            .bytes(ATTR_KEY_DATA, key)
            .u8(ATTR_KEY_IDX, idx)
            .u32(ATTR_KEY_CIPHER, cipher)
            .u32(ATTR_KEY_TYPE, if peer.is_some() { KEYTYPE_PAIRWISE } else { KEYTYPE_GROUP });
        if let Some(peer) = peer {
            attrs = attrs.bytes(ATTR_MAC, peer);
        }
        if let Some(seq) = seq {
            attrs = attrs.bytes(ATTR_KEY_SEQ, seq);
        }
        self.request(CMD_NEW_KEY, false, attrs)?;
        Ok(())
    }

    /// Makes key `idx` the default for transmitting.
    pub fn set_default_key(&mut self, ifindex: u32, idx: u8) -> io::Result<()> {
        self.request(CMD_SET_KEY, false, Attrs::new().u32(ATTR_IFINDEX, ifindex).u8(ATTR_KEY_IDX, idx).flag(ATTR_KEY_DEFAULT))?;
        Ok(())
    }

    pub fn set_power_save(&mut self, ifindex: u32, on: bool) -> io::Result<()> {
        self.request(CMD_SET_POWER_SAVE, false, Attrs::new().u32(ATTR_IFINDEX, ifindex).u32(ATTR_PS_STATE, on as u32))?;
        Ok(())
    }
}

pub struct Events {
    sock: Socket,
    family: u16,
}

impl Events {
    pub fn fd(&self) -> libc::c_int {
        self.sock.fd()
    }

    /// Events for `ifindex` that arrive within `timeout`.
    pub fn next(&mut self, ifindex: u32, timeout: Duration) -> io::Result<Vec<Event>> {
        let messages = self.sock.recv(Some(timeout))?;
        Ok(messages
            .iter()
            .filter(|m| m.family == self.family)
            .filter(|m| m.parsed().u32(ATTR_IFINDEX).is_none_or(|i| i == ifindex))
            .map(|m| {
                let a = m.parsed();
                match m.cmd {
                    CMD_NEW_SCAN_RESULTS => Event::ScanDone,
                    CMD_SCAN_ABORTED => Event::ScanAborted,
                    CMD_CONNECT => Event::Connect {
                        status: a.u16(ATTR_STATUS_CODE).unwrap_or(1),
                        bssid: bssid_of(&a, ATTR_MAC),
                        timed_out: a.has(ATTR_TIMED_OUT),
                        request_rsn: None,
                    },
                    CMD_DISCONNECT => Event::Disconnect {
                        reason: a.u16(ATTR_REASON_CODE).unwrap_or(0),
                        by_ap: a.has(ATTR_DISCONNECTED_BY_AP),
                    },
                    cmd => Event::Other(cmd),
                }
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_impossible_signal_is_no_reading_and_ranks_last() {
        assert_eq!(signal_dbm(-3900), Some(-39));
        assert_eq!(signal_dbm(15800), None);
        assert_eq!(signal_dbm(0), None);
        assert!(signal_dbm(15800) < signal_dbm(-9000), "a real one, however weak, wins");
    }
}
