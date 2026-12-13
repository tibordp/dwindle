//! WPA2-Personal, the station's side: the pairwise master key from a
//! passphrase, and the EAPOL-Key 4-way and group key handshakes (IEEE
//! 802.11-2016 12.7) with key descriptor version 2, i.e. HMAC-SHA1 MICs
//! and AES key wrap, as used with a CCMP pairwise cipher.

use aes::Aes128;
use aes::cipher::{Array, BlockCipherDecrypt, KeyInit};
use hmac::{Hmac, Mac};
use sha1::Sha1;

use super::nl80211::{AKM_PSK, CIPHER_CCMP, CIPHER_TKIP, elements};

type HmacSha1 = Hmac<Sha1>;

const INFO_VERSION_HMAC_SHA1_AES: u16 = 2;
const INFO_PAIRWISE: u16 = 1 << 3;
const INFO_INSTALL: u16 = 1 << 6;
const INFO_ACK: u16 = 1 << 7;
const INFO_MIC: u16 = 1 << 8;
const INFO_SECURE: u16 = 1 << 9;
const INFO_ENCRYPTED: u16 = 1 << 12;

const EAPOL_KEY: u8 = 3;
const DESCRIPTOR_RSN: u8 = 2;
/// Offsets into an EAPOL-Key frame, header included.
const REPLAY: usize = 9;
const NONCE: usize = 17;
const RSC: usize = 65;
const MIC: usize = 81;
const DATA_LEN: usize = 97;
const DATA: usize = 99;

fn hmac_sha1(key: &[u8], parts: &[&[u8]]) -> [u8; 20] {
    let mut mac = HmacSha1::new_from_slice(key).expect("HMAC takes any key length");
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

/// The PSK for a passphrase: PBKDF2-HMAC-SHA1, 4096 rounds, salted with
/// the SSID.
pub fn pmk(passphrase: &[u8], ssid: &[u8]) -> [u8; 32] {
    let base = HmacSha1::new_from_slice(passphrase).expect("HMAC takes any key length");
    let mut out = [0u8; 40];
    for (block, chunk) in out.chunks_mut(20).enumerate() {
        let mut mac = base.clone();
        mac.update(ssid);
        mac.update(&(block as u32 + 1).to_be_bytes());
        let mut u: [u8; 20] = mac.finalize().into_bytes().into();
        let mut t = u;
        for _ in 1..4096 {
            let mut mac = base.clone();
            mac.update(&u);
            u = mac.finalize().into_bytes().into();
            t.iter_mut().zip(u).for_each(|(t, u)| *t ^= u);
        }
        chunk.copy_from_slice(&t);
    }
    out[..32].try_into().unwrap()
}

/// The 802.11 PRF: HMAC-SHA1 over label, 0, data and a counter.
fn prf(key: &[u8], label: &[u8], data: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + 20);
    for i in 0u8.. {
        if out.len() >= len {
            break;
        }
        out.extend_from_slice(&hmac_sha1(key, &[label, &[0], data, &[i]]));
    }
    out.truncate(len);
    out
}

struct Ptk {
    kck: [u8; 16],
    kek: [u8; 16],
    tk: Vec<u8>,
}

fn derive_ptk(pmk: &[u8; 32], aa: &[u8; 6], spa: &[u8; 6], anonce: &[u8; 32], snonce: &[u8; 32], tk_len: usize) -> Ptk {
    let mut data = Vec::with_capacity(76);
    data.extend_from_slice(aa.min(spa));
    data.extend_from_slice(aa.max(spa));
    data.extend_from_slice(anonce.min(snonce));
    data.extend_from_slice(anonce.max(snonce));
    let ptk = prf(pmk, b"Pairwise key expansion", &data, 32 + tk_len);
    Ptk { kck: ptk[..16].try_into().unwrap(), kek: ptk[16..32].try_into().unwrap(), tk: ptk[32..].to_vec() }
}

