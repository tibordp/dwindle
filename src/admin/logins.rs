//! Who may log in over SSH, in the main build: the public keys in `authorized_keys`, and a
//! password if one's been set, kept as nothing but its Argon2id hash in the settings. Keys
//! are the better way in; the password is for when there's no key here yet. Settings and the
//! shell's `ssh` both change them through here.

use std::io;
use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

use argon2::{Algorithm, Argon2, Params, Version};
use base64ct::{Base64Unpadded, Encoding};
use russh::keys::{HashAlg, PublicKey};

use crate::net::attempts::Attempts;
use crate::settings::{self, PasswordHash, keys};
use crate::{log, sys::rng};

pub const AUTHORIZED_KEYS: &str = "/var/local/dwindle/authorized_keys";
/// A file on the store this big isn't keys, and reading it whole into PID 1 could take the
/// memory everything needs.
const BIGGEST_KEYS_FILE: u64 = 16 << 20;

/// One change to the file at a time, between Settings and the shell.
static EDITING: Mutex<()> = Mutex::new(());

/// The key on a line, if it's one: anything else in the file (comments, keys with options
/// before them) is left alone and doesn't let anyone in.
fn key_of(line: &str) -> Option<PublicKey> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    PublicKey::from_openssh(line).ok()
}

/// Every key in `text` that's written as `ssh-ed25519 AAAA… comment` is, once each.
pub fn parse(text: &str) -> Vec<PublicKey> {
    let mut out: Vec<PublicKey> = Vec::new();
    for key in text.lines().filter_map(key_of) {
        if !out.iter().any(|k| k.key_data() == key.key_data()) {
            out.push(key);
        }
    }
    out
}

/// Gives keys with no comment this one, to say where they came from.
pub fn label(keys: &mut [PublicKey], comment: &str) {
    for key in keys.iter_mut().filter(|k| k.comment().is_empty()) {
        key.set_comment(comment);
    }
}

/// A key's name: its comment, or its kind if it has none.
pub fn name(key: &PublicKey) -> String {
    let comment = key.comment().as_str_lossy().trim();
    if comment.is_empty() { key.algorithm().to_string() } else { comment.to_owned() }
}

pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

fn read(file: &Path) -> io::Result<String> {
    match std::fs::read_to_string(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        read => read,
    }
}

fn write(file: &Path, text: &str) -> io::Result<()> {
    crate::sys::write_atomic(file, text.as_bytes(), 0o600)
}

/// The keys that may log in, in the file's order.
pub fn keys() -> io::Result<Vec<PublicKey>> {
    read(Path::new(AUTHORIZED_KEYS)).map(|text| parse(&text))
}

pub fn authorized(key: &PublicKey) -> bool {
    match keys() {
        Ok(keys) => keys.iter().any(|k| k.key_data() == key.key_data()),
        Err(e) => {
            log!("ssh: {AUTHORIZED_KEYS}: {e}; no key can log in");
            false
        }
    }
}

/// Adds those of `new` that aren't there already, after the keys there. Says how many that was.
pub fn add(new: &[PublicKey]) -> io::Result<usize> {
    add_to(Path::new(AUTHORIZED_KEYS), new)
}

fn add_to(file: &Path, new: &[PublicKey]) -> io::Result<usize> {
    let _editing = EDITING.lock().unwrap_or_else(|e| e.into_inner());
    let mut text = read(file)?;
    let mut there = parse(&text);
    let mut added = 0;
    for key in new {
        if there.iter().any(|k| k.key_data() == key.key_data()) {
            continue;
        }
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&key.to_openssh().map_err(io::Error::other)?);
        text.push('\n');
        there.push(key.clone());
        added += 1;
    }
    if added > 0 {
        write(file, &text)?;
        for key in &there[there.len() - added..] {
            log!("ssh: may now log in: {} {}", fingerprint(key), name(key));
        }
    }
    Ok(added)
}

/// Takes out every line with this key on it. Says whether there was one.
pub fn remove(key: &PublicKey) -> io::Result<bool> {
    remove_from(Path::new(AUTHORIZED_KEYS), key)
}

fn remove_from(file: &Path, key: &PublicKey) -> io::Result<bool> {
    let _editing = EDITING.lock().unwrap_or_else(|e| e.into_inner());
    let text = read(file)?;
    let kept: Vec<&str> = text.lines().filter(|l| key_of(l).is_none_or(|k| k.key_data() != key.key_data())).collect();
    if kept.len() == text.lines().count() {
        return Ok(false);
    }
    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    write(file, &out)?;
    log!("ssh: may no longer log in: {} {}", fingerprint(key), name(key));
    Ok(true)
}

