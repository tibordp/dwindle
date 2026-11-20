//! A flattened device tree, written from the one the running kernel has in `/proc/device-tree`,
//! for a kernel booted by kexec on a board that boots with a device tree (the Kindle basic
//! 10th generation). It's the tree as the bootloader handed it over, with what it filled in,
//! but for `/chosen`: the command line is the one given, and there's no initrd. On rex, the eMMC
//! goes to the kernel's own driver (see [`emmc_to_our_driver`]), and on the Paperwhite 4 the
//! panel's pixel clock is given its source (see [`pixel_clock`]).
//!
//! `/proc/device-tree` has every node as a directory and every property as a file; the
//! `name` files are the nodes' own names again, which a flattened tree keeps in the nodes.
//! It has no `/memreserve/` entries, which the Kindle's tree has none of either.

use std::io;
use std::path::Path;

use crate::board::PixelClock;

const MAGIC: u32 = 0xd00d_feed;
const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROP: u32 = 3;
const END: u32 = 9;
/// The header of version 17, which the kernel reads from version 16 on.
const HEADER: usize = 40;

struct Node {
    name: String,
    properties: Vec<(String, Vec<u8>)>,
    children: Vec<Node>,
}

/// The running kernel's device tree, flattened, with `bootargs` as its command line.
pub fn from_live(bootargs: &str) -> io::Result<Vec<u8>> {
    from_dir(Path::new("/proc/device-tree"), bootargs, crate::board::get().panel.pixel_clock.as_ref())
}

fn from_dir(root: &Path, bootargs: &str, clock: Option<&PixelClock>) -> io::Result<Vec<u8>> {
    let mut tree = read(root, String::new())?;
    emmc_to_our_driver(&mut tree);
    if let Some(clock) = clock {
        pixel_clock(&mut tree, clock);
    }
    match tree.children.iter_mut().find(|n| n.name == "chosen") {
        Some(chosen) => set_chosen(chosen, bootargs),
        None => {
            let mut chosen = Node { name: "chosen".into(), properties: Vec::new(), children: Vec::new() };
            set_chosen(&mut chosen, bootargs);
            tree.children.push(chosen);
        }
    }
    Ok(flatten(&tree))
}

/// `/chosen` with the command line given and no initrd, which a kernel booted by kexec here
/// doesn't have.
fn set_chosen(chosen: &mut Node, bootargs: &str) {
    chosen.properties.retain(|(name, _)| !matches!(name.as_str(), "bootargs" | "linux,initrd-start" | "linux,initrd-end"));
    let mut value = bootargs.as_bytes().to_vec();
    value.push(0);
    chosen.properties.push(("bootargs".into(), value));
}

/// Amazon's kernel reaches a rex Kindle's eMMC only through Lab126's
/// "Falcon" code, which the bootloader leaves in RAM, and which never returns when a kernel
/// started by kexec calls it a second time. Its tree has the eMMC's controller as `falcon_blk`,
/// with `nofalcon` to keep the SD/MMC driver off it. Here, the controller gets the
/// `compatible` of the other SD/MMC controllers beside it, so that driver takes it, and is
/// marked `non-removable`, which Lab126 spells `no-removable`.
fn emmc_to_our_driver(node: &mut Node) {
    let ours = node.children.iter().find_map(|child| {
        let compatible = property(child, "compatible")?;
        compatible.split(|b| *b == 0).any(|c| c.ends_with(b"-usdhc")).then(|| compatible.to_vec())
    });
    for child in &mut node.children {
        match (&ours, property(child, "compatible")) {
            (Some(ours), Some(b"falcon_blk\0")) => {
                let ours = ours.clone();
                child.properties.retain(|(name, _)| !matches!(name.as_str(), "compatible" | "nofalcon" | "no-removable"));
                child.properties.push(("compatible".into(), ours));
                child.properties.push(("non-removable".into(), Vec::new()));
            }
            _ => emmc_to_our_driver(child),
        }
    }
}

/// The panel's pixel clock's source, as `assigned-clocks` on the EPDC's node, which the kernel
/// sets up before the panel's driver starts: the mux takes the source, and the source is set to
/// its rate. The clock controller is the one the node's own `clocks` names first.
fn pixel_clock(node: &mut Node, clock: &PixelClock) {
    let epdc = property(node, "compatible").is_some_and(|c| c.split(|b| *b == 0).any(|c| c == b"fsl,imx7d-epdc"));
    if let (true, Some(controller)) = (epdc, property(node, "clocks").and_then(|c| c.get(..4)).map(<[u8]>::to_vec)) {
        let cells = |words: &[u32]| words.iter().flat_map(|w| w.to_be_bytes()).collect::<Vec<u8>>();
        let controller = u32::from_be_bytes(controller.try_into().unwrap_or_default());
        node.properties.retain(|(name, _)| !name.starts_with("assigned-clock"));
        node.properties.push(("assigned-clocks".into(), cells(&[controller, clock.mux, controller, clock.source])));
        node.properties.push(("assigned-clock-parents".into(), cells(&[controller, clock.source])));
        // 0 leaves the mux's rate to its source.
        node.properties.push(("assigned-clock-rates".into(), cells(&[0, clock.rate])));
        return;
    }
    for child in &mut node.children {
        pixel_clock(child, clock);
    }
}

