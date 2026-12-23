//! `STARLIGHT_PROXY_UDP=1`: the client's datagrams (game and voice) go through the SOCKS5 proxy in `STARLIGHT_PROXY`,
//! and nothing goes around it: without a proxy that carries UDP they fail. Local addresses are reached directly.
//! Its web traffic follows `https_proxy` and the like, which the launcher sets; Roblox's curl only leaves out an HTTP
//! proxy's password, which `login` adds.
use crate::socks;
use std::collections::HashMap;
use std::ffi::c_int;
use std::mem::{size_of, zeroed};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV6};
use std::sync::Mutex;

#[derive(Default)]
struct Socket {
    /// Where `connect` pointed it.
    peer: Option<SocketAddr>,
    /// The proxy's answer, once something was sent. An error stays: asking again would block again.
    relay: Option<Result<socks::Relay, ()>>,
    v6: bool,
}
static SOCKETS: Mutex<Option<HashMap<c_int, Socket>>> = Mutex::new(None);

fn proxy() -> Option<&'static str> {
    #[cfg(test)]
    return tests::PROXY.get().map(String::as_str);
    #[cfg(not(test))]
    {
        static P: std::sync::LazyLock<Option<String>> =
            std::sync::LazyLock::new(|| std::env::var_os("STARLIGHT_PROXY_UDP").and_then(|_| std::env::var("STARLIGHT_PROXY").ok()));
        P.as_deref()
    }
}
/// `send` of the request that opens a connection through an HTTP proxy with a password. None: something else.
pub fn login(fd: c_int, data: &[u8], flags: c_int) -> Option<isize> {
    static LINE: std::sync::LazyLock<Option<String>> =
        std::sync::LazyLock::new(|| std::env::var("STARLIGHT_PROXY").ok().and_then(|p| socks::http_login(&p)));
    let line = LINE.as_ref()?;
    let request = data.strip_suffix(b"\r\n").filter(|d| d.starts_with(b"CONNECT ") && d.ends_with(b"\r\n"))?;
    let all = [request, line.as_bytes(), b"\r\n"].concat();
    let r = unsafe { libc::send(fd, all.as_ptr().cast(), all.len(), flags) };
    // The first few hundred bytes of a connection leave whole or not at all.
    Some(if r == all.len() as isize { data.len() as isize } else { -1 })
}
pub fn on() -> bool {
    proxy().is_some()
}
fn with<R>(fd: c_int, f: impl FnOnce(&mut Socket) -> R) -> R {
    f(SOCKETS.lock().unwrap().get_or_insert_default().entry(fd).or_default())
}
fn known<R>(fd: c_int, f: impl FnOnce(&Socket) -> Option<R>) -> Option<R> {
    SOCKETS.lock().unwrap().as_ref()?.get(&fd).and_then(f)
}

