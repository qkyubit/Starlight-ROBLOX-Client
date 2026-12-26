//! Sockets and name resolution with Darwin layouts: sockaddrs start with { u8 len, u8 family }
//! (Linux: u16 family), AF_INET6 is 30 (Linux 10), struct addrinfo swaps ai_canonname and
//! ai_addr, and the AI_*, EAI_* and MSG_* values differ.
//!
//! Two launcher settings live here: STARLIGHT_BLOCK_HOSTS (comma-separated hosts that never
//! resolve: telemetry) and STARLIGHT_MTU (UDP sockets get DF set, and datagrams larger than
//! the path MTU fail at once with EMSGSIZE, so RakNet's MTU discovery settles immediately).

use super::posix::{family, sockopt};
use super::{fix_errno, relay, to_mac};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::OnceLock;

const MAC_AF_INET6: u8 = 30;

/// Darwin sockaddr -> Linux sockaddr_storage (the address bytes after the family match).
fn to_linux_addr(addr: *const u8, len: u32) -> (libc::sockaddr_storage, u32) {
    let mut out: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    if addr.is_null() || len < 2 {
        return (out, 0);
    }
    let n = (len as usize).min(std::mem::size_of::<libc::sockaddr_storage>());
    unsafe {
        std::ptr::copy_nonoverlapping(addr, (&raw mut out).cast::<u8>(), n);
        let fam = *addr.add(1);
        out.ss_family = if fam == MAC_AF_INET6 { libc::AF_INET6 as u16 } else { fam as u16 };
    }
    (out, n as u32)
}

/// Linux sockaddr -> Darwin, written to `out` (capacity *len); *len gets the full size.
fn to_mac_addr(addr: &libc::sockaddr_storage, addr_len: u32, out: *mut u8, len: *mut u32) {
    if out.is_null() || len.is_null() {
        return;
    }
    let mut bytes = vec![0u8; addr_len as usize];
    unsafe { std::ptr::copy_nonoverlapping((addr as *const libc::sockaddr_storage).cast::<u8>(), bytes.as_mut_ptr(), bytes.len()) };
    if bytes.len() >= 2 {
        bytes[0] = addr_len.min(255) as u8;
        bytes[1] = if addr.ss_family as c_int == libc::AF_INET6 { MAC_AF_INET6 } else { addr.ss_family as u8 };
    }
    unsafe {
        let cap = *len as usize;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len().min(cap));
        *len = addr_len;
    }
}

fn check(r: c_int) -> c_int {
    if r == -1 {
        fix_errno();
    }
    r
}
fn check_size(r: isize) -> isize {
    if r == -1 {
        fix_errno();
    }
    r
}

// ---- name resolution ------------------------------------------------------------------------

fn blocked(host: &str) -> bool {
    static HOSTS: OnceLock<Vec<String>> = OnceLock::new();
    HOSTS
        .get_or_init(|| std::env::var("STARLIGHT_BLOCK_HOSTS").unwrap_or_default().split(',').map(|h| h.trim().to_ascii_lowercase()).filter(|h| !h.is_empty()).collect())
        .iter()
        .any(|b| host.eq_ignore_ascii_case(b) || host.to_ascii_lowercase().ends_with(&format!(".{b}")))
}

/// Darwin addrinfo: flags, family, socktype, protocol, addrlen, canonname, addr, next.
#[repr(C)]
struct MacAddrInfo {
    flags: c_int,
    family: c_int,
    socktype: c_int,
    protocol: c_int,
    addrlen: u32,
    canonname: *mut c_char,
    addr: *mut u8,
    next: *mut MacAddrInfo,
}

/// Darwin AI_*: PASSIVE 1, CANONNAME 2, NUMERICHOST 4, ALL 0x100, ADDRCONFIG 0x400,
/// V4MAPPED 0x800, NUMERICSERV 0x1000.
fn ai_flags(f: c_int) -> c_int {
    let mut out = f & 7;
    for (mac, linux) in [(0x100, libc::AI_ALL), (0x400, libc::AI_ADDRCONFIG), (0x800, libc::AI_V4MAPPED), (0x1000, libc::AI_NUMERICSERV)] {
        if f & mac != 0 {
            out |= linux;
        }
    }
    out
}
/// Linux EAI_* (negative) -> Darwin (positive).
fn eai(e: c_int) -> c_int {
    match e {
        0 => 0,
        libc::EAI_BADFLAGS => 3,
        libc::EAI_NONAME => 8,
        libc::EAI_AGAIN => 2,
        libc::EAI_FAIL => 4,
        libc::EAI_FAMILY => 5,
        libc::EAI_SOCKTYPE => 10,
        libc::EAI_SERVICE => 9,
        libc::EAI_MEMORY => 6,
        libc::EAI_SYSTEM => 11,
        libc::EAI_OVERFLOW => 14,
        _ => 4,
    }
}

