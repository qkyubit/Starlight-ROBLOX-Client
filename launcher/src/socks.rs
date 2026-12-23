//! The SOCKS5 (RFC 1928, 1929) pieces for UDP, compiled into both programs: the runtime sends the game's datagrams
//! through a proxy with them, the launcher tries out whether a proxy carries any. TCP is curl's business, but for the
//! password of an HTTP proxy: Roblox's curl does not send one.
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

const PATIENCE: Duration = Duration::from_secs(5);

/// Where a proxy takes datagrams. It lasts as long as the TCP connection that asked for it.
pub struct Relay {
    pub addr: SocketAddr,
    _control: TcpStream,
}

/// Asks `proxy` (`socks5://[user:password@]host:port`) to carry datagrams. Blocks for a few round trips.
pub fn associate(proxy: &str) -> io::Result<Relay> {
    let fail = |text: &str| io::Error::other(text.to_owned());
    let rest = proxy.strip_prefix("socks5://").ok_or_else(|| fail("only a SOCKS5 proxy can carry it"))?;
    let (login, host) = rest.rsplit_once('@').map_or((None, rest), |(l, h)| (Some(l), h));
    let mut last = fail("its address was not found");
    let mut s = host
        .to_socket_addrs()?
        .find_map(|a| TcpStream::connect_timeout(&a, PATIENCE).map_err(|e| last = e).ok())
        .ok_or(last)?;
    s.set_read_timeout(Some(PATIENCE))?;
    s.set_write_timeout(Some(PATIENCE))?;
    s.write_all(if login.is_some() { &[5, 2, 0, 2] } else { &[5, 1, 0] })?;
    let mut two = [0; 2];
    s.read_exact(&mut two)?;
    match (two, login) {
        ([5, 0], _) => {}
        ([5, 2], Some(login)) => {
            let (user, password) = login.split_once(':').unwrap_or((login, ""));
            let mut m = vec![1];
            for part in [plain(user), plain(password)] {
                m.push(u8::try_from(part.len()).map_err(|_| fail("the user name or password is too long"))?);
                m.extend(part);
            }
            s.write_all(&m)?;
            s.read_exact(&mut two)?;
            if two[1] != 0 {
                return Err(fail("it refused the user name or password"));
            }
        }
        ([5, _], _) => return Err(fail("it wants a user name and password")),
        _ => return Err(fail("it is not a SOCKS5 proxy")),
    }
    s.write_all(&[5, 3, 0, 1, 0, 0, 0, 0, 0, 0])?;
    let mut head = [0; 4];
    s.read_exact(&mut head)?;
    if head[1] != 0 {
        return Err(fail("it does not carry UDP"));
    }
    let ip: IpAddr = match head[3] {
        1 => read::<4>(&mut s)?.into(),
        4 => read::<16>(&mut s)?.into(),
        _ => return Err(fail("it answered with a name instead of an address")),
    };
    let port = u16::from_be_bytes(read(&mut s)?);
    // "The address you already use" is written as 0.0.0.0.
    let ip = if ip.is_unspecified() { s.peer_addr()?.ip() } else { ip };
    Ok(Relay { addr: SocketAddr::new(ip.to_canonical(), port), _control: s })
}
fn read<const N: usize>(s: &mut TcpStream) -> io::Result<[u8; N]> {
    let mut b = [0; N];
    s.read_exact(&mut b).map(|()| b)
}
/// `%40` and the like in a user name or password.
fn plain(text: &str) -> Vec<u8> {
    let b = text.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| text.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    out
}

pub const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | (b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { B64[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}
/// The header line that logs in to `http://user:password@host:port`. None: no login, or another kind of proxy.
#[allow(dead_code)] // the runtime's
pub fn http_login(proxy: &str) -> Option<String> {
    let (login, _) = proxy.strip_prefix("http://")?.rsplit_once('@')?;
    let (user, password) = login.split_once(':').unwrap_or((login, ""));
    Some(format!("Proxy-Authorization: Basic {}\r\n", base64_encode(&[&plain(user)[..], b":", &plain(password)].concat())))
}

/// What goes in front of each datagram to `to`; the length is 10 or 22.
pub fn header(to: SocketAddr) -> ([u8; 22], usize) {
    let mut h = [0; 22];
    let at = match to.ip().to_canonical() {
        IpAddr::V4(ip) => {
            h[3] = 1;
            h[4..8].copy_from_slice(&ip.octets());
            8
        }
        IpAddr::V6(ip) => {
            h[3] = 4;
            h[4..20].copy_from_slice(&ip.octets());
            20
        }
    };
    h[at..at + 2].copy_from_slice(&to.port().to_be_bytes());
    (h, at + 2)
}
/// The sender of a datagram from the relay, and where its own bytes start. None: a fragment, or no such datagram.
pub fn sender(d: &[u8]) -> Option<(SocketAddr, usize)> {
    let (ip, at): (IpAddr, usize) = match d.get(..4)? {
        [_, _, 0, 1] => (Ipv4Addr::from(<[u8; 4]>::try_from(d.get(4..8)?).ok()?).into(), 8),
        [_, _, 0, 4] => (Ipv6Addr::from(<[u8; 16]>::try_from(d.get(4..20)?).ok()?).into(), 20),
        _ => return None,
    };
    let port = d.get(at..at + 2)?;
    Some((SocketAddr::new(ip, u16::from_be_bytes([port[0], port[1]])), at + 2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_and_passwords() {
        for a in ["128.116.51.3:62000", "[2606:4700::1111]:53"] {
            let a: SocketAddr = a.parse().unwrap();
            let (h, n) = header(a);
            assert_eq!(sender(&h[..n]), Some((a, n)));
            assert_eq!(sender(&h[..n - 1]), None);
        }
        assert_eq!(header("[::ffff:1.2.3.4]:5".parse().unwrap()).1, 10, "an IPv4 address in IPv6 clothes");
        assert_eq!(sender(&[0, 0, 1, 1, 1, 2, 3, 4, 0, 5]), None, "a fragment");
        assert_eq!(plain("p%40ss%2"), b"p@ss%2");
        assert_eq!(http_login("http://me:p%40ss@h:1").as_deref(), Some("Proxy-Authorization: Basic bWU6cEBzcw==\r\n"));
        assert!(http_login("http://h:1").is_none() && http_login("socks5://me:x@h:1").is_none());
    }
}
