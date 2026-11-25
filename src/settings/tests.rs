use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

const N: Key<u32> = Key::new("/a/n", 7, "a number");
const T: Key<Option<Duration>> = Key::new("/a/t", Some(Duration::from_secs(5)), "a time");
const K: Key<Option<[u8; 32]>> = Key::new("/things/*/key", None, "a key").secret();
static SCHEMA: &[&dyn Entry] = &[&N, &T, &K];

fn settings() -> Settings {
    Settings::new(SCHEMA)
}

fn commit(s: &Settings, f: impl FnOnce(&mut Tx)) -> Result<Vec<String>, String> {
    let mut tx = Tx::default();
    f(&mut tx);
    s.commit(&tx.edits)
}

fn scratch(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dwindle-settings-{}-{test}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_bad_line_costs_only_itself_and_is_kept() {
    let text = "[a]\nn=lots\nt=never\nfrom-the-future=1\nnonsense\n\n[things/x]\nkey=nothing\n";
    let (store, warnings) = Store::parse(SCHEMA, text);
    assert_eq!(warnings.len(), 3, "{warnings:?}");
    assert!(warnings[0].starts_with("/a/n: \"lots\" is not a whole number; using the default, 7"));
    assert!(warnings[1].starts_with("/a/from-the-future: not a setting"));
    assert!(warnings[2].starts_with("line 5:"));
    let s = settings();
    s.state().store = store;
    assert_eq!(s.get(&N, &[]), 7);
    assert_eq!(s.get(&T, &[]), None);
    // The values it couldn't read go back out as they came.
    let out = s.state().store.render();
    assert!(out.contains("n=lots\n") && out.contains("from-the-future=1\n") && out.contains("[things/x]\nkey=nothing\n"), "{out}");
}

#[test]
fn the_file_reads_back_as_written() {
    let s = settings();
    commit(&s, |tx| {
        tx.set(&N, 3);
        tx.set_at(&K, &["b"], Some([0xab; 32]));
        tx.set_at(&K, &[&name(b"a/b c ")], None);
    })
    .unwrap();
    let text = s.state().store.render();
    let (back, warnings) = Store::parse(SCHEMA, &text);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(back.render(), text);
    assert_eq!(back.children("/things"), ["a%2Fb c%20", "b"]);
    assert_eq!(back.text("/things/b/key"), Some(&*"ab".repeat(32)));
}

#[test]
fn writes_are_checked_and_all_or_nothing() {
    let s = settings();
    let err = commit(&s, |tx| {
        tx.set_text("/a/n", "4");
        tx.set_text("/a/t", "soon");
    })
    .unwrap_err();
    assert_eq!(err, "/a/t: \"soon\" is neither seconds nor never");
    assert_eq!(s.get(&N, &[]), 7);
    assert_eq!(commit(&s, |tx| tx.set_text("/a/typo", "1")).unwrap_err(), "/a/typo: no such setting");
    assert!(commit(&s, |tx| tx.set_text("/things//key", "nothing")).is_err());
    // Written in the usual form; the same again changes nothing.
    assert_eq!(commit(&s, |tx| tx.set_text("/a/t", "0300")).unwrap(), ["/a/t"]);
    assert_eq!(s.state().store.text("/a/t"), Some("300"));
    assert!(commit(&s, |tx| tx.set(&T, Some(Duration::from_secs(300)))).unwrap().is_empty());
}

#[test]
fn reset_takes_a_key_or_a_directory() {
    let s = settings();
    commit(&s, |tx| {
        tx.set(&N, 1);
        tx.set_at(&K, &["x"], None);
        tx.set_at(&K, &["y"], None);
    })
    .unwrap();
    assert_eq!(commit(&s, |tx| tx.reset("/things/x")).unwrap(), ["/things/x/key"]);
    assert_eq!(s.state().store.children("/things"), ["y"]);
    // A directory's name only matches whole.
    assert!(commit(&s, |tx| tx.reset("/a/")).unwrap().contains(&"/a/n".to_owned()));
    assert!(commit(&s, |tx| tx.reset("/thing")).unwrap().is_empty());
    assert_eq!(commit(&s, |tx| tx.reset("/")).unwrap(), ["/things/y/key"]);
}

#[test]
fn names_stand_for_any_bytes() {
    for bytes in [&b"Home"[..], b"a/b", b"100%", b" lead", b"trail ", b"   ", b"tab\there", b"\xff\xfe", "Café".as_bytes(), b"*"] {
        let n = name(bytes);
        assert!(!n.contains('/') && !n.starts_with(' ') && !n.ends_with(' '), "{n:?}");
        assert_eq!(unname(&n).as_deref(), Some(bytes), "{n:?}");
    }
    assert_eq!(name(b"My Network"), "My Network");
    assert_eq!(name("Café".as_bytes()), "Café");
    assert_eq!(unname("bad%zz"), None);
}

#[test]
fn listing_shows_defaults_and_hides_nothing_it_was_asked_for() {
    let s = settings();
    commit(&s, |tx| tx.set_at(&K, &["x"], Some([1; 32]))).unwrap();
    let all: Vec<String> = s.list("/").iter().map(|i| i.path.clone()).collect();
    assert_eq!(all, ["/a/n", "/a/t", "/things/x/key"]);
    let key = s.lookup("/things/x/key").unwrap();
    assert!(key.secret && key.set.as_deref() == Some(&*"01".repeat(32)));
    let unset = s.lookup("/things/zz/key").unwrap();
    assert_eq!((unset.set, unset.default.as_deref()), (None, Some("nothing")));
    assert!(s.lookup("/things").is_none());
}

#[test]
fn watchers_hear_once_per_write_and_only_of_their_directory() {
    let s = settings();
    let heard = Arc::new(AtomicUsize::new(0));
    let h = heard.clone();
    s.watches.lock().unwrap().push(("/a".into(), Arc::new(move || {
        h.fetch_add(1, Ordering::SeqCst);
    })));
    commit(&s, |tx| {
        tx.set(&N, 1);
        tx.set(&T, None);
    })
    .unwrap();
    assert_eq!(heard.load(Ordering::SeqCst), 1);
    commit(&s, |tx| tx.set(&N, 1)).unwrap();
    commit(&s, |tx| tx.set_at(&K, &["x"], None)).unwrap();
    assert_eq!(heard.load(Ordering::SeqCst), 1);
    commit(&s, |tx| tx.reset("/")).unwrap();
    assert_eq!(heard.load(Ordering::SeqCst), 2);
}

#[test]
fn saved_safely_and_loaded_back() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("save");
    let file = dir.join("settings");
    let s = settings();
    s.load(&file);
    assert!(!s.save().unwrap(), "nothing changed, nothing written");
    commit(&s, |tx| tx.set(&N, 42)).unwrap();
    assert!(s.save().unwrap());
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(!dir.join("settings.new").exists());
    let again = settings();
    let notes = again.load(&file);
    assert_eq!(notes, [format!("1 set in {}", file.display())]);
    assert_eq!(again.get(&N, &[]), 42);
}