/// The keys at `https://github.com/USER.keys`, which GitHub gives anyone, each labelled
/// with where it came from.
#[cfg(feature = "https")]
pub async fn from_github(user: &str) -> Result<Vec<PublicKey>, String> {
    let url = format!("https://github.com/{}.keys", dwindle_api::http::encode(user));
    let response = dwindle_api::http::get(&url).await.map_err(|e| format!("Couldn't reach GitHub: {e}"))?;
    match response.status {
        200 => {}
        404 => return Err(format!("No GitHub user {user}.")),
        status => return Err(format!("GitHub returned HTTP {status}.")),
    }
    let mut keys = parse(&String::from_utf8_lossy(&response.body));
    if keys.is_empty() {
        return Err(format!("{user} has no keys on GitHub."));
    }
    label(&mut keys, &format!("github.com/{user}"));
    Ok(keys)
}

/// The keys in the files at the top of the store that look like they'd have some: `*.pub`
/// and `authorized_keys`, as copied there over USB. Each is labelled with its file's name.
pub fn from_store() -> Result<Vec<PublicKey>, String> {
    let Some(store) = crate::store::path() else {
        return Err("A computer is using the user store as a USB drive. Eject the drive on the computer first.".to_owned());
    };
    let entries = std::fs::read_dir(store).map_err(|e| format!("Couldn't read the user store: {e}"))?;
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.') && (n.to_ascii_lowercase().ends_with(".pub") || n.eq_ignore_ascii_case("authorized_keys")))
        .collect();
    names.sort();
    let mut keys: Vec<PublicKey> = Vec::new();
    let mut too_big: Vec<String> = Vec::new();
    for name in names {
        let path = store.join(&name);
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > BIGGEST_KEYS_FILE) {
            too_big.push(name);
            continue;
        }
        let Ok(bytes) = std::fs::read(path) else { continue };
        let mut found = parse(&String::from_utf8_lossy(&bytes));
        label(&mut found, &name);
        for key in found {
            if !keys.iter().any(|k| k.key_data() == key.key_data()) {
                keys.push(key);
            }
        }
    }
    if !too_big.is_empty() {
        log!("ssh: not reading {} on the store: too big to be keys", too_big.join(", "));
    }
    if keys.is_empty() && !too_big.is_empty() {
        return Err(format!("{} is over {} MiB, too big to be keys, so it wasn't read.", too_big.join(", "), BIGGEST_KEYS_FILE >> 20));
    }
    if keys.is_empty() {
        return Err("No keys at the top of the user store. With USB set to Drive, copy one there from a computer, such as ~/.ssh/id_ed25519.pub, then eject the drive.".to_owned());
    }
    Ok(keys)
}

/// Argon2id as OWASP suggests at the least: 19 MiB, two passes. On this CPU that takes a
/// few hundred milliseconds, which is also the cost of each guess.
const MEMORY_KIB: u32 = 19 * 1024;
const PASSES: u32 = 2;
const SALT_LEN: usize = 16;
const HASH_LEN: usize = 32;

/// A hash as written in PHC form: `$argon2id$v=19$m=19456,t=2,p=1$SALT$HASH`. Any that
/// Argon2 itself takes will do, however it was made.
pub struct Phc {
    memory: u32,
    passes: u32,
    lanes: u32,
    salt: Vec<u8>,
    hash: Vec<u8>,
}

impl Phc {
    pub fn parse(text: &str) -> Option<Phc> {
        let ["", "argon2id", "v=19", params, salt, hash] = text.split('$').collect::<Vec<_>>()[..] else { return None };
        let mut values = [None; 3];
        for part in params.split(',') {
            let (name, value) = part.split_once('=')?;
            let at = ["m", "t", "p"].iter().position(|n| *n == name)?;
            values[at] = Some(value.parse::<u32>().ok()?);
        }
        let [Some(memory), Some(passes), Some(lanes)] = values else { return None };
        let phc = Phc { memory, passes, lanes, salt: Base64Unpadded::decode_vec(salt).ok()?, hash: Base64Unpadded::decode_vec(hash).ok()? };
        (phc.salt.len() >= argon2::MIN_SALT_LEN && phc.argon2().is_some()).then_some(phc)
    }

    /// Whether checking against it would leave PID 1 short of memory: a hash made elsewhere
    /// can ask for any amount, and this Kindle has 512 MiB in all. Half of the free memory leaves
    /// the apps theirs, rather than have the kernel stop them for it.
    fn too_big_for(&self, available_kib: u64) -> bool {
        u64::from(self.memory) > available_kib / 2
    }

    fn argon2(&self) -> Option<Argon2<'static>> {
        let params = Params::new(self.memory, self.passes, self.lanes, Some(self.hash.len())).ok()?;
        Some(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
    }