extern "C" fn getaddrinfo(node: *const c_char, service: *const c_char, hints: *const MacAddrInfo, out: *mut *mut MacAddrInfo) -> c_int {
    if !node.is_null() && blocked(&unsafe { CStr::from_ptr(node) }.to_string_lossy()) {
        return 8; // EAI_NONAME
    }
    let own = (!node.is_null() && is_own_name(unsafe { CStr::from_ptr(node) })).then(|| own_address(unsafe { hints.as_ref() }.map_or(0, |h| family(h.family))));
    let node = own.as_ref().map_or(node, |a| a.as_ptr());
    let mut h: libc::addrinfo = unsafe { std::mem::zeroed() };
    if let Some(hi) = unsafe { hints.as_ref() } {
        h.ai_flags = ai_flags(hi.flags);
        h.ai_family = family(hi.family);
        h.ai_socktype = hi.socktype;
        h.ai_protocol = hi.protocol;
    }
    let mut res: *mut libc::addrinfo = std::ptr::null_mut();
    let r = unsafe { libc::getaddrinfo(node, service, if hints.is_null() { std::ptr::null() } else { &h }, &mut res) };
    if r != 0 {
        if r == libc::EAI_SYSTEM {
            fix_errno();
        }
        return eai(r);
    }
    // Rebuild the list in Darwin layout (one allocation per entry, freed by freeaddrinfo).
    let mut head: *mut MacAddrInfo = std::ptr::null_mut();
    let mut tail: *mut *mut MacAddrInfo = &mut head;
    let mut cur = res;
    while let Some(a) = unsafe { cur.as_ref() } {
        let addr = unsafe { libc::calloc(1, a.ai_addrlen as usize + 2) } as *mut u8;
        let mut len = a.ai_addrlen;
        let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
        unsafe { std::ptr::copy_nonoverlapping(a.ai_addr.cast::<u8>(), (&raw mut storage).cast::<u8>(), a.ai_addrlen as usize) };
        to_mac_addr(&storage, a.ai_addrlen, addr, &mut len);
        let canon = if a.ai_canonname.is_null() { std::ptr::null_mut() } else { unsafe { libc::strdup(a.ai_canonname) } };
        let entry = Box::into_raw(Box::new(MacAddrInfo {
            flags: a.ai_flags,
            family: if a.ai_family == libc::AF_INET6 { MAC_AF_INET6 as c_int } else { a.ai_family },
            socktype: a.ai_socktype,
            protocol: a.ai_protocol,
            addrlen: a.ai_addrlen,
            canonname: canon,
            addr,
            next: std::ptr::null_mut(),
        }));
        unsafe {
            *tail = entry;
            tail = &mut (*entry).next;
        }
        cur = a.ai_next;
    }
    unsafe {
        libc::freeaddrinfo(res);
        *out = head;
    }
    0
}
fn is_own_name(name: &CStr) -> bool {
    let mut own = [0 as c_char; 256];
    unsafe { libc::gethostname(own.as_mut_ptr(), own.len() - 1) == 0 && CStr::from_ptr(own.as_ptr()) == name }
}
/// This computer's address on its network, as a number. Roblox looks its own name up before it opens a game's sockets, and a Mac always knows it. Asking the
/// network takes many seconds where no hosts file has the name, and Studio's Play never got over that.
fn own_address(family: c_int) -> std::ffi::CString {
    let wanted = if family == libc::AF_INET6 { libc::AF_INET6 } else { libc::AF_INET };
    let mut found = None;
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut list) } == 0 {
        let mut cur = list;
        while let (Some(i), None) = (unsafe { cur.as_ref() }, &found) {
            cur = i.ifa_next;
            let flags = i.ifa_flags as c_int & (libc::IFF_UP | libc::IFF_LOOPBACK);
            if flags != libc::IFF_UP || i.ifa_addr.is_null() || unsafe { (*i.ifa_addr).sa_family } as c_int != wanted {
                continue;
            }
            let mut text = [0 as c_char; 64];
            let len = if wanted == libc::AF_INET { size_of::<libc::sockaddr_in>() } else { size_of::<libc::sockaddr_in6>() };
            if unsafe { libc::getnameinfo(i.ifa_addr, len as u32, text.as_mut_ptr(), 64, std::ptr::null_mut(), 0, libc::NI_NUMERICHOST) } == 0 {
                found = Some(unsafe { CStr::from_ptr(text.as_ptr()) }.to_owned());
            }
        }
        unsafe { libc::freeifaddrs(list) };
    }
    found.unwrap_or_else(|| if wanted == libc::AF_INET { c"127.0.0.1" } else { c"::1" }.to_owned())
}
extern "C" fn freeaddrinfo(mut a: *mut MacAddrInfo) {
    while !a.is_null() {
        let e = unsafe { Box::from_raw(a) };
        unsafe {
            libc::free(e.addr.cast());
            libc::free(e.canonname.cast());
        }
        a = e.next;
    }
}
/// NI_* flags: NOFQDN 1, NUMERICHOST 2, NAMEREQD 4, NUMERICSERV 8, DGRAM 0x10 (Linux matches).
extern "C" fn getnameinfo(addr: *const u8, len: u32, host: *mut c_char, hostlen: u32, serv: *mut c_char, servlen: u32, flags: c_int) -> c_int {
    let (a, l) = to_linux_addr(addr, len);
    eai(unsafe { libc::getnameinfo((&raw const a).cast(), l, host, hostlen, serv, servlen, flags) })
}
unsafe extern "C" {
    #[link_name = "inet_ntop"]
    fn host_inet_ntop(af: c_int, src: *const c_void, dst: *mut c_char, size: u32) -> *const c_char;
    #[link_name = "inet_pton"]
    fn host_inet_pton(af: c_int, src: *const c_char, dst: *mut c_void) -> c_int;
}
extern "C" fn inet_ntop(af: c_int, src: *const c_void, dst: *mut c_char, size: u32) -> *const c_char {
    unsafe { host_inet_ntop(family(af), src, dst, size) }
}
extern "C" fn inet_pton(af: c_int, src: *const c_char, dst: *mut c_void) -> c_int {
    unsafe { host_inet_pton(family(af), src, dst) }
}

