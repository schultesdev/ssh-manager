//! Is there a StatusNotifier watcher on the session bus?
//!
//! Asked with a few bytes of the D-Bus protocol instead of a D-Bus library,
//! with short timeouts, so that the start of the app never waits for a
//! desktop without a tray.

use std::io::{self, Read, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{SocketAddr, UnixStream};
use std::time::Duration;

/// Name of the service that tray hosts offer.
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
/// How long the bus may take for one step.
const TIMEOUT: Duration = Duration::from_millis(400);
/// Largest reply that is read.
const MAX_REPLY: usize = 64 * 1024;

/// Whether a tray is probably shown: the session bus answers and somebody
/// owns the watcher name. `false` on every error.
pub fn host_available() -> bool {
    let Ok(uid) = std::fs::metadata("/proc/self").map(|meta| meta.uid()) else {
        return false;
    };
    let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
    let runtime = std::env::var("XDG_RUNTIME_DIR").ok();
    bus_addresses(address.as_deref(), runtime.as_deref())
        .into_iter()
        .filter_map(|address| connect(&address).ok())
        .any(|stream| name_has_owner(stream, uid, WATCHER).unwrap_or(false))
}

/// One place the session bus may be.
#[derive(Debug, Clone, PartialEq, Eq)]
enum BusAddress {
    Path(String),
    Abstract(String),
}

/// The bus addresses from `DBUS_SESSION_BUS_ADDRESS`, or the default socket.
fn bus_addresses(env: Option<&str>, runtime_dir: Option<&str>) -> Vec<BusAddress> {
    let Some(env) = env.filter(|text| !text.is_empty()) else {
        return runtime_dir
            .map(|dir| vec![BusAddress::Path(format!("{dir}/bus"))])
            .unwrap_or_default();
    };
    env.split(';')
        .filter_map(|entry| entry.strip_prefix("unix:"))
        .filter_map(|options| {
            options.split(',').find_map(|option| {
                let (key, value) = option.split_once('=')?;
                match key {
                    "path" => Some(BusAddress::Path(value.to_owned())),
                    "abstract" => Some(BusAddress::Abstract(value.to_owned())),
                    _ => None,
                }
            })
        })
        .collect()
}

fn connect(address: &BusAddress) -> io::Result<UnixStream> {
    let stream = match address {
        BusAddress::Path(path) => UnixStream::connect(path)?,
        BusAddress::Abstract(name) => {
            UnixStream::connect_addr(&SocketAddr::from_abstract_name(name.as_bytes())?)?
        }
    };
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    Ok(stream)
}

/// Authenticates, says hello and asks the bus daemon who owns `name`.
fn name_has_owner(mut stream: UnixStream, uid: u32, name: &str) -> io::Result<bool> {
    let credentials: String = uid
        .to_string()
        .bytes()
        .map(|b| format!("{b:02x}"))
        .collect();
    stream.write_all(format!("\0AUTH EXTERNAL {credentials}\r\n").as_bytes())?;
    let reply = read_line(&mut stream)?;
    if !reply.starts_with("OK") {
        return Ok(false);
    }
    stream.write_all(b"BEGIN\r\n")?;
    stream.write_all(&method_call(1, "Hello", None))?;
    if read_reply(&mut stream)?.0 != METHOD_RETURN {
        return Ok(false);
    }
    stream.write_all(&method_call(2, "NameHasOwner", Some(name)))?;
    let (kind, body) = read_reply(&mut stream)?;
    Ok(kind == METHOD_RETURN && body.get(..4).is_some_and(|b| b != [0; 4]))
}

fn read_line(stream: &mut impl Read) -> io::Result<String> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while !line.ends_with(b"\r\n") {
        stream.read_exact(&mut byte)?;
        line.push(byte[0]);
        if line.len() > 512 {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}

const METHOD_RETURN: u8 = 2;
const SIGNAL: u8 = 4;

/// Reads messages until a method reply or error; returns its type and body.
fn read_reply(stream: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    loop {
        let mut fixed = [0u8; 16];
        stream.read_exact(&mut fixed)?;
        if fixed[0] != b'l' {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let word = |at: usize| {
            u32::from_le_bytes([fixed[at], fixed[at + 1], fixed[at + 2], fixed[at + 3]]) as usize
        };
        let (body_len, fields_len) = (word(4), word(12));
        let padded = fields_len.div_ceil(8) * 8;
        if body_len > MAX_REPLY || padded > MAX_REPLY {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut rest = vec![0u8; padded + body_len];
        stream.read_exact(&mut rest)?;
        if fixed[1] != SIGNAL {
            return Ok((fixed[1], rest.split_off(padded)));
        }
    }
}

fn align(buffer: &mut Vec<u8>, to: usize) {
    while !buffer.len().is_multiple_of(to) {
        buffer.push(0);
    }
}

fn put_str(buffer: &mut Vec<u8>, text: &str) {
    align(buffer, 4);
    buffer.extend((text.len() as u32).to_le_bytes());
    buffer.extend(text.as_bytes());
    buffer.push(0);
}

/// A header field: code, signature of the variant, then the value.
fn put_field(buffer: &mut Vec<u8>, code: u8, signature: u8, text: &str) {
    align(buffer, 8);
    buffer.push(code);
    buffer.extend([1, signature, 0]);
    if signature == b'g' {
        buffer.push(text.len() as u8);
        buffer.extend(text.as_bytes());
        buffer.push(0);
    } else {
        put_str(buffer, text);
    }
}

/// A call of a method of the bus daemon, with at most one string argument.
fn method_call(serial: u32, member: &str, argument: Option<&str>) -> Vec<u8> {
    const DAEMON: &str = "org.freedesktop.DBus";
    let mut fields = Vec::new();
    put_field(&mut fields, 1, b'o', "/org/freedesktop/DBus");
    put_field(&mut fields, 2, b's', DAEMON);
    put_field(&mut fields, 3, b's', member);
    put_field(&mut fields, 6, b's', DAEMON);
    let mut body = Vec::new();
    if let Some(argument) = argument {
        put_field(&mut fields, 8, b'g', "s");
        put_str(&mut body, argument);
    }
    let mut message = vec![b'l', 1, 0, 1];
    message.extend((body.len() as u32).to_le_bytes());
    message.extend(serial.to_le_bytes());
    message.extend((fields.len() as u32).to_le_bytes());
    message.extend(fields);
    align(&mut message, 8);
    message.extend(body);
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_come_from_the_environment_or_the_default() {
        assert_eq!(
            bus_addresses(Some("unix:path=/run/user/1/bus,guid=ab"), None),
            vec![BusAddress::Path("/run/user/1/bus".into())]
        );
        assert_eq!(
            bus_addresses(Some("unix:abstract=/tmp/dbus-x,guid=ab;tcp:host=h"), None),
            vec![BusAddress::Abstract("/tmp/dbus-x".into())]
        );
        assert_eq!(
            bus_addresses(None, Some("/run/user/7")),
            vec![BusAddress::Path("/run/user/7/bus".into())]
        );
        assert!(bus_addresses(Some("tcp:host=h"), None).is_empty());
        assert!(bus_addresses(None, None).is_empty());
    }

    #[test]
    fn messages_are_laid_out_as_the_protocol_wants() {
        let message = method_call(2, "NameHasOwner", Some("a.b"));
        let word = |at: usize| u32::from_le_bytes(message[at..at + 4].try_into().unwrap()) as usize;
        let (body_len, fields_len) = (word(4), word(12));
        assert_eq!(&message[..4], &[b'l', 1, 0, 1]);
        assert_eq!(word(8), 2);
        assert_eq!(body_len, 4 + 3 + 1);
        assert_eq!(message.len(), 16 + fields_len.div_ceil(8) * 8 + body_len);
        assert_eq!(&message[message.len() - 4..], b"a.b\0");
        assert!(method_call(1, "Hello", None).len().is_multiple_of(8));
    }

    /// A bus daemon that knows `owner` and answers like the real one.
    fn fake_bus(owner: Option<&'static str>) -> UnixStream {
        let (client, mut server) = UnixStream::pair().unwrap();
        client.set_read_timeout(Some(TIMEOUT)).unwrap();
        std::thread::spawn(move || {
            let mut nul = [0u8; 1];
            server.read_exact(&mut nul).unwrap();
            let auth = read_line(&mut server).unwrap();
            assert!(auth.starts_with("AUTH EXTERNAL "), "{auth}");
            server.write_all(b"OK 00112233\r\n").unwrap();
            assert_eq!(read_line(&mut server).unwrap(), "BEGIN\r\n");
            // Both answers come after a signal that must be skipped.
            let mut fixed = [0u8; 16];
            for round in 0..2 {
                server.read_exact(&mut fixed).unwrap();
                let body_len = u32::from_le_bytes(fixed[4..8].try_into().unwrap()) as usize;
                let fields_len = u32::from_le_bytes(fixed[12..16].try_into().unwrap()) as usize;
                let mut rest = vec![0u8; fields_len.div_ceil(8) * 8 + body_len];
                server.read_exact(&mut rest).unwrap();
                let body: Vec<u8> = if round == 0 {
                    let mut name = Vec::new();
                    put_str(&mut name, ":1.9");
                    name
                } else {
                    let asked = String::from_utf8_lossy(&rest[rest.len() - body_len + 4..]);
                    let known = owner.is_some_and(|owner| asked.starts_with(owner));
                    u32::from(known).to_le_bytes().to_vec()
                };
                let signal = [b'l', SIGNAL, 0, 1, 0, 0, 0, 0, 9, 0, 0, 0, 0, 0, 0, 0];
                server.write_all(&signal).unwrap();
                let mut message = vec![b'l', METHOD_RETURN, 0, 1];
                message.extend((body.len() as u32).to_le_bytes());
                message.extend(1u32.to_le_bytes());
                message.extend(0u32.to_le_bytes());
                message.extend(body);
                server.write_all(&message).unwrap();
            }
        });
        client
    }

    #[test]
    fn the_watcher_is_found_or_not() {
        let found = name_has_owner(fake_bus(Some(WATCHER)), 1000, WATCHER);
        assert!(found.unwrap());
        let missing = name_has_owner(fake_bus(None), 1000, WATCHER);
        assert!(!missing.unwrap());
    }

    #[test]
    fn a_bus_that_refuses_is_no_host() {
        let (client, mut server) = UnixStream::pair().unwrap();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 64];
            let _ = server.read(&mut buffer);
            let _ = server.write_all(b"REJECTED EXTERNAL\r\n");
        });
        assert!(!name_has_owner(client, 1, WATCHER).unwrap());
    }
}