    fn format(&self) -> String {
        let (salt, hash) = (Base64Unpadded::encode_string(&self.salt), Base64Unpadded::encode_string(&self.hash));
        format!("$argon2id$v=19$m={},t={},p={}${salt}${hash}", self.memory, self.passes, self.lanes)
    }

    /// Whether `password` is the one this is the hash of. It takes as long as hashing does.
    pub fn matches(&self, password: &str) -> bool {
        let Some(argon2) = self.argon2() else { return false };
        let mut out = vec![0u8; self.hash.len()];
        if argon2.hash_password_into(password.as_bytes(), &self.salt, &mut out).is_err() {
            return false;
        }
        out.iter().zip(&self.hash).fold(0, |acc, (a, b)| acc | (a ^ b)) == 0
    }
}

/// The hash to keep for `password`. It takes a while.
pub fn hash(password: &str) -> io::Result<String> {
    let mut salt = vec![0u8; SALT_LEN];
    rng::read_urandom(&mut salt)?;
    let mut phc = Phc { memory: MEMORY_KIB, passes: PASSES, lanes: 1, salt, hash: vec![0u8; HASH_LEN] };
    let argon2 = phc.argon2().ok_or_else(|| io::Error::other("Argon2's parameters"))?;
    argon2.hash_password_into(password.as_bytes(), &phc.salt, &mut phc.hash).map_err(io::Error::other)?;
    Ok(phc.format())
}

pub fn has_password() -> bool {
    settings::get(&keys::SSH_PASSWORD).0.is_some()
}

