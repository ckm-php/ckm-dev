//! Who holds a port (Linux), for the Settings page: free, a process of
//! this user, or a program of another user. Read-only and without root:
//! the listener comes from `/proc/net/tcp` and `/proc/net/tcp6` (its inode
//! and uid), and the program name is looked up only among this user's own
//! processes (`/proc/<pid>/fd` links to `socket:[<inode>]`, then `comm`),
//! within a bound. Nothing is reassigned (D15). Whether a holder is
//! CK Dev's is the caller's call, from the engine's service status.
//!
//! Only a listener that stops a bind on `127.0.0.1` counts (D20: services
//! bind loopback): one on `127.0.0.1`, on the wildcard address, or on their
//! IPv6 forms. A listener on another address leaves the port free for us.
//!
//! Linux only so far (D26): macOS and Windows answer "not supported on this
//! OS yet".

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde::Serialize;

use crate::error::Result;

/// A TCP socket in the listen state, from one `/proc/net/tcp*` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Listener {
    pub address: IpAddr,
    pub port: u16,
    pub inode: u64,
    pub uid: u32,
}

/// Who listens on a port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Holder {
    Free,
    /// A process of this user; `program` is its `comm`.
    Process {
        pid: u32,
        program: String,
    },
    /// A listener of this user whose process was not found within the
    /// bound (or has just exited).
    ThisUser,
    /// A listener of another user; `user` is the name when it resolves.
    OtherUser {
        uid: u32,
        user: Option<String>,
    },
}

/// The kernel's `TCP_LISTEN` state, as `/proc/net/tcp` prints it.
const LISTEN_STATE: &str = "0A";

/// The listeners in the text of `/proc/net/tcp` or `/proc/net/tcp6`.
/// Lines that do not parse (the header among them), and sockets not in the
/// listen state, are skipped.
pub fn parse_listeners(text: &str) -> Vec<Listener> {
    text.lines().filter_map(parse_line).collect()
}

/// `sl local rem st tx:rx tr:when retrnsmt uid timeout inode …`.
fn parse_line(line: &str) -> Option<Listener> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.len() < 10 || fields[3] != LISTEN_STATE {
        return None;
    }
    let (address, port) = fields[1].split_once(':')?;
    if port.len() != 4 || !port.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(Listener {
        address: parse_address(address)?,
        port: u16::from_str_radix(port, 16).ok()?,
        inode: fields[9].parse().ok()?,
        uid: fields[7].parse().ok()?,
    })
}

/// The kernel prints each 32-bit word of the address as a host-order
/// number in hex: 8 digits for IPv4, 32 for IPv6.
fn parse_address(hex: &str) -> Option<IpAddr> {
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let word = |i: usize| -> Option<[u8; 4]> {
        let digits = hex.get(i * 8..i * 8 + 8)?;
        Some(u32::from_str_radix(digits, 16).ok()?.to_ne_bytes())
    };
    match hex.len() {
        8 => Some(IpAddr::V4(Ipv4Addr::from(word(0)?))),
        32 => {
            let mut bytes = [0u8; 16];
            for (i, chunk) in bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                *chunk = word(i)?;
            }
            Some(IpAddr::V6(Ipv6Addr::from(bytes)))
        }
        _ => None,
    }
}

/// Who holds `port` on the loopback or any address now.
pub fn holder(port: u16) -> Result<Holder> {
    imp::holder(port)
}

#[cfg(target_os = "linux")]
mod imp {
    use std::fs;
    use std::io::{self, Read};
    use std::net::{IpAddr, Ipv4Addr};
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    use super::{Holder, Listener, parse_listeners};
    use crate::error::{Error, Result};

    /// At most this many processes are looked at for a program name.
    const MAX_PROCESSES: usize = 32_768;
    /// At most this many descriptor links are read over all processes.
    const MAX_FD_LINKS: usize = 262_144;
    /// `/etc/passwd` is read up to this size.
    const MAX_PASSWD_BYTES: u64 = 4 * 1024 * 1024;
    /// A shown program or user name is cut to this many characters.
    const MAX_NAME_CHARS: usize = 64;