fn property<'a>(node: &'a Node, name: &str) -> Option<&'a [u8]> {
    node.properties.iter().find(|(n, _)| n == name).map(|(_, value)| value.as_slice())
}

/// A node from its directory: properties and subnodes, each in name order.
fn read(dir: &Path, name: String) -> io::Result<Node> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<io::Result<_>>()?;
    entries.sort_by_key(|e| e.file_name());
    let mut node = Node { name, properties: Vec::new(), children: Vec::new() };
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_dir() {
            node.children.push(read(&entry.path(), name)?);
        } else if name != "name" {
            node.properties.push((name, std::fs::read(entry.path())?));
        }
    }
    Ok(node)
}

fn flatten(root: &Node) -> Vec<u8> {
    let mut structure = Vec::new();
    let mut strings: Vec<u8> = Vec::new();
    write_node(root, &mut structure, &mut strings);
    structure.extend_from_slice(&END.to_be_bytes());

    // The header, the empty reservation map, the structure and the strings, in that order.
    let reservations = HEADER.next_multiple_of(8);
    let at_structure = reservations + 16;
    let at_strings = at_structure + structure.len();
    let total = at_strings + strings.len();
    let mut out = Vec::with_capacity(total);
    for word in [
        MAGIC,
        total as u32,
        at_structure as u32,
        at_strings as u32,
        reservations as u32,
        17,
        16,
        0,
        strings.len() as u32,
        structure.len() as u32,
    ] {
        out.extend_from_slice(&word.to_be_bytes());
    }
    out.resize(reservations + 16, 0);
    out.extend_from_slice(&structure);
    out.extend_from_slice(&strings);
    out
}