/// The memory free now, in KiB, from the kernel.
fn available_kib() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = meminfo.lines().find(|l| l.starts_with("MemAvailable:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// Sets the password SSH takes, whatever it is, or with `None` takes it away. Setting one
/// takes a while, so it's for a blocking thread.
pub fn set_password(password: Option<&str>) -> Result<(), String> {
    let hashed = match password {
        Some(password) => {
            let started = Instant::now();
            let hashed = hash(password).map_err(|e| format!("Couldn't hash the password: {e}"))?;
            log!("ssh: password set, hashed in {} ms", started.elapsed().as_millis());
            Some(hashed)
        }
        None => {
            log!("ssh: password removed");
            None
        }
    };
    settings::write(|tx| tx.set(&keys::SSH_PASSWORD, PasswordHash(hashed))).map(|_| ())
}

/// How a password went.
#[derive(Debug, PartialEq, Eq)]
pub enum Checked {
    Right,
    Wrong,
    /// Too many wrong ones lately: it wasn't even looked at.
    LockedOut,
    /// There's no password to give.
    NoPassword,
}

/// Wrong passwords, for everyone at once, and one being checked at a time: each check takes
/// 19 MiB and most of the CPU for a while.
static CHECKING: tokio::sync::Mutex<Attempts> = tokio::sync::Mutex::const_new(Attempts::new());

pub async fn check_password(given: &str) -> Checked {
    let Some(phc) = settings::get(&keys::SSH_PASSWORD).0.as_deref().and_then(Phc::parse) else { return Checked::NoPassword };
    if let Some(available) = available_kib().filter(|&a| phc.too_big_for(a)) {
        log!("ssh: the password's hash needs {} MiB to check, and only {} MiB are free", phc.memory / 1024, available / 1024);
        return Checked::Wrong;
    }
    let mut attempts = CHECKING.lock().await;
    if attempts.locked(Instant::now()) {
        return Checked::LockedOut;
    }
    let given = given.to_owned();
    let right = tokio::task::spawn_blocking(move || phc.matches(&given)).await.unwrap_or(false);
    if right {
        attempts.succeeded();
        Checked::Right
    } else {
        attempts.failed(Instant::now());
        Checked::Wrong
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED25519: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl alice@laptop";

    #[test]
    fn keys_are_found_among_anything_else_once_each() {
        let text = format!("# mine\n\n{ED25519}\nnot a key\n  {ED25519}  \ncommand=\"x\" {ED25519}\n");
        let keys = parse(&text);
        assert_eq!(keys.len(), 1);
        assert_eq!(name(&keys[0]), "alice@laptop");
        assert!(fingerprint(&keys[0]).starts_with("SHA256:"));
    }

    #[test]
    fn a_key_with_no_comment_gets_one_and_one_with_a_comment_keeps_it() {
        let bare = ED25519.rsplit_once(' ').unwrap().0;
        let mut keys = parse(&format!("{bare}\n"));
        assert_eq!(name(&keys[0]), "ssh-ed25519");
        label(&mut keys, "github.com/alice");
        assert_eq!(name(&keys[0]), "github.com/alice");
        let mut keys = parse(ED25519);
        label(&mut keys, "github.com/alice");
        assert_eq!(name(&keys[0]), "alice@laptop");
    }

    #[test]
    fn a_hash_matches_its_password_and_nothing_else() {
        let hashed = hash("correct horse").unwrap();
        assert!(hashed.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"), "{hashed}");
        let phc = Phc::parse(&hashed).unwrap();
        assert!(phc.matches("correct horse"));
        assert!(!phc.matches("correct horsf"));
        assert!(!phc.matches(""));
        assert_eq!(phc.format(), hashed);
        // The same password hashes differently each time.
        assert_ne!(hash("correct horse").unwrap(), hashed);
    }

    #[test]
    fn a_known_hash_still_matches() {
        // From libargon2, the reference implementation, through argon2-cffi.
        for known in [
            "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRzb21lc2FsdA$K13EBUiG7JV+9ZxztmHFTdb7J0WQsnj2V8bZaqyPptE",
            "$argon2id$v=19$m=8192,t=3,p=2$c29tZXNhbHRzb21lc2FsdA$syhaGAx93GnsPSWYu8wzKDxBomCos5JS",
        ] {
            let phc = Phc::parse(known).unwrap();
            assert!(phc.matches("password"), "{known}");
            assert!(!phc.matches("Password"), "{known}");
        }
    }

    #[test]
    fn only_a_sound_hash_will_do() {
        let good = "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRzb21lc2FsdA$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc";
        assert!(Phc::parse(good).is_some());
        let bad: &[&str] = &[
            "",
            "hunter22",
            "none",
            &good.replace("argon2id", "argon2i"),
            &good.replace("v=19", "v=16"),
            &good.replace(",p=1", ""),
            &good.replace("c29tZXNhbHRzb21lc2FsdA", "c2FsdA"),
            &good.replace("c29tZXNhbHRzb21lc2FsdA", "not base64!"),
            &format!("{good}$more"),
        ];
        for bad in bad {
            assert!(Phc::parse(bad).is_none(), "{bad}");
        }
    }

    const ECDSA: &str = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBNGfNRzF9rQV7Q0JLpYzWuaan+SlQn0D2JbMfBoPZAweLcFt02Y0oWcPPJ+OFAIFkTNPUqSaZRcioEodi2MTzbQ= bob@desk";

    #[test]
    fn keys_are_added_once_and_removed_and_the_rest_is_left_alone() {
        let dir = std::env::temp_dir().join(format!("dwindle-logins-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("authorized_keys");
        std::fs::write(&file, "# by hand\ncommand=\"true\" ssh-ed25519 AAAA nobody").unwrap();
        let (alice, bob) = (parse(ED25519).remove(0), parse(ECDSA).remove(0));

        assert_eq!(add_to(&file, &[alice.clone(), bob.clone(), alice.clone()]).unwrap(), 2);
        assert_eq!(add_to(&file, std::slice::from_ref(&bob)).unwrap(), 0);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.starts_with("# by hand\ncommand=\"true\" ssh-ed25519 AAAA nobody\nssh-ed25519 "), "{text}");
        assert_eq!(parse(&text), [alice.clone(), bob.clone()]);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);

        assert!(remove_from(&file, &alice).unwrap());
        assert!(!remove_from(&file, &alice).unwrap());
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(parse(&text), [bob]);
        assert!(text.starts_with("# by hand\n"), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_wrong_password_locks_out_even_the_right_one_for_a_while() {
        assert_eq!(check_password("correct horse").await, Checked::NoPassword);
        set_password(Some("correct horse")).unwrap();
        assert!(has_password());
        assert_eq!(check_password("correct horse").await, Checked::Right);
        assert_eq!(check_password("wrong horse").await, Checked::Wrong);
        assert_eq!(check_password("correct horse").await, Checked::LockedOut);
        tokio::time::sleep(std::time::Duration::from_millis(2100)).await;
        assert_eq!(check_password("correct horse").await, Checked::Right);
        set_password(None).unwrap();
        assert_eq!(check_password("correct horse").await, Checked::NoPassword);
    }

    #[test]
    fn any_password_will_do_even_none_at_all() {
        for password in ["", "x", "off", "--off", &"long ".repeat(10_000)] {
            assert!(Phc::parse(&hash(password).unwrap()).unwrap().matches(password), "{password:?}");
        }
    }

    #[test]
    fn any_hash_argon2id_takes_will_do_but_one_too_big_to_check_is_said_to_be() {
        let good = "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRzb21lc2FsdA$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc";
        for other in [good.replace("m=19456", "m=1048576"), good.replace("t=2", "t=1000"), good.replace("p=1", "p=8"), good.replace("$CTFhFdXP", "$")] {
            assert!(Phc::parse(&other).is_some(), "{other}");
        }
        let huge = Phc::parse(&good.replace("m=19456", "m=1048576")).unwrap();
        assert!(huge.too_big_for(400 * 1024));
        assert!(!Phc::parse(good).unwrap().too_big_for(400 * 1024));
    }
}