    pub(super) fn holder(port: u16) -> Result<Holder> {
        let proc = Path::new("/proc");
        let mut listeners = parse_listeners(&read_table(&proc.join("net/tcp"))?);
        // No `tcp6` table when IPv6 is off.
        match read_table(&proc.join("net/tcp6")) {
            Ok(text) => listeners.extend(parse_listeners(&text)),
            Err(Error::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let own_uid = ck_sys::unix::effective_uid();
        Ok(decide(
            &listeners,
            port,
            own_uid,
            |inodes| find_process(proc, own_uid, inodes),
            |uid| user_name(Path::new("/etc/passwd"), uid),
        ))
    }

    fn read_table(path: &Path) -> Result<String> {
        fs::read_to_string(path).map_err(|e| Error::io("read", path, e))
    }

    /// The holder of `port` among `listeners`: a listener of this user
    /// first (its process found by `find`), else another user's (named by
    /// `name`).
    pub(super) fn decide(
        listeners: &[Listener],
        port: u16,
        own_uid: u32,
        find: impl FnOnce(&[u64]) -> Option<(u32, String)>,
        name: impl FnOnce(u32) -> Option<String>,
    ) -> Holder {
        let here: Vec<&Listener> = listeners
            .iter()
            .filter(|listener| listener.port == port && blocks_loopback(listener.address))
            .collect();
        let Some(first) = here.first() else {
            return Holder::Free;
        };
        let own: Vec<u64> = here
            .iter()
            .filter(|listener| listener.uid == own_uid)
            .map(|listener| listener.inode)
            .collect();
        if own.is_empty() {
            return Holder::OtherUser {
                uid: first.uid,
                user: name(first.uid),
            };
        }
        match find(&own) {
            Some((pid, program)) => Holder::Process { pid, program },
            None => Holder::ThisUser,
        }
    }

    /// Whether a listener on `address` stops a bind on `127.0.0.1`.
    pub(super) fn blocks_loopback(address: IpAddr) -> bool {
        let blocks = |v4: Ipv4Addr| v4 == Ipv4Addr::LOCALHOST || v4.is_unspecified();
        match address {
            IpAddr::V4(v4) => blocks(v4),
            IpAddr::V6(v6) => v6.is_unspecified() || v6.to_ipv4_mapped().is_some_and(blocks),
        }
    }

    /// The pid and `comm` of a process of `own_uid` (`/proc/<pid>` owned by
    /// it) holding one of the `inodes`; `None` when none is found within
    /// the bounds. Processes that vanish or refuse a read are skipped.
    pub(super) fn find_process(proc: &Path, own_uid: u32, inodes: &[u64]) -> Option<(u32, String)> {
        let wanted: Vec<String> = inodes
            .iter()
            .map(|inode| format!("socket:[{inode}]"))
            .collect();
        let mut links = 0usize;
        let processes = fs::read_dir(proc).ok()?.flatten().filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse::<u32>().ok()?;
            Some((pid, entry.path()))
        });
        for (pid, dir) in processes.take(MAX_PROCESSES) {
            let Ok(meta) = fs::symlink_metadata(&dir) else {
                continue;
            };
            if !meta.is_dir() || meta.uid() != own_uid {
                continue;
            }
            let Ok(fds) = fs::read_dir(dir.join("fd")) else {
                continue;
            };
            for fd in fds.flatten() {
                links += 1;
                if links > MAX_FD_LINKS {
                    return None;
                }
                let Ok(target) = fs::read_link(fd.path()) else {
                    continue;
                };
                if wanted
                    .iter()
                    .any(|want| target.as_os_str() == want.as_str())
                {
                    let comm = fs::read_to_string(dir.join("comm")).ok()?;
                    return Some((pid, clean_name(comm.trim_end_matches('\n'))?));
                }
            }
        }
        None
    }