// ---- sockets --------------------------------------------------------------------------------

fn mtu() -> Option<usize> {
    static MTU: OnceLock<Option<usize>> = OnceLock::new();
    *MTU.get_or_init(|| std::env::var("STARLIGHT_MTU").ok().and_then(|v| v.parse().ok()).filter(|&m: &usize| m >= 576))
}

/// Darwin MSG_*: OOB 1, PEEK 2, DONTROUTE 4, EOR 8, TRUNC 0x10, CTRUNC 0x20, WAITALL 0x40,
/// DONTWAIT 0x80, NOSIGNAL 0x80000.
fn msg_flags(f: c_int) -> c_int {
    let mut out = f & 7;
    for (mac, linux) in [(8, libc::MSG_EOR), (0x10, libc::MSG_TRUNC), (0x20, libc::MSG_CTRUNC), (0x40, libc::MSG_WAITALL), (0x80, libc::MSG_DONTWAIT)] {
        if f & mac != 0 {
            out |= linux;
        }
    }
    // Darwin sockets use SO_NOSIGPIPE; never let a send raise SIGPIPE here.
    out | libc::MSG_NOSIGNAL
}

/// Datagrams above the path MTU fail before they leave (IPv4 header 20 + UDP 8).
fn too_big(fd: c_int, len: usize) -> bool {
    let Some(m) = mtu() else { return false };
    let mut kind: c_int = 0;
    let mut l = 4u32;
    unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_TYPE, (&raw mut kind).cast(), &mut l) };
    if kind == libc::SOCK_DGRAM && len + 28 > m {
        unsafe { *libc::__errno_location() = libc::EMSGSIZE };
        return true;
    }
    false
}