/// This computer and its own network.
fn near(a: SocketAddr) -> bool {
    match a.ip().to_canonical() {
        IpAddr::V4(ip) => (ip.is_loopback() && !cfg!(test)) || ip.is_private() || ip.is_link_local() || ip.is_multicast() || ip.is_broadcast() || ip.is_unspecified(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local() || ip.is_multicast() || ip.is_unspecified(),
    }
}
fn option(fd: c_int, name: c_int) -> c_int {
    let (mut v, mut l): (c_int, u32) = (0, 4);
    unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, name, (&raw mut v).cast(), &mut l) };
    v
}
fn from_storage(a: &libc::sockaddr_storage) -> Option<SocketAddr> {
    let p = &raw const *a;
    match a.ss_family as c_int {
        libc::AF_INET => {
            let a = unsafe { &*p.cast::<libc::sockaddr_in>() };
            Some(SocketAddr::new(Ipv4Addr::from(u32::from_be(a.sin_addr.s_addr)).into(), u16::from_be(a.sin_port)))
        }
        libc::AF_INET6 => {
            let a = unsafe { &*p.cast::<libc::sockaddr_in6>() };
            Some(SocketAddrV6::new(a.sin6_addr.s6_addr.into(), u16::from_be(a.sin6_port), 0, a.sin6_scope_id).into())
        }
        _ => None,
    }
}
/// For a socket of that family: an IPv6 one names IPv4 addresses `::ffff:1.2.3.4`.
fn to_storage(a: SocketAddr, v6: bool) -> (libc::sockaddr_storage, u32) {
    let mut out: libc::sockaddr_storage = unsafe { zeroed() };
    let p = &raw mut out;
    match a.ip() {
        IpAddr::V4(ip) if !v6 => {
            let o = unsafe { &mut *p.cast::<libc::sockaddr_in>() };
            (o.sin_family, o.sin_port, o.sin_addr.s_addr) = (libc::AF_INET as u16, a.port().to_be(), u32::from(ip).to_be());
            (out, size_of::<libc::sockaddr_in>() as u32)
        }
        ip => {
            let o = unsafe { &mut *p.cast::<libc::sockaddr_in6>() };
            (o.sin6_family, o.sin6_port) = (libc::AF_INET6 as u16, a.port().to_be());
            o.sin6_addr.s6_addr = match ip {
                IpAddr::V4(ip) => ip.to_ipv6_mapped().octets(),
                IpAddr::V6(ip) => ip.octets(),
            };
            (out, size_of::<libc::sockaddr_in6>() as u32)
        }
    }
}

/// `connect`: a datagram socket only remembers its peer (its first datagram asks the proxy). A TCP connection that does not
/// go to the proxy would go around it (voice tries that when UDP fails): refused, returns false.
pub fn connect(fd: c_int, to: &libc::sockaddr_storage) -> bool {
    let (Some(proxy), Some(to)) = (proxy(), from_storage(to)) else { return true };
    if near(to) {
        return true;
    }
    if option(fd, libc::SO_TYPE) == libc::SOCK_DGRAM {
        with(fd, |s| s.peer = Some(to));
        return true;
    }
    if proxy.rsplit(':').next().and_then(|p| p.parse().ok()) == Some(to.port()) {
        return true;
    }
    eprintln!("starlight-rt: a TCP connection to {to} would go around the proxy: refused");
    unsafe { *libc::__errno_location() = libc::EHOSTUNREACH };
    false
}
pub fn close(fd: c_int) {
    if on() {
        let gone = SOCKETS.lock().unwrap().as_mut().and_then(|s| s.remove(&fd));
        drop(gone); // closes the proxy's connection, outside the lock
    }
}

/// The relay of a datagram socket. None: not one.
fn relay(fd: c_int) -> Option<Result<(SocketAddr, bool), ()>> {
    let answer = |s: &Socket| s.relay.as_ref().map(|r| r.as_ref().map(|r| (r.addr, s.v6)).map_err(|_| ()));
    if let Some(r) = known(fd, answer) {
        return Some(r);
    }
    if option(fd, libc::SO_TYPE) != libc::SOCK_DGRAM {
        return None;
    }
    let got = socks::associate(proxy()?).map_err(|e| {
        eprintln!("starlight-rt: game traffic through the proxy: {e}");
        crate::overlay::toast(&format!("Your proxy cannot carry game traffic: {e}"), 12.0);
    });
    with(fd, |s| {
        if s.peer.is_some() {
            // Else only the peer's own datagrams would arrive.
            let none: libc::sockaddr = unsafe { zeroed() }; // AF_UNSPEC
            unsafe { libc::connect(fd, &none, size_of::<libc::sockaddr>() as u32) };
        }
        s.v6 = option(fd, libc::SO_DOMAIN) == libc::AF_INET6;
        s.relay = Some(got);
        answer(s)
    })
}