    /// The name of `uid` from the `passwd` file; `None` when it is not
    /// there (a directory user, a deleted account).
    pub(super) fn user_name(passwd: &Path, uid: u32) -> Option<String> {
        let mut bytes = Vec::new();
        fs::File::open(passwd)
            .ok()?
            .take(MAX_PASSWD_BYTES)
            .read_to_end(&mut bytes)
            .ok()?;
        let text = String::from_utf8_lossy(&bytes);
        text.lines().find_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next()?;
            let _password = fields.next()?;
            let found: u32 = fields.next()?.parse().ok()?;
            if found == uid { clean_name(name) } else { None }
        })
    }

    /// A process or user name for display: control, line-separator and
    /// bidi characters become `?` (a process sets its own `comm`), cut to
    /// a bound; `None` when empty.
    pub(super) fn clean_name(name: &str) -> Option<String> {
        let cleaned: String = name
            .chars()
            .take(MAX_NAME_CHARS)
            .map(|c| if is_unsafe(c) { '?' } else { c })
            .collect();
        (!cleaned.trim().is_empty()).then_some(cleaned)
    }

    fn is_unsafe(c: char) -> bool {
        c.is_control()
            || matches!(
                c,
                '\u{2028}'
                    | '\u{2029}'
                    | '\u{200E}'
                    | '\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
            )
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::Holder;
    use crate::error::{Error, Result};

    pub(super) fn holder(port: u16) -> Result<Holder> {
        let _ = port;
        Err(Error::Internal(
            "the port check is not supported on this OS yet (D26)".to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A synthetic table: two listeners, one connection and a bad line.
    /// Addresses are in the kernel's host-order words (little-endian).
    const TCP: &str = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:22C4 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 4242 1 0000000000000000 100 0 0 10 0
   1: 00000000:3459 00000000:0000 0A 00000000:00000000 00:00000000 00000000   115        0 5151 1 0000000000000000 100 0 0 10 0
   2: 0100007F:22C4 0100007F:A000 01 00000000:00000000 00:00000000 00000000  1000        0 6000 1 0000000000000000 20 4 30 10 -1
   3: garbage
";

    const TCP6: &str = "\
  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000000000000000000001000000:20FB 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 7070 1 0000000000000000 100 0 0 10 0
   1: 0000000000000000FFFF00000100007F:20FB 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 8080 1 0000000000000000 100 0 0 10 0
";

    #[cfg(target_endian = "little")]
    #[test]
    fn the_parser_reads_listeners_and_skips_the_rest() {
        assert_eq!(
            parse_listeners(TCP),
            vec![
                Listener {
                    address: IpAddr::V4(Ipv4Addr::LOCALHOST),
                    port: 8900,
                    inode: 4242,
                    uid: 1000,
                },
                Listener {
                    address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                    port: 13401,
                    inode: 5151,
                    uid: 115,
                },
            ]
        );
        assert_eq!(
            parse_listeners(TCP6),
            vec![
                Listener {
                    address: IpAddr::V6(Ipv6Addr::LOCALHOST),
                    port: 8443,
                    inode: 7070,
                    uid: 1000,
                },
                Listener {
                    address: IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped()),
                    port: 8443,
                    inode: 8080,
                    uid: 1000,
                },
            ]
        );
    }

    #[cfg(all(target_os = "linux", target_endian = "little"))]
    #[test]
    fn the_holder_lookup_names_this_users_process_or_the_other_user() {
        use std::fs;
        use std::os::unix::fs::{MetadataExt, symlink};

        use super::imp::{blocks_loopback, decide, find_process, user_name};
        use crate::test_support::TempDir;

        // A fixture `/proc`: process 100 holds socket 4242, process 200 does
        // not; `self` is not a pid.
        let root = TempDir::new("portcheck");
        let proc = root.path().join("proc");
        for (pid, links, comm) in [
            (
                "100",
                vec![("0", "/dev/null"), ("3", "socket:[4242]")],
                "nginx\n",
            ),
            ("200", vec![("0", "socket:[9999]")], "other\n"),
        ] {
            let fd = proc.join(pid).join("fd");
            fs::create_dir_all(&fd).unwrap();
            for (name, target) in links {
                symlink(target, fd.join(name)).unwrap();
            }
            fs::write(proc.join(pid).join("comm"), comm).unwrap();
        }
        fs::create_dir_all(proc.join("self")).unwrap();
        let own_uid = fs::metadata(root.path()).unwrap().uid();

        let passwd = root.path().join("passwd");
        fs::write(
            &passwd,
            "root:x:0:0:root:/root:/bin/bash\nmysql:x:115:120::/nonexistent:/bin/false\n",
        )
        .unwrap();

        let tcp = TCP.replace(" 1000 ", &format!(" {own_uid} "));
        let listeners = parse_listeners(&tcp);
        let lookup = |port| {
            decide(
                &listeners,
                port,
                own_uid,
                |inodes| find_process(&proc, own_uid, inodes),
                |uid| user_name(&passwd, uid),
            )
        };

        assert_eq!(
            lookup(8900),
            Holder::Process {
                pid: 100,
                program: "nginx".to_owned(),
            }
        );
        assert_eq!(
            lookup(13401),
            Holder::OtherUser {
                uid: 115,
                user: Some("mysql".to_owned()),
            }
        );
        assert_eq!(lookup(13306), Holder::Free);

        // Our listener without a process found within the bound.
        assert_eq!(find_process(&proc, own_uid, &[5555]), None);
        // Another user's processes are never searched.
        assert_eq!(find_process(&proc, own_uid.wrapping_add(1), &[4242]), None);
        // An unknown uid has no name.
        assert_eq!(user_name(&passwd, 4321), None);

        // Only loopback and wildcard listeners block a bind on 127.0.0.1.
        assert!(blocks_loopback(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(blocks_loopback(IpAddr::V6(Ipv6Addr::UNSPECIFIED)));
        assert!(blocks_loopback(IpAddr::V6(
            Ipv4Addr::LOCALHOST.to_ipv6_mapped()
        )));
        assert!(!blocks_loopback(IpAddr::V6(Ipv6Addr::LOCALHOST)));
        assert!(!blocks_loopback(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5))));

        // A program that renames itself with control characters is shown
        // safely.
        fs::write(proc.join("100").join("comm"), "evil\u{1b}[2J\u{202e}\n").unwrap();
        assert_eq!(
            lookup(8900),
            Holder::Process {
                pid: 100,
                program: "evil?[2J?".to_owned(),
            }
        );
    }
}