/// RFC 3394 AES key unwrap; `None` if the integrity check fails.
fn aes_unwrap(kek: &[u8; 16], wrapped: &[u8]) -> Option<Vec<u8>> {
    if wrapped.len() < 24 || wrapped.len() % 8 != 0 {
        return None;
    }
    let cipher = Aes128::new(&Array::from(*kek));
    let n = wrapped.len() / 8 - 1;
    let mut a: [u8; 8] = wrapped[..8].try_into().unwrap();
    let mut r: Vec<[u8; 8]> = wrapped[8..].chunks(8).map(|c| c.try_into().unwrap()).collect();
    for j in (0..6).rev() {
        for i in (0..n).rev() {
            let t = (n * j + i + 1) as u64;
            let mut block = [0u8; 16];
            block[..8].copy_from_slice(&(u64::from_be_bytes(a) ^ t).to_be_bytes());
            block[8..].copy_from_slice(&r[i]);
            let mut block = Array::from(block);
            cipher.decrypt_block(&mut block);
            a = block[..8].try_into().unwrap();
            r[i] = block[8..].try_into().unwrap();
        }
    }
    (a == [0xa6; 8]).then(|| r.concat())
}

/// The parts of an RSN element dwindle cares about.
#[derive(Clone, Debug, PartialEq)]
pub struct Rsn {
    pub group: u32,
    pub pairwise: Vec<u32>,
    pub akm: Vec<u32>,
    pub caps: u16,
}

fn suite(b: &[u8]) -> u32 {
    u32::from_be_bytes(b.try_into().unwrap())
}

impl Rsn {
    /// Parses an RSN element's body. Fields the AP left off take their
    /// defaults (CCMP and PSK).
    pub fn parse(body: &[u8]) -> Option<Rsn> {
        if body.get(..2)? != [1, 0] {
            return None;
        }
        let mut at = 2;
        let mut take = |n: usize| -> Option<&[u8]> {
            let field = body.get(at..at + n)?;
            at += n;
            Some(field)
        };
        let group = take(4).map(suite).unwrap_or(CIPHER_CCMP);
        let mut pairwise = vec![CIPHER_CCMP];
        let mut akm = vec![AKM_PSK];
        for list in [&mut pairwise, &mut akm] {
            let Some(count) = take(2) else { break };
            let count = u16::from_le_bytes(count.try_into().unwrap()) as usize;
            *list = take(4 * count)?.chunks(4).map(suite).collect();
        }
        let caps = take(2).map(|c| u16::from_le_bytes(c.try_into().unwrap())).unwrap_or(0);
        Some(Rsn { group, pairwise, akm, caps })
    }

    /// The whole element (id and length included) for a station using
    /// CCMP and PSK with this group cipher.
    pub fn station_element(group: u32) -> Vec<u8> {
        let mut body = vec![1, 0];
        body.extend_from_slice(&group.to_be_bytes());
        body.extend_from_slice(&[1, 0]);
        body.extend_from_slice(&CIPHER_CCMP.to_be_bytes());
        body.extend_from_slice(&[1, 0]);
        body.extend_from_slice(&AKM_PSK.to_be_bytes());
        body.extend_from_slice(&[0, 0]);
        let mut ie = vec![48, body.len() as u8];
        ie.extend_from_slice(&body);
        ie
    }

    /// Whether dwindle can join: PSK, CCMP pairwise, CCMP or TKIP group,
    /// and management frame protection not required.
    pub fn supported(&self) -> bool {
        const MFP_REQUIRED: u16 = 1 << 6;
        self.akm.contains(&AKM_PSK)
            && self.pairwise.contains(&CIPHER_CCMP)
            && (self.group == CIPHER_CCMP || self.group == CIPHER_TKIP)
            && self.caps & MFP_REQUIRED == 0
    }
}

pub fn key_len(cipher: u32) -> usize {
    if cipher == CIPHER_TKIP { 32 } else { 16 }
}

/// A group key to install.
pub struct Gtk {
    pub idx: u8,
    pub key: Vec<u8>,
    pub rsc: [u8; 6],
}

