use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listener {
    pub port: u16,
    pub pid: u32,
    pub command: String,
    pub address: String,
}

pub fn supported() -> bool {
    cfg!(target_os = "linux")
}

pub fn tree_pids(root: u32) -> Vec<u32> {
    let parents: HashMap<u32, u32> = all_pids().filter_map(|pid| parent_pid(pid).map(|parent| (pid, parent))).collect();
    let mut tree = HashSet::from([root]);
    loop {
        let before = tree.len();
        for (pid, parent) in &parents {
            if tree.contains(parent) {
                tree.insert(*pid);
            }
        }
        if tree.len() == before {
            break;
        }
    }
    let mut out: Vec<u32> = tree.into_iter().collect();
    out.sort_unstable();
    out
}

pub fn listening_ports(root: u32) -> Vec<u16> {
    if root == 0 {
        return Vec::new();
    }
    let sockets = listen_sockets();
    let ports: BTreeSet<u16> =
        tree_pids(root).into_iter().flat_map(socket_inodes).filter_map(|inode| sockets.get(&inode).map(|socket| socket.port)).collect();
    ports.into_iter().collect()
}

pub fn listeners() -> Vec<Listener> {
    let sockets = listen_sockets();
    let uid = current_uid();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for pid in all_pids() {
        if uid.is_some() && owner(pid) != uid {
            continue;
        }
        for inode in socket_inodes(pid) {
            let Some(socket) = sockets.get(&inode) else { continue };
            if seen.insert((socket.port, pid)) {
                out.push(Listener { port: socket.port, pid, command: command_line(pid), address: socket.address.clone() });
            }
        }
    }
    out.sort_by_key(|listener| (listener.port, listener.pid));
    out
}

pub fn command_line(pid: u32) -> String {
    let joined = std::fs::read(format!("/proc/{pid}/cmdline"))
        .ok()
        .filter(|raw| !raw.is_empty())
        .map(|raw| raw.split(|byte| *byte == 0).filter(|part| !part.is_empty()).map(String::from_utf8_lossy).collect::<Vec<_>>().join(" "));
    let command = joined.unwrap_or_else(|| std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default().trim().to_owned());
    match command.char_indices().nth(300) {
        Some((cut, _)) => format!("{}…", &command[..cut]),
        None => command,
    }
}

struct Socket {
    port: u16,
    address: String,
}

fn all_pids() -> impl Iterator<Item = u32> {
    std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|entry| entry.file_name().to_str()?.parse().ok())
}

fn parent_pid(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

fn socket_inodes(pid: u32) -> Vec<u64> {
    let Ok(entries) = std::fs::read_dir(format!("/proc/{pid}/fd")) else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|entry| std::fs::read_link(entry.path()).ok())
        .filter_map(|target| target.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')?.parse().ok())
        .collect()
}

fn listen_sockets() -> HashMap<u64, Socket> {
    ["/proc/net/tcp", "/proc/net/tcp6"].into_iter().flat_map(|table| parse_table(Path::new(table))).collect()
}

fn parse_table(path: &Path) -> Vec<(u64, Socket)> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    text.lines().skip(1).filter_map(parse_row).collect()
}

fn parse_row(line: &str) -> Option<(u64, Socket)> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.len() < 10 || fields[3] != "0A" {
        return None;
    }
    let inode: u64 = fields[9].parse().ok().filter(|inode| *inode != 0)?;
    let (host, port) = fields[1].split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    Some((inode, Socket { port, address: hex_address(host) }))
}

fn hex_address(hex: &str) -> String {
    let words: Option<Vec<u32>> =
        (0..hex.len() / 8).map(|i| u32::from_str_radix(&hex[i * 8..i * 8 + 8], 16).ok().map(u32::swap_bytes)).collect();
    match words.as_deref() {
        Some([v4]) => Ipv4Addr::from(*v4).to_string(),
        Some([a, b, c, d]) => {
            let mut octets = [0u8; 16];
            for (index, word) in [a, b, c, d].into_iter().enumerate() {
                octets[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
            }
            Ipv6Addr::from(octets).to_string()
        }
        _ => hex.to_owned(),
    }
}

#[cfg(unix)]
fn current_uid() -> Option<u32> {
    Some(rustix::process::getuid().as_raw())
}

#[cfg(not(unix))]
fn current_uid() -> Option<u32> {
    None
}

#[cfg(unix)]
fn owner(pid: u32) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(format!("/proc/{pid}")).ok().map(|meta| meta.uid())
}

#[cfg(not(unix))]
fn owner(_pid: u32) -> Option<u32> {
    None
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn decodes_proc_addresses() {
        assert_eq!(hex_address("0100007F"), "127.0.0.1");
        assert_eq!(hex_address("00000000"), "0.0.0.0");
        assert_eq!(hex_address("00000000000000000000000001000000"), "::1");
    }

    #[test]
    fn parses_only_listening_rows() {
        let listen = "   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 4242 1";
        let established = "   1: 0100007F:1F90 0100007F:D431 01 00000000:00000000 00:00000000 00000000  1000        0 4243 1";
        let (inode, socket) = parse_row(listen).expect("listening row");
        assert_eq!((inode, socket.port, socket.address.as_str()), (4242, 8080, "127.0.0.1"));
        assert!(parse_row(established).is_none());
    }

    #[test]
    fn tree_contains_self() {
        assert!(tree_pids(std::process::id()).contains(&std::process::id()));
    }

    #[test]
    fn finds_own_listening_port() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        assert!(listening_ports(std::process::id()).contains(&port));
        assert!(listeners().iter().any(|l| l.port == port && l.pid == std::process::id()));
    }

    #[test]
    fn command_line_of_self_is_not_empty() {
        assert!(!command_line(std::process::id()).is_empty());
    }
}