/// `sendmsg`, through the proxy. None: not for it. `fits` says whether a datagram of that size may leave.
pub fn send(fd: c_int, m: &libc::msghdr, flags: c_int, fits: impl Fn(usize) -> bool) -> Option<isize> {
    if !on() {
        return None;
    }
    let to = if m.msg_name.is_null() { known(fd, |s| s.peer) } else { from_storage(unsafe { &*m.msg_name.cast() }) }?;
    if near(to) {
        return None;
    }
    let Ok((addr, v6)) = relay(fd)? else {
        unsafe { *libc::__errno_location() = libc::EHOSTUNREACH };
        return Some(-1);
    };
    let (mut head, n) = socks::header(to);
    let mut iov = vec![libc::iovec { iov_base: head.as_mut_ptr().cast(), iov_len: n }];
    iov.extend_from_slice(parts(m));
    if !fits(iov.iter().map(|i| i.iov_len).sum()) {
        return Some(-1);
    }
    let (mut addr, len) = to_storage(addr, v6);
    let mut out = *m;
    (out.msg_name, out.msg_namelen, out.msg_iov, out.msg_iovlen) = ((&raw mut addr).cast(), len, iov.as_mut_ptr(), iov.len() as _);
    let r = unsafe { libc::sendmsg(fd, &out, flags) };
    Some(if r < 0 { r } else { r - n as isize })
}
fn parts(m: &libc::msghdr) -> &[libc::iovec] {
    if m.msg_iov.is_null() { &[] } else { unsafe { std::slice::from_raw_parts(m.msg_iov, m.msg_iovlen) } }
}