pub enum Step {
    /// Send this frame; nothing else changes.
    Reply(Vec<u8>),
    /// Send `reply`, then install the pairwise key and the group key.
    Complete { reply: Vec<u8>, tk: Vec<u8>, gtk: Gtk },
    /// Send `reply`, then install the new group key.
    Rekey { reply: Vec<u8>, gtk: Gtk },
    /// A message 3 whose counter isn't past the last one accepted.
    Replayed { counter: u64, last: u64 },
    Ignore(&'static str),
}

/// One association's handshake state.
pub struct Handshake {
    pmk: [u8; 32],
    aa: [u8; 6],
    spa: [u8; 6],
    /// Our RSN element, exactly as sent in the association request.
    our_ie: Vec<u8>,
    /// The AP's advertised RSN element; message 3 must agree.
    ap_rsn: Rsn,
    snonce: [u8; 32],
    anonce: Option<[u8; 32]>,
    tptk: Option<Ptk>,
    ptk: Option<Ptk>,
    replay: Option<u64>,
}

struct Frame<'a> {
    raw: &'a [u8],
    info: u16,
    replay: u64,
    nonce: [u8; 32],
    rsc: [u8; 6],
    data: &'a [u8],
}

fn parse(raw: &[u8]) -> Option<Frame<'_>> {
    if raw.len() < DATA || raw[1] != EAPOL_KEY || raw[4] != DESCRIPTOR_RSN {
        return None;
    }
    let body_len = u16::from_be_bytes([raw[2], raw[3]]) as usize;
    let raw = raw.get(..4 + body_len)?;
    let data_len = u16::from_be_bytes([raw[DATA_LEN], raw[DATA_LEN + 1]]) as usize;
    Some(Frame {
        raw,
        info: u16::from_be_bytes([raw[5], raw[6]]),
        replay: u64::from_be_bytes(raw[REPLAY..REPLAY + 8].try_into().unwrap()),
        nonce: raw[NONCE..NONCE + 32].try_into().unwrap(),
        rsc: raw[RSC..RSC + 6].try_into().unwrap(),
        data: raw.get(DATA..DATA + data_len)?,
    })
}

fn mic_ok(frame: &Frame, kck: &[u8; 16]) -> bool {
    let mut copy = frame.raw.to_vec();
    copy[MIC..MIC + 16].fill(0);
    let mic = hmac_sha1(kck, &[&copy]);
    // Not secret-dependent timing worth caring about here, but cheap.
    mic[..16].iter().zip(&frame.raw[MIC..MIC + 16]).fold(0, |acc, (a, b)| acc | (a ^ b)) == 0
}

/// Builds a frame from the station and signs it.
fn build(version: u8, info: u16, replay: u64, nonce: &[u8; 32], data: &[u8], kck: &[u8; 16]) -> Vec<u8> {
    let mut f = vec![0u8; DATA];
    f[0] = version;
    f[1] = EAPOL_KEY;
    f[2..4].copy_from_slice(&((DATA - 4 + data.len()) as u16).to_be_bytes());
    f[4] = DESCRIPTOR_RSN;
    f[5..7].copy_from_slice(&(info | INFO_VERSION_HMAC_SHA1_AES).to_be_bytes());
    f[REPLAY..REPLAY + 8].copy_from_slice(&replay.to_be_bytes());
    f[NONCE..NONCE + 32].copy_from_slice(nonce);
    f[DATA_LEN..DATA].copy_from_slice(&(data.len() as u16).to_be_bytes());
    f.extend_from_slice(data);
    let mic = hmac_sha1(kck, &[&f]);
    f[MIC..MIC + 16].copy_from_slice(&mic[..16]);
    f
}

/// Finds the RSN element and the GTK in decrypted key data.
fn key_data(data: &[u8]) -> (Option<Rsn>, Option<(u8, Vec<u8>)>) {
    let (mut rsn, mut gtk) = (None, None);
    for (id, body) in elements(data) {
        match (id, body) {
            (48, _) => rsn = Rsn::parse(body),
            (0xdd, [0x00, 0x0f, 0xac, 0x01, keyid, _, key @ ..]) => gtk = Some((keyid & 3, key.to_vec())),
            _ => {}
        }
    }
    (rsn, gtk)
}