fn write_node(node: &Node, out: &mut Vec<u8>, strings: &mut Vec<u8>) {
    out.extend_from_slice(&BEGIN_NODE.to_be_bytes());
    out.extend_from_slice(node.name.as_bytes());
    out.push(0);
    out.resize(out.len().next_multiple_of(4), 0);
    for (name, value) in &node.properties {
        out.extend_from_slice(&PROP.to_be_bytes());
        out.extend_from_slice(&(value.len() as u32).to_be_bytes());
        out.extend_from_slice(&string_at(strings, name).to_be_bytes());
        out.extend_from_slice(value);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    for child in &node.children {
        write_node(child, out, strings);
    }
    out.extend_from_slice(&END_NODE.to_be_bytes());
}

/// Where `name` is in the strings block, which it's added to if it isn't there yet.
fn string_at(strings: &mut Vec<u8>, name: &str) -> u32 {
    let mut at = 0;
    for piece in strings.split(|b| *b == 0) {
        if piece == name.as_bytes() && at < strings.len() {
            return at as u32;
        }
        at += piece.len() + 1;
    }
    let at = strings.len();
    strings.extend_from_slice(name.as_bytes());
    strings.push(0);
    at as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(b: &[u8], at: usize) -> u32 {
        u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
    }

    /// The tree read back from `blob`, as paths of nodes and their properties, in order.
    fn read_back(blob: &[u8]) -> Vec<String> {
        let (at_structure, at_strings) = (word(blob, 8) as usize, word(blob, 12) as usize);
        let string = |at: usize| {
            let s = &blob[at_strings + at..];
            String::from_utf8_lossy(&s[..s.iter().position(|b| *b == 0).unwrap()]).into_owned()
        };
        let (mut at, mut path, mut out) = (at_structure, Vec::<String>::new(), Vec::new());
        loop {
            let token = word(blob, at);
            at += 4;
            match token {
                BEGIN_NODE => {
                    let end = at + blob[at..].iter().position(|b| *b == 0).unwrap();
                    path.push(String::from_utf8_lossy(&blob[at..end]).into_owned());
                    out.push(format!("node {}", path.join("/")));
                    at = (end + 1).next_multiple_of(4);
                }
                PROP => {
                    let (len, name) = (word(blob, at) as usize, word(blob, at + 4) as usize);
                    let value = &blob[at + 8..at + 8 + len];
                    out.push(format!("{} = {:?}", string(name), String::from_utf8_lossy(value)));
                    at = (at + 8 + len).next_multiple_of(4);
                }
                END_NODE => {
                    path.pop();
                }
                END => return out,
                other => panic!("token {other} at {at}"),
            }
        }
    }

    #[test]
    fn the_live_tree_is_written_with_our_command_line_and_no_initrd() {
        let root = std::env::temp_dir().join(format!("dwindle-fdt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let write = |path: &str, value: &[u8]| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, value).unwrap();
        };
        write("compatible", b"amzn,imx6sll-rex\0fsl,imx6sll\0");
        write("name", b"\0");
        write("chosen/bootargs", b"console=ttymxc0 root=/dev/mmcblk1p8\0");
        write("chosen/linux,initrd-start", &[0x84, 0, 0, 0]);
        write("chosen/name", b"chosen\0");
        write("memory/reg", &[0x80, 0, 0, 0, 0x20, 0, 0, 0]);
        write("memory/device_type", b"memory\0");
        let blob = from_dir(&root, "console=ttymxc0 init=/sbin/dwindle.main", None).unwrap();
        std::fs::remove_dir_all(&root).unwrap();

        assert_eq!(word(&blob, 0), MAGIC);
        assert_eq!(word(&blob, 4) as usize, blob.len());
        let got = read_back(&blob);
        let want = [
            "node ".to_owned(),
            format!("compatible = {:?}", "amzn,imx6sll-rex\0fsl,imx6sll\0"),
            "node /chosen".to_owned(),
            format!("bootargs = {:?}", "console=ttymxc0 init=/sbin/dwindle.main\0"),
            "node /memory".to_owned(),
            format!("device_type = {:?}", "memory\0"),
            format!("reg = {:?}", String::from_utf8_lossy(&[0x80, 0, 0, 0, 0x20, 0, 0, 0])),
        ];
        assert_eq!(got, want, "no name properties, no initrd, our command line");
    }

    #[test]
    fn the_emmc_goes_from_falcon_to_the_sd_mmc_driver() {
        let node = |name: &str, properties: &[(&str, &[u8])]| Node {
            name: name.into(),
            properties: properties.iter().map(|(n, v)| (n.to_string(), v.to_vec())).collect(),
            children: Vec::new(),
        };
        let mut bus = node("aips-bus@02100000", &[]);
        bus.children.push(node("usdhc@02190000", &[("compatible", b"fsl,imx6sll-usdhc\0fsl,imx7d-usdhc\0"), ("wifi-host", b"")]));
        bus.children.push(node("usdhc@02194000", &[("bus-width", &[0, 0, 0, 8]), ("compatible", b"falcon_blk\0"), ("no-removable", b""), ("nofalcon", b"")]));
        let mut root = node("", &[]);
        root.children.push(bus);
        emmc_to_our_driver(&mut root);
        let emmc = &root.children[0].children[1];
        let names: Vec<&str> = emmc.properties.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["bus-width", "compatible", "non-removable"]);
        assert_eq!(property(emmc, "compatible"), Some(&b"fsl,imx6sll-usdhc\0fsl,imx7d-usdhc\0"[..]));
        assert_eq!(property(&root.children[0].children[0], "wifi-host"), Some(&b""[..]), "the Wi-Fi's controller is as it was");
    }

    #[test]
    fn the_panels_pixel_clock_is_given_its_source_on_the_epdcs_node() {
        let node = |name: &str, properties: &[(&str, &[u8])]| Node {
            name: name.into(),
            properties: properties.iter().map(|(n, v)| (n.to_string(), v.to_vec())).collect(),
            children: Vec::new(),
        };
        let mut bus = node("aips-bus@02000000", &[]);
        bus.children.push(node("epdc@020f4000", &[("clocks", &[0, 0, 0, 2, 0, 0, 0, 0x7f, 0, 0, 0, 2, 0, 0, 0, 0x80]), ("compatible", b"fsl,imx6sll-epdc\0fsl,imx7d-epdc\0")]));
        bus.children.push(node("lcdif@020f8000", &[("clocks", &[0, 0, 0, 2, 0, 0, 0, 0x7e])]));
        let mut root = node("", &[]);
        root.children.push(bus);
        pixel_clock(&mut root, &PixelClock { mux: 69, source: 41, rate: 320_000_000 });
        let epdc = &root.children[0].children[0];
        assert_eq!(property(epdc, "assigned-clocks"), Some(&[0, 0, 0, 2, 0, 0, 0, 69, 0, 0, 0, 2, 0, 0, 0, 41][..]));
        assert_eq!(property(epdc, "assigned-clock-parents"), Some(&[0, 0, 0, 2, 0, 0, 0, 41][..]));
        assert_eq!(property(epdc, "assigned-clock-rates"), Some(&[0, 0, 0, 0, 0x13, 0x12, 0xd0, 0][..]));
        assert_eq!(root.children[0].children[1].properties.len(), 1, "nothing else is touched");
    }

    #[test]
    fn a_property_name_is_in_the_strings_once() {
        let mut strings = Vec::new();
        assert_eq!(string_at(&mut strings, "reg"), 0);
        assert_eq!(string_at(&mut strings, "compatible"), 4);
        assert_eq!(string_at(&mut strings, "reg"), 0);
        assert_eq!(strings, b"reg\0compatible\0");
    }
}