extern "C" fn connect(fd: c_int, addr: *const u8, len: u32) -> c_int {
    let (a, l) = to_linux_addr(addr, len);
    if relay::on() && !relay::connect(fd, &a) {
        return check(-1);
    }
    check(unsafe { libc::connect(fd, (&raw const a).cast(), l) })
}
extern "C" fn bind(fd: c_int, addr: *const u8, len: u32) -> c_int {
    let (a, l) = to_linux_addr(addr, len);
    if mtu().is_some() {
        // DF on, so the kernel never fragments the client's UDP.
        let v: c_int = libc::IP_PMTUDISC_DO;
        unsafe { libc::setsockopt(fd, libc::IPPROTO_IP, libc::IP_MTU_DISCOVER, (&raw const v).cast(), 4) };
    }
    check(unsafe { libc::bind(fd, (&raw const a).cast(), l) })
}
extern "C" fn close(fd: c_int) -> c_int {
    relay::close(fd);
    check(unsafe { libc::close(fd) })
}
extern "C" fn listen(fd: c_int, backlog: c_int) -> c_int {
    check(unsafe { libc::listen(fd, backlog) })
}
extern "C" fn accept(fd: c_int, addr: *mut u8, len: *mut u32) -> c_int {
    let mut a: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut l = std::mem::size_of::<libc::sockaddr_storage>() as u32;
    let r = check(unsafe { libc::accept(fd, (&raw mut a).cast(), &mut l) });
    if r >= 0 {
        to_mac_addr(&a, l, addr, len);
    }
    r
}
/// sendto and recvfrom as sendmsg and recvmsg, for a client whose datagrams go through a proxy.
fn message(iov: &mut libc::iovec, addr: Option<(&mut libc::sockaddr_storage, u32)>) -> libc::msghdr {
    let mut h: libc::msghdr = unsafe { std::mem::zeroed() };
    (h.msg_iov, h.msg_iovlen) = (iov, 1);
    if let Some((a, l)) = addr {
        (h.msg_name, h.msg_namelen) = ((&raw mut *a).cast(), l);
    }
    h
}
extern "C" fn send(fd: c_int, buf: *const c_void, len: usize, flags: c_int) -> isize {
    if let Some(r) = relay::login(fd, unsafe { std::slice::from_raw_parts(buf.cast(), if buf.is_null() { 0 } else { len }) }, msg_flags(flags)) {
        return check_size(r);
    }
    if relay::on() {
        return sendto(fd, buf, len, flags, std::ptr::null(), 0);
    }
    if too_big(fd, len) {
        return check_size(-1);
    }
    check_size(unsafe { libc::send(fd, buf, len, msg_flags(flags)) })
}
extern "C" fn recv(fd: c_int, buf: *mut c_void, len: usize, flags: c_int) -> isize {
    if relay::on() {
        return recvfrom(fd, buf, len, flags, std::ptr::null_mut(), std::ptr::null_mut());
    }
    check_size(unsafe { libc::recv(fd, buf, len, msg_flags(flags) & !libc::MSG_NOSIGNAL) })
}
extern "C" fn sendto(fd: c_int, buf: *const c_void, len: usize, flags: c_int, addr: *const u8, alen: u32) -> isize {
    if relay::on() {
        let (mut a, l) = to_linux_addr(addr, alen);
        let mut iov = libc::iovec { iov_base: buf.cast_mut(), iov_len: len };
        let h = message(&mut iov, (l > 0).then_some((&mut a, l)));
        if let Some(r) = relay::send(fd, &h, msg_flags(flags), |n| !too_big(fd, n)) {
            return check_size(r);
        }
    }
    if too_big(fd, len) {
        return check_size(-1);
    }
    if addr.is_null() {
        return check_size(unsafe { libc::sendto(fd, buf, len, msg_flags(flags), std::ptr::null(), 0) });
    }
    let (a, l) = to_linux_addr(addr, alen);
    check_size(unsafe { libc::sendto(fd, buf, len, msg_flags(flags), (&raw const a).cast(), l) })
}
extern "C" fn recvfrom(fd: c_int, buf: *mut c_void, len: usize, flags: c_int, addr: *mut u8, alen: *mut u32) -> isize {
    let mut a: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut l = std::mem::size_of::<libc::sockaddr_storage>() as u32;
    let r = check_size(if relay::on() {
        let mut iov = libc::iovec { iov_base: buf, iov_len: len };
        let mut h = message(&mut iov, Some((&mut a, l)));
        let r = relay::receive(fd, &mut h, msg_flags(flags) & !libc::MSG_NOSIGNAL);
        l = h.msg_namelen;
        r
    } else {
        unsafe { libc::recvfrom(fd, buf, len, msg_flags(flags) & !libc::MSG_NOSIGNAL, (&raw mut a).cast(), &mut l) }
    });
    if r >= 0 && !addr.is_null() {
        to_mac_addr(&a, l, addr, alen);
    }
    r
}
#[repr(C)]
struct MacMsgHdr {
    name: *mut u8,
    namelen: u32,
    iov: *mut libc::iovec,
    iovlen: c_int,
    control: *mut c_void,
    controllen: u32,
    flags: c_int,
}
/// sendmsg: Darwin's msghdr uses 32-bit lengths and Darwin sockaddrs. Control messages are not
/// translated (their header layout differs): they are dropped.
// ponytail: no cmsg translation; add it if Roblox sends ancillary data (ECN, pktinfo).
extern "C" fn sendmsg(fd: c_int, m: *const MacMsgHdr, flags: c_int) -> isize {
    let m = unsafe { &*m };
    let (mut addr, alen) = if m.name.is_null() { (unsafe { std::mem::zeroed() }, 0) } else { to_linux_addr(m.name, m.namelen) };
    let mut h: libc::msghdr = unsafe { std::mem::zeroed() };
    if !m.name.is_null() {
        h.msg_name = (&raw mut addr).cast();
        h.msg_namelen = alen;
    }
    h.msg_iov = m.iov;
    h.msg_iovlen = m.iovlen.max(0) as _;
    if let Some(r) = relay::send(fd, &h, msg_flags(flags), |n| !too_big(fd, n)) {
        return check_size(r);
    }
    let len: usize = (0..m.iovlen.max(0) as usize).map(|i| unsafe { (*m.iov.add(i)).iov_len }).sum();
    if too_big(fd, len) {
        return check_size(-1);
    }
    check_size(unsafe { libc::sendmsg(fd, &h, msg_flags(flags)) })
}
/// Linux control messages (SCM_TIMESTAMP, IP_TOS, IP_PKTINFO, ...) rewritten as Darwin ones:
/// a 12-byte cmsghdr with 4-byte alignment and Darwin type numbers. Returns the bytes written;
/// sets `truncated` when the guest's buffer was too small or a message has no Darwin form.
fn darwin_cmsgs(h: &libc::msghdr, out: *mut u8, cap: usize, truncated: &mut bool) -> usize {
    let mut written = 0;
    let mut c = unsafe { libc::CMSG_FIRSTHDR(h) };
    while !c.is_null() {
        let (level, kind, len) = unsafe { ((*c).cmsg_level, (*c).cmsg_type, (*c).cmsg_len) };
        let data = unsafe { libc::CMSG_DATA(c) };
        let n = len - (data as usize - c as usize);
        // (Darwin level, Darwin type, bytes to copy): Darwin's IP_RECVTOS/IP_RECVTTL carry one byte.
        let mapped = match (level, kind) {
            (libc::SOL_SOCKET, libc::SCM_TIMESTAMP) => Some((0xffff, 2, n)),
            (libc::IPPROTO_IP, libc::IP_TOS) => Some((0, 27, 1)),
            (libc::IPPROTO_IP, libc::IP_TTL) => Some((0, 24, 1)),
            (libc::IPPROTO_IP, libc::IP_PKTINFO) => Some((0, 26, n)),
            (libc::IPPROTO_IPV6, libc::IPV6_PKTINFO) => Some((41, 46, n)),
            (libc::IPPROTO_IPV6, libc::IPV6_HOPLIMIT) => Some((41, 47, n)),
            (libc::IPPROTO_IPV6, libc::IPV6_TCLASS) => Some((41, 36, n)),
            _ => None,
        };
        match mapped {
            Some((dl, dt, dn)) if written + 12 + dn.div_ceil(4) * 4 <= cap => unsafe {
                let hdr = out.add(written);
                (hdr as *mut [u32; 3]).write_unaligned([(12 + dn) as u32, dl as u32, dt as u32]);
                // TTL arrives as a Linux int; little-endian, so its first byte is the value.
                std::ptr::copy_nonoverlapping(data, hdr.add(12), dn.min(n));
                written += 12 + dn.div_ceil(4) * 4;
            },
            _ => *truncated = true,
        }
        c = unsafe { libc::CMSG_NXTHDR(h, c) };
    }
    written
}
/// STARLIGHT_DEBUG_NET: every 5 s, for datagrams read with recvmsg (the game connection), how
/// long they waited between kernel arrival and the client reading them (our runtime's share of
/// latency) and the gaps between arrivals (the network's and the server's share).
fn rx_stats(fd: c_int) {
    let mut tv = libc::timeval { tv_sec: 0, tv_usec: 0 };
    if unsafe { libc::ioctl(fd, 0x8906 /* SIOCGSTAMP */, &mut tv) } != 0 {
        return;
    }
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut now) };
    let arrived = tv.tv_sec * 1_000_000 + tv.tv_usec;
    struct Rx {
        waits: Vec<i64>,
        gaps: Vec<i64>,
        last: i64,
        since: i64,
    }
    static RX: std::sync::Mutex<Rx> = std::sync::Mutex::new(Rx { waits: Vec::new(), gaps: Vec::new(), last: 0, since: 0 });
    let mut rx = RX.lock().unwrap();
    rx.waits.push(now.tv_sec * 1_000_000 + now.tv_nsec / 1000 - arrived);
    if rx.last != 0 {
        let gap = arrived - rx.last;
        rx.gaps.push(gap);
    }
    rx.last = arrived;
    if rx.since == 0 {
        rx.since = now.tv_sec;
    }
    if now.tv_sec - rx.since >= 5 && !rx.gaps.is_empty() {
        let pct = |v: &mut Vec<i64>| {
            v.sort_unstable();
            let q = |f: f64| v[((v.len() - 1) as f64 * f) as usize];
            (q(0.5), q(0.99), q(1.0))
        };
        let (w, g) = (pct(&mut rx.waits), pct(&mut rx.gaps));
        eprintln!("starlight-rt: udp fd {fd}: {} packets; read wait us p50 {} p99 {} max {}; arrival gap us p50 {} p99 {} max {}", rx.waits.len(), w.0, w.1, w.2, g.0, g.1, g.2);
        rx.waits.clear();
        rx.gaps.clear();
        rx.since = now.tv_sec;
    }
}
extern "C" fn recvmsg(fd: c_int, m: *mut MacMsgHdr, flags: c_int) -> isize {
    let m = unsafe { &mut *m };
    let mut addr: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut control = [0u64; 64];
    let mut h: libc::msghdr = unsafe { std::mem::zeroed() };
    h.msg_name = (&raw mut addr).cast();
    h.msg_namelen = size_of::<libc::sockaddr_storage>() as u32;
    h.msg_iov = m.iov;
    h.msg_iovlen = m.iovlen.max(0) as _;
    if !m.control.is_null() && m.controllen > 0 {
        h.msg_control = control.as_mut_ptr().cast();
        h.msg_controllen = size_of_val(&control);
    }
    let r = check_size(relay::receive(fd, &mut h, msg_flags(flags) & !libc::MSG_NOSIGNAL));
    if r >= 0 {
        if !m.name.is_null() {
            to_mac_addr(&addr, h.msg_namelen, m.name, &mut m.namelen);
        }
        if super::posix::debug_net() {
            rx_stats(fd);
        }
        let mut ctrunc = h.msg_flags & libc::MSG_CTRUNC != 0;
        m.controllen = if h.msg_controllen > 0 { darwin_cmsgs(&h, m.control.cast(), m.controllen as usize, &mut ctrunc) as u32 } else { 0 };
        m.flags = (if h.msg_flags & libc::MSG_TRUNC != 0 { 0x10 } else { 0 }) | (if ctrunc { 0x20 } else { 0 });
    }
    r
}
extern "C" fn getsockname(fd: c_int, addr: *mut u8, len: *mut u32) -> c_int {
    let mut a: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut l = std::mem::size_of::<libc::sockaddr_storage>() as u32;
    let r = check(unsafe { libc::getsockname(fd, (&raw mut a).cast(), &mut l) });
    if r == 0 {
        to_mac_addr(&a, l, addr, len);
    }
    r
}
extern "C" fn getpeername(fd: c_int, addr: *mut u8, len: *mut u32) -> c_int {
    let mut a: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut l = std::mem::size_of::<libc::sockaddr_storage>() as u32;
    let r = check(unsafe { libc::getpeername(fd, (&raw mut a).cast(), &mut l) });
    if r == 0 {
        to_mac_addr(&a, l, addr, len);
    }
    r
}
extern "C" fn getsockopt(fd: c_int, level: c_int, name: c_int, value: *mut c_void, len: *mut u32) -> c_int {
    if super::posix::debug_net() {
        eprintln!("starlight-rt: getsockopt fd {fd} level {level:#x} name {name:#x} (host {:?})", sockopt(level, name));
    }
    let Some((l, n)) = sockopt(level, name) else {
        unsafe { *(value as *mut c_int) = 0 };
        return 0;
    };
    let r = check(unsafe { libc::getsockopt(fd, l, n, value, len) });
    if r == 0 && l == libc::SOL_SOCKET && n == libc::SO_ERROR {
        unsafe { *(value as *mut c_int) = to_mac(*(value as *const c_int)) };
    }
    r
}
/// Darwin ioctls: FIONBIO 0x8004667e, FIONREAD 0x4004667f.
extern "C" fn ioctl(fd: c_int, request: u64, arg: *mut c_void) -> c_int {
    let host = match request {
        0x8004_667e => libc::FIONBIO,
        0x4004_667f => libc::FIONREAD,
        _ => {
            unsafe { *libc::__errno_location() = 25 }; // ENOTTY
            return -1;
        }
    };
    check(unsafe { libc::ioctl(fd, host, arg) })
}