impl Handshake {
    /// Takes `ie` as the RSN element the association request carried, where the driver wrote
    /// the request's element itself. Whether `ie` differs from the element there was.
    pub fn use_station_element(&mut self, ie: Vec<u8>) -> bool {
        let differs = self.our_ie != ie;
        self.our_ie = ie;
        differs
    }

    /// A TKIP GTK as delivered is TK, then the authenticator's Tx and Rx
    /// Michael keys; a station installs them the other way round.
    fn group_key(&self, mut key: Vec<u8>) -> Vec<u8> {
        if self.ap_rsn.group == CIPHER_TKIP && key.len() == 32 {
            let (tx, rx) = (key[16..24].to_vec(), key[24..32].to_vec());
            key[16..24].copy_from_slice(&rx);
            key[24..32].copy_from_slice(&tx);
        }
        key
    }

    pub fn new(pmk: [u8; 32], aa: [u8; 6], spa: [u8; 6], our_ie: Vec<u8>, ap_rsn: Rsn, snonce: [u8; 32]) -> Handshake {
        Handshake { pmk, aa, spa, our_ie, ap_rsn, snonce, anonce: None, tptk: None, ptk: None, replay: None }
    }

    fn fresh(&self, replay: u64) -> bool {
        self.replay.is_none_or(|last| replay > last)
    }