#[test]
fn a_hostname_is_one_dns_label() {
    assert_eq!(Hostname::parse("kindle-2").unwrap().format(), "kindle-2");
    for bad in ["", "-a", "a-", "a.b", "a b", "ča", &"a".repeat(64)] {
        assert!(Hostname::parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn name_servers_are_addresses_and_auto_is_none() {
    assert_eq!(Addresses::parse("1.1.1.1 9.9.9.9").unwrap().format(), "1.1.1.1 9.9.9.9");
    assert_eq!(Addresses::parse("1.1.1.1,2606:4700:4700::1111").unwrap().0.len(), 2);
    assert_eq!(Addresses::parse("auto").unwrap(), Addresses(Vec::new()));
    assert_eq!(Addresses(Vec::new()).format(), "auto");
    assert!(Addresses::parse("dns.example").is_err());
}

#[cfg(feature = "timezones")]
#[test]
fn a_zone_has_to_be_one() {
    assert_eq!(Zone::parse("Europe/Ljubljana").unwrap().format(), "Europe/Ljubljana");
    assert!(Zone::parse("Mars/Olympus").is_err());
}

#[cfg(feature = "apps")]
#[test]
fn a_place_reads_back_with_all_of_its_name() {
    let place = Place { latitude: 46.16551, longitude: 14.30626, name: "Škofja Loka, Slovenia".into() };
    let text = Some(place.clone()).format();
    assert_eq!(text, "46.16551 14.30626 Škofja Loka, Slovenia");
    assert_eq!(<Option<Place>>::parse(&text).unwrap(), Some(place));
    assert_eq!(<Option<Place>>::parse("nowhere").unwrap(), None);
    let (store, warnings) = Store::parse(super::keys::ALL, "[weather]\nplace=53.33306 -6.24889 Dublin, Ireland\n");
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!(store.render().contains("place=53.33306 -6.24889 Dublin, Ireland"));
    for bad in ["", "46", "46 14", "46 14 ", "91 14 Nowhere", "46 181 Nowhere", "a b c", "46 14 two\nlines"] {
        assert!(<Option<Place>>::parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn a_fixed_address_reads_with_or_without_its_length_and_auto_is_none() {
    let read = |text: &str| Option::<StaticAddress>::parse(text);
    let at = |ip: &str, prefix| Some(StaticAddress { ip: ip.parse().unwrap(), prefix });
    assert_eq!(read("192.168.0.64/24").unwrap(), at("192.168.0.64", 24));
    assert_eq!(read("10.1.2.3/8").unwrap(), at("10.1.2.3", 8));
    assert_eq!(read("192.168.0.64").unwrap(), at("192.168.0.64", 24));
    assert_eq!(read("auto").unwrap(), None);
    assert_eq!(read("").unwrap(), None);
    assert!(read("192.168.0.64/33").is_err() && read("192.168.0/24").is_err() && read("::1/64").is_err());
    assert_eq!(at("10.1.2.3", 8).format(), "10.1.2.3/8");
    assert_eq!(None::<StaticAddress>.format(), "auto");
    let mask = |prefix| StaticAddress { ip: Ipv4Addr::UNSPECIFIED, prefix }.mask();
    assert_eq!((mask(24), mask(0), mask(32), mask(20)), (Ipv4Addr::new(255, 255, 255, 0), Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST, Ipv4Addr::new(255, 255, 240, 0)));
}

#[test]
fn a_router_is_an_address_or_none() {
    assert_eq!(Option::<Ipv4Addr>::parse("192.168.0.1").unwrap(), Some(Ipv4Addr::new(192, 168, 0, 1)));
    assert_eq!(Option::<Ipv4Addr>::parse("none").unwrap(), None);
    assert_eq!(Option::<Ipv4Addr>::parse("").unwrap(), None);
    assert!(Option::<Ipv4Addr>::parse("router").is_err());
}

#[test]
fn a_whole_number_or_default_reads_a_number_as_set_and_default_as_not() {
    assert_eq!(<Option<u32> as Type>::parse("0"), Ok(Some(0)));
    assert_eq!(<Option<u32> as Type>::parse("default"), Ok(None));
    assert!(<Option<u32> as Type>::parse("bright").is_err());
    assert_eq!(Some(511).format(), "511");
    assert_eq!(None::<u32>.format(), "default");
}

#[test]
fn every_key_declared_is_one_the_settings_know() {
    // A key left out of the list can't be set: the file refuses what it doesn't know.
    let source = include_str!("keys.rs");
    let listed = &source[source.find("static ALL").unwrap()..];
    let declared: Vec<&str> = source
        .lines()
        .filter_map(|l| l.strip_prefix("pub const ")?.split_once(": Key<").map(|(name, _)| name))
        .collect();
    assert!(declared.len() > 20, "{declared:?}");
    for name in declared {
        assert!(listed.contains(&format!("&{name},")), "{name} isn't in keys::ALL");
    }
}