// ---- interfaces -----------------------------------------------------------------------------

/// struct ifaddrs has the same field order on both; only the sockaddrs inside differ.
#[repr(C)]
struct IfAddrs {
    next: *mut IfAddrs,
    name: *mut c_char,
    flags: u32,
    addr: *mut u8,
    netmask: *mut u8,
    dstaddr: *mut u8,
    data: *mut c_void,
}
fn copy_addr(a: *const libc::sockaddr) -> *mut u8 {
    if a.is_null() {
        return std::ptr::null_mut();
    }
    let fam = unsafe { (*a).sa_family } as c_int;
    let len = match fam {
        libc::AF_INET => 16,
        libc::AF_INET6 => 28,
        _ => 16,
    };
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    unsafe { std::ptr::copy_nonoverlapping(a.cast::<u8>(), (&raw mut storage).cast::<u8>(), len) };
    let out = unsafe { libc::calloc(1, len) } as *mut u8;
    let mut l = len as u32;
    to_mac_addr(&storage, len as u32, out, &mut l);
    out
}
extern "C" fn getifaddrs(out: *mut *mut IfAddrs) -> c_int {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    let r = check(unsafe { libc::getifaddrs(&mut list) });
    if r != 0 {
        return r;
    }
    let mut head: *mut IfAddrs = std::ptr::null_mut();
    let mut tail: *mut *mut IfAddrs = &mut head;
    let mut cur = list;
    while let Some(i) = unsafe { cur.as_ref() } {
        // Darwin lists only IPv4/IPv6 addresses the guest can parse; skip AF_PACKET entries.
        let fam = if i.ifa_addr.is_null() { -1 } else { (unsafe { (*i.ifa_addr).sa_family }) as c_int };
        if fam == libc::AF_INET || fam == libc::AF_INET6 {
            let e = Box::into_raw(Box::new(IfAddrs {
                next: std::ptr::null_mut(),
                name: unsafe { libc::strdup(i.ifa_name) },
                flags: i.ifa_flags,
                addr: copy_addr(i.ifa_addr),
                netmask: copy_addr(i.ifa_netmask),
                dstaddr: copy_addr(i.ifa_ifu),
                data: std::ptr::null_mut(),
            }));
            unsafe {
                *tail = e;
                tail = &mut (*e).next;
            }
        }
        cur = i.ifa_next;
    }
    unsafe {
        libc::freeifaddrs(list);
        *out = head;
    }
    0
}
extern "C" fn freeifaddrs(mut a: *mut IfAddrs) {
    while !a.is_null() {
        let e = unsafe { Box::from_raw(a) };
        unsafe {
            for p in [e.name.cast::<c_void>(), e.addr.cast(), e.netmask.cast(), e.dstaddr.cast()] {
                libc::free(p);
            }
        }
        a = e.next;
    }
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    table! {
        "_getaddrinfo" => getaddrinfo, "_freeaddrinfo" => freeaddrinfo, "_getnameinfo" => getnameinfo,
        "_inet_ntop" => inet_ntop, "_inet_pton" => inet_pton, "_connect" => connect, "_bind" => bind, "_close" => close,
        "_listen" => listen, "_accept" => accept, "_send" => send, "_recv" => recv, "_sendto" => sendto,
        "_sendmsg" => sendmsg, "_recvmsg" => recvmsg,
        "_recvfrom" => recvfrom, "_getsockname" => getsockname, "_getpeername" => getpeername,
        "_getsockopt" => getsockopt, "_ioctl" => ioctl, "_getifaddrs" => getifaddrs, "_freeifaddrs" => freeifaddrs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_computer_knows_its_own_name() {
        let mut own = [0 as c_char; 256];
        unsafe { libc::gethostname(own.as_mut_ptr(), 255) };
        for (hint, answer) in [(0, 2), (2, 2), (MAC_AF_INET6 as c_int, MAC_AF_INET6 as c_int)] {
            let hints = MacAddrInfo { family: hint, ..unsafe { std::mem::zeroed() } };
            let mut out = std::ptr::null_mut();
            let started = std::time::Instant::now();
            assert_eq!(getaddrinfo(own.as_ptr(), std::ptr::null(), &hints, &mut out), 0);
            assert!(started.elapsed().as_millis() < 500);
            assert_eq!(unsafe { (*out).family }, answer);
            freeaddrinfo(out);
        }
        assert!(!is_own_name(c"apis.roblox.com"));
    }
    #[test]
    fn timestamp_cmsg_becomes_darwin() {
        let mut p = [0; 2];
        assert_eq!(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_DGRAM, 0, p.as_mut_ptr()) }, 0);
        let on: c_int = 1;
        assert_eq!(crate::shims::posix::sockopt(0xffff, 0x400), Some((libc::SOL_SOCKET, libc::SO_TIMESTAMP)));
        unsafe { libc::setsockopt(p[0], libc::SOL_SOCKET, libc::SO_TIMESTAMP, (&raw const on).cast(), 4) };
        unsafe { libc::send(p[1], b"hi".as_ptr().cast(), 2, 0) };
        let mut buf = [0u8; 8];
        let mut iov = libc::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: 8 };
        let mut ctl = [0u32; 16];
        let mut m = MacMsgHdr { name: std::ptr::null_mut(), namelen: 0, iov: &mut iov, iovlen: 1, control: ctl.as_mut_ptr().cast(), controllen: 64, flags: 0 };
        assert_eq!(recvmsg(p[0], &mut m, 0), 2);
        assert_eq!(m.controllen, 28, "12-byte header + 16-byte timeval");
        assert_eq!(&ctl[..3], &[28, 0xffff, 2], "Darwin SOL_SOCKET / SCM_TIMESTAMP");
        assert!(ctl[3] > 0, "tv_sec filled");
        unsafe { libc::close(p[0]); libc::close(p[1]) };
    }

    #[test]
    fn sockaddr_round_trip() {
        // Darwin sockaddr_in6: len 28, family 30, port 443 (BE), flowinfo, ::1, scope 0.
        let mut mac = [0u8; 28];
        mac[0] = 28;
        mac[1] = 30;
        mac[2..4].copy_from_slice(&443u16.to_be_bytes());
        mac[23] = 1;
        let (linux, len) = to_linux_addr(mac.as_ptr(), 28);
        assert_eq!((linux.ss_family as c_int, len), (libc::AF_INET6, 28));
        let mut back = [0u8; 28];
        let mut l = 28u32;
        to_mac_addr(&linux, len, back.as_mut_ptr(), &mut l);
        assert_eq!(back, mac);
        assert_eq!(ai_flags(0x400 | 2), libc::AI_ADDRCONFIG | libc::AI_CANONNAME);
        assert_eq!(eai(libc::EAI_NONAME), 8);
    }
}