    /// Handles one EAPOL frame from the AP.
    pub fn handle(&mut self, raw: &[u8]) -> Step {
        let Some(frame) = parse(raw) else { return Step::Ignore("not an RSN EAPOL-Key frame") };
        let version = raw[0];
        let pairwise = frame.info & INFO_PAIRWISE != 0;
        let mic = frame.info & INFO_MIC != 0;
        if frame.info & INFO_ACK == 0 {
            return Step::Ignore("no ack bit");
        }
        let tk_len = key_len(CIPHER_CCMP);

        if pairwise && !mic {
            // Message 1: derive a temporary PTK and answer with our nonce.
            let tptk = derive_ptk(&self.pmk, &self.aa, &self.spa, &frame.nonce, &self.snonce, tk_len);
            let reply = build(version, INFO_PAIRWISE | INFO_MIC, frame.replay, &self.snonce, &self.our_ie, &tptk.kck);
            self.anonce = Some(frame.nonce);
            self.tptk = Some(tptk);
            return Step::Reply(reply);
        }

        if pairwise {
            // Message 3: same ANonce, signed with the TPTK, carrying the GTK.
            let Some(tptk) = &self.tptk else { return Step::Ignore("message 3 before message 1") };
            if self.anonce != Some(frame.nonce) {
                return Step::Ignore("message 3 with a different ANonce");
            }
            if !self.fresh(frame.replay) {
                return Step::Replayed { counter: frame.replay, last: self.replay.unwrap_or(0) };
            }
            if !mic_ok(&frame, &tptk.kck) {
                return Step::Ignore("message 3 MIC mismatch (wrong passphrase?)");
            }
            if frame.info & INFO_ENCRYPTED == 0 || frame.info & INFO_INSTALL == 0 {
                return Step::Ignore("message 3 without encrypted key data or install");
            }
            let Some(plain) = aes_unwrap(&tptk.kek, frame.data) else { return Step::Ignore("message 3 key data unwrap failed") };
            let (rsn, gtk) = key_data(&plain);
            match rsn {
                Some(rsn) if rsn.group == self.ap_rsn.group && rsn.akm == self.ap_rsn.akm && rsn.pairwise == self.ap_rsn.pairwise => {}
                _ => return Step::Ignore("message 3 RSN element differs from the beacon (downgrade?)"),
            }
            let Some((idx, key)) = gtk else { return Step::Ignore("message 3 without a GTK") };
            self.replay = Some(frame.replay);
            let reply = build(version, INFO_PAIRWISE | INFO_MIC | INFO_SECURE, frame.replay, &[0; 32], &[], &tptk.kck);
            let ptk = self.tptk.take().unwrap();
            let tk = ptk.tk.clone();
            self.ptk = Some(ptk);
            let key = self.group_key(key);
            return Step::Complete { reply, tk, gtk: Gtk { idx, key, rsc: frame.rsc } };
        }

        // Group key handshake, message 1.
        let Some(ptk) = &self.ptk else { return Step::Ignore("group key before the 4-way handshake") };
        if !mic || !self.fresh(frame.replay) {
            return Step::Ignore("group message without MIC, or replayed");
        }
        if !mic_ok(&frame, &ptk.kck) {
            return Step::Ignore("group message MIC mismatch");
        }
        let Some(plain) = aes_unwrap(&ptk.kek, frame.data) else { return Step::Ignore("group key data unwrap failed") };
        let Some((idx, key)) = key_data(&plain).1 else { return Step::Ignore("group message without a GTK") };
        self.replay = Some(frame.replay);
        let reply = build(version, INFO_MIC | INFO_SECURE, frame.replay, &[0; 32], &[], &ptk.kck);
        let key = self.group_key(key);
        Step::Rekey { reply, gtk: Gtk { idx, key, rsc: frame.rsc } }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockCipherEncrypt;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn pmk_vectors() {
        // IEEE 802.11-2016 J.4.2
        assert_eq!(pmk(b"password", b"IEEE").to_vec(), hex("f42c6fc52df0ebef9ebb4b90b38a5f902e83fe1b135a70e23aed762e9710a12e"));
        assert_eq!(
            pmk(b"ThisIsAPassword", b"ThisIsASSID").to_vec(),
            hex("0dc0d6eb90555ed6419756b9a15ec3e3209b63df707dd508d14581f8982721af")
        );
    }

    #[test]
    fn unwrap_vector() {
        // RFC 3394 4.1
        let kek: [u8; 16] = hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap();
        let wrapped = hex("1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5");
        assert_eq!(aes_unwrap(&kek, &wrapped).unwrap(), hex("00112233445566778899aabbccddeeff"));
        let mut bad = wrapped.clone();
        bad[0] ^= 1;
        assert!(aes_unwrap(&kek, &bad).is_none());
    }

    #[test]
    fn prf_vector() {
        // IEEE 802.11-2016 J.3.2, test case 1
        let out = prf(&[0x0b; 20], b"prefix", b"Hi There", 64);
        assert_eq!(
            out,
            hex("bcd4c650b30b9684951829e0d75f9d54b862175ed9f00606e17d8da35402ffee75df78c3d31e0f889f012120c0862beb67753e7439ae242edb8373698356cf5a")
        );
    }

    /// RFC 3394 AES key wrap, which the AP applies to key data.
    fn aes_wrap(kek: &[u8; 16], plain: &[u8]) -> Vec<u8> {
        let cipher = Aes128::new(&Array::from(*kek));
        let n = plain.len() / 8;
        let mut a = [0xa6u8; 8];
        let mut r: Vec<[u8; 8]> = plain.chunks(8).map(|c| c.try_into().unwrap()).collect();
        for j in 0..6 {
            for i in 0..n {
                let mut block = [0u8; 16];
                block[..8].copy_from_slice(&a);
                block[8..].copy_from_slice(&r[i]);
                let mut block = Array::from(block);
                cipher.encrypt_block(&mut block);
                let t = (n * j + i + 1) as u64;
                a = (u64::from_be_bytes(block[..8].try_into().unwrap()) ^ t).to_be_bytes();
                r[i] = block[8..].try_into().unwrap();
            }
        }
        [a.to_vec(), r.concat()].concat()
    }

    const AA: [u8; 6] = [1; 6];
    const SPA: [u8; 6] = [2; 6];
    const PMK: [u8; 32] = [7; 32];
    const SNONCE: [u8; 32] = [3; 32];

    fn station() -> Handshake {
        let ie = Rsn::station_element(CIPHER_CCMP);
        Handshake::new(PMK, AA, SPA, ie.clone(), Rsn::parse(&ie[2..]).unwrap(), SNONCE)
    }

    fn message_1(anonce: &[u8; 32], counter: u64) -> Vec<u8> {
        build(2, INFO_PAIRWISE | INFO_ACK, counter, anonce, &[], &[0; 16])
    }

    fn message_3(anonce: &[u8; 32], counter: u64, gtk: u8) -> Vec<u8> {
        let ptk = derive_ptk(&PMK, &AA, &SPA, anonce, &SNONCE, 16);
        let mut plain = Rsn::station_element(CIPHER_CCMP);
        plain.extend_from_slice(&[0xdd, 22, 0x00, 0x0f, 0xac, 0x01, 1, 0]);
        plain.extend_from_slice(&[gtk; 16]);
        while plain.len() % 8 != 0 {
            plain.push(0);
        }
        let info = INFO_PAIRWISE | INFO_INSTALL | INFO_ACK | INFO_MIC | INFO_SECURE | INFO_ENCRYPTED;
        build(2, info, counter, anonce, &aes_wrap(&ptk.kek, &plain), &ptk.kck)
    }

    fn group_message(anonce: &[u8; 32], counter: u64, gtk: u8) -> Vec<u8> {
        let ptk = derive_ptk(&PMK, &AA, &SPA, anonce, &SNONCE, 16);
        let mut plain = vec![0xdd, 22, 0x00, 0x0f, 0xac, 0x01, 2, 0];
        plain.extend_from_slice(&[gtk; 16]);
        build(2, INFO_ACK | INFO_MIC | INFO_SECURE | INFO_ENCRYPTED, counter, anonce, &aes_wrap(&ptk.kek, &plain), &ptk.kck)
    }

    fn complete(step: Step) -> (Vec<u8>, Vec<u8>) {
        match step {
            Step::Complete { tk, gtk, .. } => (tk, gtk.key),
            _ => panic!("the handshake didn't complete"),
        }
    }

    #[test]
    fn the_ap_can_renew_the_keys_on_a_live_link() {
        let mut hs = station();
        let (a1, a2) = ([10; 32], [20; 32]);
        assert!(matches!(hs.handle(&message_1(&a1, 1)), Step::Reply(_)));
        let (tk1, gtk1) = complete(hs.handle(&message_3(&a1, 2, 0xaa)));
        assert_eq!(gtk1, vec![0xaa; 16]);
        assert!(matches!(hs.handle(&message_1(&a2, 3)), Step::Reply(_)));
        let (tk2, gtk2) = complete(hs.handle(&message_3(&a2, 4, 0xbb)));
        assert_ne!(tk1, tk2);
        assert_eq!(gtk2, vec![0xbb; 16]);
    }

    #[test]
    fn a_message_3_seen_before_installs_nothing() {
        let mut hs = station();
        let a1 = [10; 32];
        hs.handle(&message_1(&a1, 1));
        let m3 = message_3(&a1, 2, 0xaa);
        complete(hs.handle(&m3));
        // Sent again as it was.
        assert!(matches!(hs.handle(&m3), Step::Ignore(_)));
        // With message 1 replayed before it, so the keys are the same again.
        hs.handle(&message_1(&a1, 1));
        assert!(matches!(hs.handle(&m3), Step::Replayed { counter: 2, last: 2 }));
    }

    #[test]
    fn a_message_3_behind_a_group_rekey_is_not_accepted_until_its_counter_passes() {
        let mut hs = station();
        let (a1, a2) = ([10; 32], [20; 32]);
        hs.handle(&message_1(&a1, 1));
        complete(hs.handle(&message_3(&a1, 2, 0xaa)));
        assert!(matches!(hs.handle(&group_message(&a1, 5, 0xcc)), Step::Rekey { .. }));
        hs.handle(&message_1(&a2, 3));
        assert!(matches!(hs.handle(&message_3(&a2, 4, 0xbb)), Step::Replayed { counter: 4, last: 5 }));
        assert!(matches!(hs.handle(&message_3(&a2, 5, 0xbb)), Step::Replayed { counter: 5, last: 5 }));
        complete(hs.handle(&message_3(&a2, 6, 0xbb)));
    }

    #[test]
    fn rsn_roundtrip() {
        let ie = Rsn::station_element(CIPHER_TKIP);
        let rsn = Rsn::parse(&ie[2..]).unwrap();
        assert_eq!(rsn, Rsn { group: CIPHER_TKIP, pairwise: vec![CIPHER_CCMP], akm: vec![AKM_PSK], caps: 0 });
        assert!(rsn.supported());
    }
}