/// `recvmsg`; a datagram from the proxy comes out as its sender sent it.
pub fn receive(fd: c_int, m: &mut libc::msghdr, flags: c_int) -> isize {
    let relay = on().then(|| known(fd, |s| Some((s.relay.as_ref()?.as_ref().ok()?.addr, s.v6)))).flatten();
    let Some((addr, v6)) = relay else {
        return unsafe { libc::recvmsg(fd, m, flags) };
    };
    thread_local!(static BUFFER: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(vec![0; 65536]));
    BUFFER.with_borrow_mut(|b| {
        let mut from: libc::sockaddr_storage = unsafe { zeroed() };
        let mut iov = libc::iovec { iov_base: b.as_mut_ptr().cast(), iov_len: b.len() };
        let mut got = *m;
        (got.msg_name, got.msg_namelen) = ((&raw mut from).cast(), size_of::<libc::sockaddr_storage>() as u32);
        (got.msg_iov, got.msg_iovlen) = (&mut iov, 1);
        let r = unsafe { libc::recvmsg(fd, &mut got, flags) };
        if r < 0 {
            return r;
        }
        let mut data = &b[..r as usize];
        if from_storage(&from).is_some_and(|f| (f.ip().to_canonical(), f.port()) == (addr.ip(), addr.port())) {
            let Some((sender, at)) = socks::sender(data) else {
                unsafe { *libc::__errno_location() = libc::EAGAIN };
                return -1;
            };
            data = &data[at..];
            (from, got.msg_namelen) = to_storage(sender, v6);
        }
        if !m.msg_name.is_null() {
            let n = got.msg_namelen.min(m.msg_namelen);
            unsafe { std::ptr::copy_nonoverlapping((&raw const from).cast::<u8>(), m.msg_name.cast(), n as usize) };
        }
        let mut done = 0;
        for i in parts(m) {
            let n = i.iov_len.min(data.len() - done);
            unsafe { std::ptr::copy_nonoverlapping(data[done..].as_ptr(), i.iov_base.cast(), n) };
            done += n;
        }
        (m.msg_namelen, m.msg_controllen) = (got.msg_namelen, got.msg_controllen);
        m.msg_flags = got.msg_flags | if done < data.len() { libc::MSG_TRUNC } else { 0 };
        done as isize
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, UdpSocket};
    use std::os::fd::AsRawFd;
    pub static PROXY: std::sync::OnceLock<String> = std::sync::OnceLock::new();

    /// A proxy that wants a password and carries one association's datagrams, and a server that sends everything back.
    #[test]
    fn datagrams_go_through_the_proxy() {
        let echo = UdpSocket::bind("127.0.0.1:0").unwrap();
        let server = echo.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut b = [0; 2000];
            while let Ok((n, from)) = echo.recv_from(&mut b) {
                echo.send_to(&b[..n], from).unwrap();
            }
        });
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        PROXY.set(format!("socks5://me:p%40ss@{}", listener.local_addr().unwrap())).unwrap();
        let (seen, sizes) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for c in listener.incoming() {
                let (mut c, seen) = (c.unwrap(), seen.clone());
                std::thread::spawn(move || {
                    let mut b = [0; 2000];
                    let mut expect = |c: &mut std::net::TcpStream, want: &[u8], say: &[u8]| {
                        c.read_exact(&mut b[..want.len()]).unwrap();
                        assert_eq!(&b[..want.len()], want);
                        c.write_all(say).unwrap();
                    };
                    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
                    let [hi, lo] = udp.local_addr().unwrap().port().to_be_bytes();
                    expect(&mut c, &[5, 2, 0, 2], &[5, 2]);
                    expect(&mut c, b"\x01\x02me\x04p@ss", &[1, 0]);
                    expect(&mut c, &[5, 3, 0, 1, 0, 0, 0, 0, 0, 0], &[5, 0, 0, 1, 0, 0, 0, 0, hi, lo]);
                    let mut client = None;
                    loop {
                        let (n, from) = udp.recv_from(&mut b).unwrap();
                        if *client.get_or_insert(from) == from {
                            let (to, at) = socks::sender(&b[..n]).unwrap();
                            seen.send(n).unwrap();
                            udp.send_to(&b[at..n], to).unwrap();
                        } else {
                            let (h, l) = socks::header(from);
                            udp.send_to(&[&h[..l], &b[..n]].concat(), client.unwrap()).unwrap();
                        }
                    }
                });
            }
        });
        // An IPv4 socket that names the server each time, an IPv6 one, and one that is connected to it.
        for (bind, connected) in [("0.0.0.0:0", false), ("[::]:0", false), ("0.0.0.0:0", true)] {
            let s = UdpSocket::bind(bind).unwrap();
            s.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
            let fd = s.as_raw_fd();
            let (mut to, len) = to_storage(server, bind.starts_with('['));
            if connected {
                assert!(connect(fd, &to));
                s.connect(server).unwrap();
            }
            let (mut a, mut b) = (*b"hel", *b"lo");
            let mut iov = [libc::iovec { iov_base: a.as_mut_ptr().cast(), iov_len: 3 }, libc::iovec { iov_base: b.as_mut_ptr().cast(), iov_len: 2 }];
            let mut m: libc::msghdr = unsafe { zeroed() };
            (m.msg_iov, m.msg_iovlen) = (iov.as_mut_ptr(), 2);
            if !connected {
                (m.msg_name, m.msg_namelen) = ((&raw mut to).cast(), len);
            }
            assert_eq!(send(fd, &m, 0, |n| n == 15), Some(5), "the size that leaves counts, the caller hears its own");
            assert_eq!(sizes.recv().unwrap(), 15);
            (a, b) = Default::default();
            let mut from: libc::sockaddr_storage = unsafe { zeroed() };
            (m.msg_name, m.msg_namelen) = ((&raw mut from).cast(), size_of::<libc::sockaddr_storage>() as u32);
            assert_eq!(receive(fd, &mut m, 0), 5);
            assert_eq!((&a, &b, m.msg_namelen), (b"hel", b"lo", len));
            let from = from_storage(&from).unwrap();
            assert_eq!((from.ip().to_canonical(), from.port()), (server.ip(), server.port()), "the server's address, not the proxy's");
            close(fd);
            assert!(known(fd, |_| Some(())).is_none());
        }
        // A TCP connection past the proxy.
        let tcp = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
        assert!(!connect(tcp, &to_storage("1.2.3.4:443".parse().unwrap(), false).0) && connect(tcp, &to_storage("192.168.1.2:443".parse().unwrap(), false).0));
        unsafe { libc::close(tcp) };
    }
}
