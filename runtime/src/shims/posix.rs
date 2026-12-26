//! libc functions whose Darwin ABI differs from glibc's: flag values, struct layouts, or
//! errno numbers above 34 (which `fix_errno` translates after a failed call).

use super::fix_errno;
use std::ffi::{c_char, c_int, c_void};

/// Calls a host function and translates errno when it reports failure with -1.
macro_rules! errno_wrap {
    ($($name:ident($($a:ident: $t:ty),*) -> $r:ty;)*) => {$(
        extern "C" fn $name($($a: $t),*) -> $r {
            let r = unsafe { libc::$name($($a),*) };
            if r == -1 { fix_errno() }
            r
        }
    )*};
}

errno_wrap! {
    read(fd: c_int, buf: *mut c_void, n: usize) -> isize;
    write(fd: c_int, buf: *const c_void, n: usize) -> isize;
    writev(fd: c_int, iov: *const libc::iovec, n: c_int) -> isize;
    rmdir(path: *const c_char) -> c_int;
    rename(from: *const c_char, to: *const c_char) -> c_int;
    readlink(path: *const c_char, buf: *mut c_char, n: usize) -> isize;
}

/// Darwin mmap flags -> Linux. ANON 0x1000 (Linux 0x20), NORESERVE 0x40 (Linux 0x4000);
/// SHARED, PRIVATE and FIXED match; NOCACHE/JIT/NOEXTEND have no Linux meaning.
fn map_flags(f: c_int) -> c_int {
    let mut out = f & (libc::MAP_SHARED | libc::MAP_PRIVATE | libc::MAP_FIXED);
    if f & 0x1000 != 0 {
        out |= libc::MAP_ANONYMOUS;
    }
    if f & 0x40 != 0 {
        out |= libc::MAP_NORESERVE;
    }
    out
}

extern "C" fn mmap(addr: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, off: i64) -> *mut c_void {
    // An anonymous mapping's fd may carry a Darwin VM tag (VM_MAKE_TAG): not a descriptor.
    let fd = if flags & 0x1000 != 0 { -1 } else { fd };
    let p = unsafe { libc::mmap(addr, len, prot, map_flags(flags), fd, off) };
    if p == libc::MAP_FAILED {
        fix_errno();
    }
    p
}

/// _NSGetExecutablePath(buf, *bufsize): 0, or -1 with the needed size in *bufsize.
extern "C" fn ns_get_executable_path(buf: *mut c_char, size: *mut u32) -> c_int {
    let path = crate::shims::executable_path();
    let bytes = path.to_bytes_with_nul();
    unsafe {
        if (*size as usize) < bytes.len() {
            *size = bytes.len() as u32;
            return -1;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr().cast(), buf, bytes.len());
    }
    0
}

static ARGS: std::sync::OnceLock<(usize, usize)> = std::sync::OnceLock::new();
/// What _NSGetArgc and _NSGetArgv answer.
pub fn set_args(argc: &'static i32, argv: &'static *const *const c_char) {
    let _ = ARGS.set((argc as *const i32 as usize, argv as *const _ as usize));
}
extern "C" fn ns_get_argc() -> usize {
    ARGS.get().map_or(0, |a| a.0)
}
extern "C" fn ns_get_argv() -> usize {
    ARGS.get().map_or(0, |a| a.1)
}

// ---- open flags and *at() --------------------------------------------------------------

/// Darwin O_* -> Linux. ACCMODE (0-2) matches.
pub fn open_flags(f: c_int) -> c_int {
    const MAP: [(c_int, c_int); 11] = [
        (0x4, libc::O_NONBLOCK),
        (0x8, libc::O_APPEND),
        (0x80, libc::O_SYNC),
        (0x100, libc::O_NOFOLLOW),
        (0x200, libc::O_CREAT),
        (0x400, libc::O_TRUNC),
        (0x800, libc::O_EXCL),
        (0x20000, libc::O_NOCTTY),
        (0x100000, libc::O_DIRECTORY),
        (0x400000, libc::O_DSYNC),
        (0x1000000, libc::O_CLOEXEC),
    ];
    MAP.iter().filter(|(mac, _)| f & mac != 0).fold(f & 3, |acc, (_, linux)| acc | linux)
}
/// Darwin AT_FDCWD is -2.
pub fn at_fd(fd: c_int) -> c_int {
    if fd == -2 { libc::AT_FDCWD } else { fd }
}
/// Darwin AT_SYMLINK_NOFOLLOW 0x20, AT_REMOVEDIR 0x80, AT_SYMLINK_FOLLOW 0x40.
fn at_flags(f: c_int) -> c_int {
    let mut out = 0;
    if f & 0x20 != 0 {
        out |= libc::AT_SYMLINK_NOFOLLOW;
    }
    if f & 0x40 != 0 {
        out |= libc::AT_SYMLINK_FOLLOW;
    }
    if f & 0x80 != 0 {
        out |= libc::AT_REMOVEDIR;
    }
    out
}

pub fn check(r: c_int) -> c_int {
    if r == -1 {
        fix_errno();
    }
    r
}

// ---- mods ----------------------------------------------------------------------------------

/// Mods (user's decision, 2026-12-17): files under $STARLIGHT_MODS mirror the app's `Contents/Resources/`
/// (e.g. `content/sounds/ouch.ogg`). When Roblox opens or stats the original, it gets the mod instead; the
/// client's own files stay untouched. Read once at start: a mod change applies on the next launch.
/// Several folders separated by `:`: the first one holding a file wins (the user's own mods before presets).
static MODS: std::sync::LazyLock<std::collections::HashMap<Vec<u8>, std::ffi::CString>> = std::sync::LazyLock::new(|| {
    let mut map = std::collections::HashMap::new();
    for root in std::env::var_os("STARLIGHT_MODS").iter().flat_map(std::env::split_paths) {
        let before = map.len();
        collect_mods(&root, &root, &mut map);
        if map.len() > before {
            eprintln!("starlight-rt: {} mod file(s) from {}", map.len() - before, root.display());
        }
    }
    map
});
fn collect_mods(root: &std::path::Path, dir: &std::path::Path, map: &mut std::collections::HashMap<Vec<u8>, std::ffi::CString>) {
    use std::os::unix::ffi::OsStrExt;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_mods(root, &path, map);
        } else if let (Ok(rel), Ok(full)) = (path.strip_prefix(root), std::ffi::CString::new(path.as_os_str().as_bytes())) {
            map.entry(rel.as_os_str().as_bytes().to_vec()).or_insert(full);
        }
    }
}
/// The mod replacing `path`, else `path` itself.
fn modded(path: *const c_char) -> *const c_char {
    if MODS.is_empty() || path.is_null() {
        return path;
    }
    let bytes = unsafe { std::ffi::CStr::from_ptr(path) }.to_bytes();
    modded_rel(bytes).map_or(path, |m| m.as_ptr())
}
/// `…/X.app/Contents/Resources/content/a.ogg` → `content/a.ogg`.
fn resources_rel(path: &[u8]) -> Option<&[u8]> {
    const MARK: &[u8] = b"/Contents/Resources/";
    let at = path.windows(MARK.len()).position(|w| w == MARK)?;
    Some(&path[at + MARK.len()..])
}
fn modded_rel(path: &[u8]) -> Option<&'static std::ffi::CString> {
    let found = MODS.get(resources_rel(path)?);
    if found.is_some() && std::env::var_os("STARLIGHT_DEBUG_MODS").is_some() {
        eprintln!("starlight-rt: mod for {}", String::from_utf8_lossy(path));
    }
    found
}

/// open() is variadic; the mode arrives in the third argument register either way.
extern "C" fn open(path: *const c_char, flags: c_int, mode: libc::c_uint) -> c_int {
    check(unsafe { libc::open(modded(path), open_flags(flags), mode) })
}
extern "C" fn openat(fd: c_int, path: *const c_char, flags: c_int, mode: libc::c_uint) -> c_int {
    check(unsafe { libc::openat(at_fd(fd), modded(path), open_flags(flags), mode) })
}
extern "C" fn shm_open(name: *const c_char, flags: c_int, mode: libc::c_uint) -> c_int {
    check(unsafe { libc::shm_open(name, open_flags(flags), mode) })
}
extern "C" fn shm_unlink(name: *const c_char) -> c_int {
    check(unsafe { libc::shm_unlink(name) })
}
/// Host FILE*s, as the stdio passthroughs expect.
extern "C" fn fopen(path: *const c_char, mode: *const c_char) -> *mut libc::FILE {
    let f = unsafe { libc::fopen(modded(path), mode) };
    if f.is_null() {
        fix_errno();
    }
    f
}
extern "C" fn unlinkat(fd: c_int, path: *const c_char, flags: c_int) -> c_int {
    check(unsafe { libc::unlinkat(at_fd(fd), path, at_flags(flags)) })
}
extern "C" fn fchmodat(fd: c_int, path: *const c_char, mode: libc::mode_t, flags: c_int) -> c_int {
    check(unsafe { libc::fchmodat(at_fd(fd), path, mode, at_flags(flags)) })
}
extern "C" fn utimensat(fd: c_int, path: *const c_char, times: *const libc::timespec, flags: c_int) -> c_int {
    let times = file_times(times);
    check(unsafe { libc::utimensat(at_fd(fd), path, times.as_ref().map_or(std::ptr::null(), |t| t.as_ptr()), at_flags(flags)) })
}
extern "C" fn futimens(fd: c_int, times: *const libc::timespec) -> c_int {
    let times = file_times(times);
    check(unsafe { libc::futimens(fd, times.as_ref().map_or(std::ptr::null(), |t| t.as_ptr())) })
}
/// Darwin's UTIME_NOW is -1 and UTIME_OMIT -2, in the nanoseconds.
fn file_times(times: *const libc::timespec) -> Option<[libc::timespec; 2]> {
    (!times.is_null()).then(|| {
        unsafe { [*times, *times.add(1)] }.map(|t| libc::timespec {
            tv_sec: t.tv_sec,
            tv_nsec: match t.tv_nsec {
                -1 => libc::UTIME_NOW,
                -2 => libc::UTIME_OMIT,
                n => n,
            },
        })
    })
}

// ---- stat (Darwin 64-bit-inode layout) ----------------------------------------------------

#[repr(C)]
#[derive(Default)]
pub struct Stat {
    dev: i32,
    mode: u16,
    nlink: u16,
    ino: u64,
    uid: u32,
    gid: u32,
    rdev: i32,
    atime: [i64; 2],
    mtime: [i64; 2],
    ctime: [i64; 2],
    birthtime: [i64; 2],
    size: i64,
    blocks: i64,
    blksize: i32,
    flags: u32,
    gen_: u32,
    lspare: i32,
    qspare: [i64; 2],
}

fn to_mac_stat(s: &libc::stat, out: *mut Stat) {
    let m = Stat {
        dev: s.st_dev as i32,
        mode: s.st_mode as u16,
        nlink: s.st_nlink.min(u16::MAX as u64) as u16,
        ino: s.st_ino,
        uid: s.st_uid,
        gid: s.st_gid,
        rdev: s.st_rdev as i32,
        atime: [s.st_atime, s.st_atime_nsec],
        mtime: [s.st_mtime, s.st_mtime_nsec],
        ctime: [s.st_ctime, s.st_ctime_nsec],
        birthtime: [s.st_ctime, s.st_ctime_nsec],
        size: s.st_size,
        blocks: s.st_blocks,
        blksize: s.st_blksize as i32,
        ..Default::default()
    };
    unsafe { out.write(m) };
}

macro_rules! stat_fn {
    ($name:ident($arg:ident: $t:ty) => $host:ident($map:expr)) => {
        extern "C" fn $name($arg: $t, out: *mut Stat) -> c_int {
            let mut s: libc::stat = unsafe { std::mem::zeroed() };
            let r = check(unsafe { libc::$host($map($arg), &mut s) });
            if r == 0 {
                to_mac_stat(&s, out);
            }
            r
        }
    };
}
stat_fn!(stat(path: *const c_char) => stat(modded));
stat_fn!(lstat(path: *const c_char) => lstat(modded));
stat_fn!(fstat(fd: c_int) => fstat(std::convert::identity));

/// Darwin statvfs: two unsigned longs, six 32-bit counts, then fsid, flag, namemax.
#[repr(C)]
struct StatVfs {
    bsize: u64,
    frsize: u64,
    counts: [u32; 6],
    fsid: u64,
    flag: u64,
    namemax: u64,
}
extern "C" fn statvfs(path: *const c_char, out: *mut StatVfs) -> c_int {
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    let r = check(unsafe { libc::statvfs(path, &mut s) });
    if r == 0 {
        let c = |v: u64| v.min(u32::MAX as u64) as u32;
        let counts = [c(s.f_blocks), c(s.f_bfree), c(s.f_bavail), c(s.f_files), c(s.f_ffree), c(s.f_favail)];
        unsafe { out.write(StatVfs { bsize: s.f_bsize, frsize: s.f_frsize, counts, fsid: s.f_fsid, flag: s.f_flag, namemax: s.f_namemax }) };
    }
    r
}

/// Darwin's 64-bit-inode struct statfs (2168 bytes); only the counts and names are filled.
#[repr(C)]
struct StatFs {
    bsize: u32,
    iosize: i32,
    counts: [u64; 5], // blocks, bfree, bavail, files, ffree
    fsid: [i32; 2],
    owner: u32,
    kind: u32,
    flags: u32,
    subtype: u32,
    type_name: [u8; 16],
    mount_on: [u8; 1024],
    mount_from: [u8; 1024],
    flags_ext: u32,
    reserved: [u32; 7],
}
extern "C" fn fstatfs(fd: c_int, out: *mut StatFs) -> c_int {
    let path = std::ffi::CString::new(format!("/proc/self/fd/{fd}")).unwrap();
    let mut target = [0u8; 1024];
    let n = unsafe { libc::readlink(path.as_ptr(), target.as_mut_ptr().cast(), 1023) };
    let real = if n > 0 { std::ffi::CString::new(&target[..n as usize]).unwrap_or_default() } else { path };
    statfs(real.as_ptr(), out)
}
extern "C" fn statfs(path: *const c_char, out: *mut StatFs) -> c_int {
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    let r = check(unsafe { libc::statfs(path, &mut s) });
    if r == 0 {
        let mut f: StatFs = unsafe { std::mem::zeroed() };
        f.bsize = s.f_bsize as u32;
        f.iosize = s.f_bsize as i32;
        f.counts = [s.f_blocks, s.f_bfree, s.f_bavail, s.f_files, s.f_ffree];
        f.type_name[..4].copy_from_slice(b"apfs");
        let p = unsafe { std::ffi::CStr::from_ptr(path) }.to_bytes();
        f.mount_on[..p.len().min(1023)].copy_from_slice(&p[..p.len().min(1023)]);
        unsafe { out.write(f) };
    }
    r
}

// ---- directories: Darwin DIR wraps a glibc DIR plus a Darwin dirent buffer ----------------

#[repr(C)]
#[derive(Clone)]
pub struct Dirent {
    ino: u64,
    seekoff: u64,
    reclen: u16,
    namlen: u16,
    kind: u8,
    pub name: [u8; 1024],
}
pub struct Dir {
    host: *mut libc::DIR,
    entry: Dirent,
}

fn wrap_dir(host: *mut libc::DIR) -> *mut Dir {
    if host.is_null() {
        fix_errno();
        return std::ptr::null_mut();
    }
    Box::into_raw(Box::new(Dir { host, entry: Dirent { ino: 0, seekoff: 0, reclen: 0, namlen: 0, kind: 0, name: [0; 1024] } }))
}
pub extern "C" fn opendir(path: *const c_char) -> *mut Dir {
    wrap_dir(unsafe { libc::opendir(path) })
}
extern "C" fn fdopendir(fd: c_int) -> *mut Dir {
    wrap_dir(unsafe { libc::fdopendir(fd) })
}
extern "C" fn dirfd(d: *mut Dir) -> c_int {
    unsafe { libc::dirfd((*d).host) }
}
pub extern "C" fn readdir(d: *mut Dir) -> *mut Dirent {
    unsafe {
        let e = libc::readdir((*d).host);
        if e.is_null() {
            return std::ptr::null_mut();
        }
        let name = std::ffi::CStr::from_ptr((*e).d_name.as_ptr()).to_bytes();
        let out = &mut (*d).entry;
        let n = name.len().min(1023);
        out.ino = (*e).d_ino;
        out.seekoff = (*e).d_off as u64;
        out.namlen = n as u16;
        out.reclen = std::mem::size_of::<Dirent>() as u16;
        out.kind = (*e).d_type; // DT_* values match
        out.name[..n].copy_from_slice(&name[..n]);
        out.name[n] = 0;
        out
    }
}
pub extern "C" fn closedir(d: *mut Dir) -> c_int {
    let d = unsafe { Box::from_raw(d) };
    check(unsafe { libc::closedir(d.host) })
}

// ---- sysctl --------------------------------------------------------------------------------

enum Value {
    Int(i32),
    Long(i64),
    Str(String),
    Bytes(Vec<u8>),
}

fn cpu_brand() -> String {
    std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|c| c.lines().find(|l| l.starts_with("model name")).and_then(|l| l.split(':').nth(1)).map(|v| v.trim().to_owned()))
        .unwrap_or_else(|| "Intel(R) Core(TM) CPU".into())
}

/// The processors Roblox is told about: the machine's, or as many as the launcher lets it use (`STARLIGHT_CPUS`; it also sets the
/// affinity). Not read from the affinity itself: GameMode changes that while we start.
pub fn ncpu() -> i32 {
    static N: std::sync::OnceLock<i32> = std::sync::OnceLock::new();
    let limit = || std::env::var("STARLIGHT_CPUS").ok().and_then(|v| v.parse().ok()).filter(|&n: &i32| n > 0);
    *N.get_or_init(|| limit().unwrap_or(unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) as i32 }))
}

fn memsize() -> i64 {
    super::mach::physical_memory() as i64
}

/// What a Darwin 24 (macOS 15) Intel Mac reports, with this machine's CPU and memory.
fn sysctl_value(name: &str) -> Option<Value> {
    Some(match name {
        "hw.ncpu" | "hw.activecpu" | "hw.logicalcpu" | "hw.logicalcpu_max" | "hw.physicalcpu" | "hw.physicalcpu_max" => Value::Int(ncpu()),
        "hw.memsize" => Value::Long(memsize()),
        "hw.pagesize" => Value::Long(4096),
        "hw.cpufrequency" | "hw.cpufrequency_max" => Value::Long(3_000_000_000),
        "hw.machine" => Value::Str("x86_64".into()),
        "hw.model" => Value::Str("MacPro7,1".into()),
        "hw.cputype" => Value::Int(7),
        "hw.byteorder" => Value::Int(1234),
        "machdep.cpu.brand_string" => Value::Str(cpu_brand()),
        "kern.ostype" => Value::Str("Darwin".into()),
        "kern.osrelease" => Value::Str("24.0.0".into()),
        "kern.osversion" => Value::Str("24A335".into()),
        "kern.osproductversion" => Value::Str("15.0".into()),
        "kern.hostname" => {
            let mut buf = [0u8; 256];
            unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
            Value::Str(String::from_utf8_lossy(&buf[..buf.iter().position(|&b| b == 0).unwrap_or(0)]).into_owned())
        }
        "kern.boottime" => {
            let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            let mut now = ts;
            unsafe {
                libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts);
                libc::clock_gettime(libc::CLOCK_REALTIME, &mut now);
            }
            let boot = now.tv_sec - ts.tv_sec;
            Value::Bytes([boot.to_le_bytes(), 0i64.to_le_bytes()].concat())
        }
        "hw.cpufamily" => Value::Int(0x1cf8_a03e_u32 as i32), // CPUFAMILY_INTEL_COMETLAKE
        "hw.packages" => Value::Int(1),
        "hw.cpu64bit_capable" => Value::Int(1),
        "machdep.cpu.logical_per_package" | "machdep.cpu.core_count" | "machdep.cpu.thread_count" => Value::Int(ncpu()),
        "hw.cpusubtype" => Value::Int(8),                     // CPU_SUBTYPE_X86_64_H
        n if n.starts_with("hw.optional.") => Value::Int(cpu_feature(&n["hw.optional.".len()..])? as i32),
        // struct kinfo_proc, all zero: in particular no P_TRACED in kp_proc.p_flag.
        "kern.proc" => Value::Bytes(vec![0; 648]),
        _ => return None,
    })
}

/// hw.optional.<name> from the host CPU. ARM names are absent on Intel Macs: None (ENOENT).
fn cpu_feature(name: &str) -> Option<bool> {
    use std::arch::is_x86_feature_detected as has;
    Some(match name {
        "x86_64" | "mmx" | "sse" | "sse2" | "floatingpoint" => true,
        "sse3" => has!("sse3"),
        "supplementalsse3" => has!("ssse3"),
        "sse4_1" => has!("sse4.1"),
        "sse4_2" => has!("sse4.2"),
        "aes" => has!("aes"),
        "avx1_0" => has!("avx"),
        "avx2_0" => has!("avx2"),
        "fma" => has!("fma"),
        "f16c" => has!("f16c"),
        "bmi1" => has!("bmi1"),
        "bmi2" => has!("bmi2"),
        "popcnt" => has!("popcnt"),
        "lzcnt" => has!("lzcnt"),
        "rdrand" => has!("rdrand"),
        "avx512f" => has!("avx512f"),
        "avx512cd" => has!("avx512cd"),
        "avx512dq" => has!("avx512dq"),
        "avx512bw" => has!("avx512bw"),
        "avx512vl" => has!("avx512vl"),
        _ => return None,
    })
}

/// Darwin MIBs the guest uses -> sysctlbyname names.
fn mib_name(mib: &[c_int]) -> Option<&'static str> {
    Some(match mib {
        [1, 1, ..] => "kern.ostype",
        [1, 2, ..] => "kern.osrelease",
        [1, 10, ..] => "kern.hostname",
        [1, 14, ..] => "kern.proc",
        [1, 21, ..] => "kern.boottime",
        [1, 65, ..] => "kern.osversion",
        [6, 1, ..] => "hw.machine",
        [6, 2, ..] => "hw.model",
        [6, 3, ..] => "hw.ncpu",
        [6, 7, ..] => "hw.pagesize",
        [6, 24, ..] => "hw.memsize",
        [6, 25, ..] => "hw.activecpu",
        _ => return None,
    })
}

fn sysctl_answer(name: &str, old: *mut c_void, oldlen: *mut usize) -> c_int {
    let Some(v) = sysctl_value(name) else {
        if name.starts_with("hw.optional.") {
            unsafe { *libc::__errno_location() = 2 }; // expected on Intel: ARM features
            return -1;
        }
        static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let mut seen = SEEN.lock().unwrap();
        if !seen.iter().any(|s| s == name) {
            eprintln!("starlight-rt: sysctl {name}: unknown, reporting ENOENT");
            seen.push(name.to_owned());
        }
        unsafe { *libc::__errno_location() = 2 };
        return -1;
    };
    let bytes = match v {
        Value::Int(i) => i.to_le_bytes().to_vec(),
        Value::Long(l) => l.to_le_bytes().to_vec(),
        Value::Str(s) => [s.as_bytes(), &[0]].concat(),
        Value::Bytes(b) => b,
    };
    unsafe {
        if oldlen.is_null() {
            return 0;
        }
        if old.is_null() {
            *oldlen = bytes.len();
            return 0;
        }
        if *oldlen < bytes.len() {
            *libc::__errno_location() = 12; // ENOMEM
            return -1;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), old.cast(), bytes.len());
        *oldlen = bytes.len();
    }
    0
}

extern "C" fn sysctlbyname(name: *const c_char, old: *mut c_void, oldlen: *mut usize, _new: *const c_void, _newlen: usize) -> c_int {
    sysctl_answer(&unsafe { std::ffi::CStr::from_ptr(name) }.to_string_lossy(), old, oldlen)
}
extern "C" fn sysctl(mib: *const c_int, len: u32, old: *mut c_void, oldlen: *mut usize, _new: *const c_void, _newlen: usize) -> c_int {
    let mib = unsafe { std::slice::from_raw_parts(mib, len as usize) };
    match mib_name(mib) {
        Some(name) => sysctl_answer(name, old, oldlen),
        None => sysctl_answer(&format!("mib {mib:?}"), old, oldlen),
    }
}

/// Fills `len` bytes with the 16-byte pattern repeated.
extern "C" fn memset_pattern16(b: *mut u8, pattern: *const u8, len: usize) {
    let pattern = unsafe { std::slice::from_raw_parts(pattern, 16) };
    for i in 0..len {
        unsafe { *b.add(i) = pattern[i % 16] };
    }
}

// ---- odds and ends new in 0.750 ------------------------------------------------------------

/// `_NSGetEnviron`: the address of `environ`.
extern "C" fn ns_get_environ() -> *mut *mut *mut c_char {
    unsafe extern "C" {
        static mut environ: *mut *mut c_char;
    }
    &raw mut environ
}
/// pthread_atfork lives in glibc's libc_nonshared.a; __register_atfork is the exported core.
extern "C" fn pthread_atfork(prepare: usize, parent: usize, child: usize) -> c_int {
    unsafe extern "C" {
        fn __register_atfork(prepare: usize, parent: usize, child: usize, dso: *mut c_void) -> c_int;
    }
    unsafe { __register_atfork(prepare, parent, child, std::ptr::null_mut()) }
}
/// Darwin madvise advice: NORMAL..DONTNEED (0-4) match; FREE 5 and FREE_REUSABLE 7 become
/// Linux MADV_FREE; FREE_REUSE 8 and the rest are hints we can drop.
extern "C" fn madvise(addr: *mut c_void, len: usize, advice: c_int) -> c_int {
    let host = match advice {
        0..=4 => advice,
        5 | 7 => libc::MADV_FREE,
        _ => return 0,
    };
    check(unsafe { libc::madvise(addr, len, host) })
}
extern "C" fn memset_s(s: *mut u8, smax: usize, c: c_int, n: usize) -> c_int {
    if s.is_null() {
        return 22;
    }
    unsafe { std::ptr::write_bytes(s, c as u8, n.min(smax)) };
    if n > smax { 84 } else { 0 } // Darwin EOVERFLOW when n exceeds the buffer
}
/// The macOS version we claim (kern.osproductversion 15.0), as dyld packs it: major << 16 | minor << 8.
const MACOS_VERSION: u32 = 15 << 16;
/// _availability_version_check: what `@available(macOS N, *)` compiles to. Each entry is
/// {platform, version}; true when the macOS entry (platform 1) is at or below our version.
/// Without it (a weak import bound to NULL) every @available check failed.
extern "C" fn availability_version_check(count: u32, versions: *const [u32; 2]) -> bool {
    let list = if versions.is_null() { &[][..] } else { unsafe { std::slice::from_raw_parts(versions, count as usize) } };
    list.iter().find(|v| v[0] == 1).is_some_and(|v| v[1] <= MACOS_VERSION)
}
/// No stack walking through guest frames: report an empty backtrace.
extern "C" fn backtrace(_buf: *mut usize, _size: c_int) -> c_int {
    0
}
extern "C" fn zero_ok() -> c_int {
    0
}
/// compiler-rt: 128-bit integer to double.
extern "C" fn floattidf(x: i128) -> f64 {
    x as f64
}
#[repr(C)]
struct ComplexF32 {
    re: f32,
    im: f32,
}
/// compiler-rt: complex float multiply (a + bi)(c + di), without C99 Annex G's inf/nan recovery.
extern "C" fn mulsc3(a: f32, b: f32, c: f32, d: f32) -> ComplexF32 {
    ComplexF32 { re: a * c - b * d, im: a * d + b * c }
}
/// Darwin RLIMIT numbers (CPU..CORE match; then RSS/AS 5, MEMLOCK 6, NPROC 7, NOFILE 8) and
/// RLIM_INFINITY (2^63 - 1) against Linux's.
fn rlimit_resource(r: c_int) -> Option<c_int> {
    Some(match r {
        0..=4 => r,
        5 => libc::RLIMIT_AS as c_int,
        6 => libc::RLIMIT_MEMLOCK as c_int,
        7 => libc::RLIMIT_NPROC as c_int,
        8 => libc::RLIMIT_NOFILE as c_int,
        _ => return None,
    })
}
const MAC_RLIM_INFINITY: u64 = (1 << 63) - 1;
extern "C" fn getrlimit(resource: c_int, out: *mut [u64; 2]) -> c_int {
    let Some(r) = rlimit_resource(resource) else { return fail(22) };
    let mut l = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    if unsafe { libc::getrlimit(r as _, &mut l) } != 0 {
        return check(-1);
    }
    let m = |v: u64| if v == libc::RLIM_INFINITY { MAC_RLIM_INFINITY } else { v };
    unsafe { *out = [m(l.rlim_cur), m(l.rlim_max)] };
    0
}
extern "C" fn setrlimit(resource: c_int, limit: *const [u64; 2]) -> c_int {
    let Some(r) = rlimit_resource(resource) else { return fail(22) };
    let [cur, max] = unsafe { *limit };
    let h = |v: u64| if v >= MAC_RLIM_INFINITY { libc::RLIM_INFINITY } else { v };
    check(unsafe { libc::setrlimit(r as _, &libc::rlimit { rlim_cur: h(cur), rlim_max: h(max) }) })
}
pub fn fail(mac_errno: c_int) -> c_int {
    unsafe { *libc::__errno_location() = mac_errno };
    -1
}

// ---- time, sysconf, randomness ------------------------------------------------------------

/// clock_gettime_nsec_np: the clock in nanoseconds, 0 on error.
extern "C" fn clock_gettime_nsec_np(id: c_int) -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    if clock_gettime(id, &mut ts) != 0 {
        return 0;
    }
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}
/// Darwin clock IDs: REALTIME 0, MONOTONIC_RAW 4/5, MONOTONIC 6, UPTIME_RAW 8/9,
/// PROCESS_CPUTIME 12, THREAD_CPUTIME 16.
extern "C" fn clock_gettime(id: c_int, ts: *mut libc::timespec) -> c_int {
    let host = match id {
        0 => libc::CLOCK_REALTIME,
        4 | 5 => libc::CLOCK_MONOTONIC_RAW,
        6 | 8 | 9 => libc::CLOCK_MONOTONIC,
        12 => libc::CLOCK_PROCESS_CPUTIME_ID,
        16 => libc::CLOCK_THREAD_CPUTIME_ID,
        _ => {
            unsafe { *libc::__errno_location() = 22 };
            return -1;
        }
    };
    check(unsafe { libc::clock_gettime(host, ts) })
}

/// Darwin _SC_* names the guest asks for.
extern "C" fn sysconf(name: c_int) -> libc::c_long {
    let host = match name {
        1 => libc::_SC_ARG_MAX,
        2 => libc::_SC_CHILD_MAX,
        3 => libc::_SC_CLK_TCK,
        4 => libc::_SC_NGROUPS_MAX,
        5 => libc::_SC_OPEN_MAX,
        29 => libc::_SC_PAGESIZE,
        57 | 58 => return ncpu() as libc::c_long, // _SC_NPROCESSORS_CONF, _ONLN
        200 => libc::_SC_PHYS_PAGES,
        _ => {
            unsafe { *libc::__errno_location() = 22 };
            return -1;
        }
    };
    unsafe { libc::sysconf(host) }
}

extern "C" fn arc4random() -> u32 {
    let mut v = 0u32;
    unsafe { libc::getrandom((&raw mut v).cast(), 4, 0) };
    v
}
extern "C" fn arc4random_buf(buf: *mut c_void, n: usize) {
    let mut done = 0;
    while done < n {
        let r = unsafe { libc::getrandom(buf.cast::<u8>().add(done).cast(), n - done, 0) };
        if r > 0 {
            done += r as usize;
        }
    }
}

extern "C" fn divti3(a: i128, b: i128) -> i128 {
    a / b
}

/// The XSI strerror_r (int result), not glibc's GNU one.
extern "C" fn strerror_r(e: c_int, buf: *mut c_char, n: usize) -> c_int {
    unsafe extern "C" {
        fn __xpg_strerror_r(e: c_int, buf: *mut c_char, n: usize) -> c_int;
    }
    unsafe { __xpg_strerror_r(e, buf, n) }
}

/// copyfile: not supported; libc++ falls back to read/write copying.
extern "C" fn copyfile_state_alloc() -> *mut c_void {
    std::ptr::null_mut()
}
extern "C" fn fcopyfile(_from: c_int, _to: c_int, _state: *mut c_void, _flags: u32) -> c_int {
    unsafe { *libc::__errno_location() = 45 }; // ENOTSUP
    -1
}
extern "C" fn copyfile_state_free(_s: *mut c_void) -> c_int {
    0
}

// ---- xattrs, locks, processes, sockets ----------------------------------------------------

/// Linux user attributes live in the "user." namespace; Darwin names have none.
fn xattr_name(name: *const c_char) -> std::ffi::CString {
    let n = unsafe { std::ffi::CStr::from_ptr(name) }.to_string_lossy();
    std::ffi::CString::new(format!("user.{n}")).unwrap_or_default()
}
/// options: XATTR_NOFOLLOW 1 (lgetxattr), XATTR_CREATE 2, XATTR_REPLACE 4.
extern "C" fn getxattr(path: *const c_char, name: *const c_char, value: *mut c_void, size: usize, _position: u32, options: c_int) -> isize {
    let n = xattr_name(name);
    let r = unsafe { if options & 1 != 0 { libc::lgetxattr(path, n.as_ptr(), value, size) } else { libc::getxattr(path, n.as_ptr(), value, size) } };
    if r < 0 {
        // ENODATA is Darwin's ENOATTR (93).
        unsafe { *libc::__errno_location() = if *libc::__errno_location() == libc::ENODATA { 93 } else { super::to_mac(*libc::__errno_location()) } };
    }
    r
}
extern "C" fn setxattr(path: *const c_char, name: *const c_char, value: *const c_void, size: usize, _position: u32, options: c_int) -> c_int {
    let n = xattr_name(name);
    let flags = (if options & 2 != 0 { libc::XATTR_CREATE } else { 0 }) | (if options & 4 != 0 { libc::XATTR_REPLACE } else { 0 });
    check(unsafe { if options & 1 != 0 { libc::lsetxattr(path, n.as_ptr(), value, size, flags) } else { libc::setxattr(path, n.as_ptr(), value, size, flags) } })
}
extern "C" fn removexattr(path: *const c_char, name: *const c_char, _options: c_int) -> c_int {
    let n = xattr_name(name);
    check(unsafe { libc::removexattr(path, n.as_ptr()) })
}
extern "C" fn flock(fd: c_int, op: c_int) -> c_int {
    check(unsafe { libc::flock(fd, op) })
}
extern "C" fn uuid_generate(out: *mut u8) {
    unsafe {
        libc::getrandom(out.cast(), 16, 0);
        *out.add(6) = (*out.add(6) & 0x0F) | 0x40;
        *out.add(8) = (*out.add(8) & 0x3F) | 0x80;
    }
}
/// The player forks only to start
/// Crashpad's handler (fork, setsid, posix_spawn), so fork pretends to succeed on the parent
/// side with a pid that waitpid reports as a clean exit; crash reporting stays off.
const FAKE_PID_BASE: c_int = 0x3fff_0000;
static NEXT_FAKE_PID: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(FAKE_PID_BASE);
extern "C" fn fork() -> c_int {
    // Crashpad's handler would answer its ChildPortHandshake through the newest socketpair: write
    // that answer (token, service name length, service name) so the parent's RunClient reads
    // a well-formed check-in, then looks the name up (bootstrap_look_up) and sends to it.
    let write_end = LAST_PIPE_WRITE.swap(-1, std::sync::atomic::Ordering::AcqRel);
    if write_end >= 0 {
        let name = b"org.chromium.crashpad.child_port_handshake.starlight";
        let mut msg = 0x5354_4c52u64.to_le_bytes().to_vec();
        msg.extend((name.len() as u32).to_le_bytes());
        msg.extend(name);
        unsafe { libc::write(write_end, msg.as_ptr().cast(), msg.len()) };
    } else if crate::appkit::desktop() {
        return check(unsafe { libc::fork() }); // Qt's QProcess: the child goes on to exec (process.rs)
    }
    NEXT_FAKE_PID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}
static LAST_PIPE_WRITE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
extern "C" fn pipe(fds: *mut c_int) -> c_int {
    check(unsafe { libc::pipe(fds) })
}
/// waitpid options WNOHANG 1, WUNTRACED 2 match Linux; status words use the same encoding.
extern "C" fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int {
    if pid > FAKE_PID_BASE {
        if !status.is_null() {
            unsafe { *status = 0 };
        }
        return pid;
    }
    check(unsafe { libc::waitpid(pid, status, options) })
}
/// Darwin socket option -> Linux (level, name). None: no Linux counterpart, so set is a no-op
/// and get reads 0. Only SOL_SOCKET, IPPROTO_TCP and IPPROTO_IP/IPV6 option numbers differ.
pub fn sockopt(level: c_int, name: c_int) -> Option<(c_int, c_int)> {
    let n = match (level, name) {
        (0xffff, 4) => libc::SO_REUSEADDR,
        (0xffff, 8) => libc::SO_KEEPALIVE,
        (0xffff, 0x20) => libc::SO_BROADCAST,
        (0xffff, 0x80) => libc::SO_LINGER,
        (0xffff, 0x200) => libc::SO_REUSEPORT,
        (0xffff, 0x400) => libc::SO_TIMESTAMP, // recvmsg translates the SCM_TIMESTAMP it brings
        (0xffff, 0x1001) => libc::SO_SNDBUF,
        (0xffff, 0x1002) => libc::SO_RCVBUF,
        (0xffff, 0x1005) => libc::SO_SNDTIMEO,
        (0xffff, 0x1006) => libc::SO_RCVTIMEO,
        (0xffff, 0x1007) => libc::SO_ERROR,
        (0xffff, 0x1008) => libc::SO_TYPE,
        // SO_NOSIGPIPE (0x1022) has no Linux option: sends pass MSG_NOSIGNAL instead.
        (0xffff, _) => return None,
        (6, 1) => libc::TCP_NODELAY,
        (6, 2) => libc::TCP_MAXSEG,
        (6, 0x10) => libc::TCP_KEEPIDLE, // Darwin TCP_KEEPALIVE: idle seconds before probes
        (6, 0x101) => libc::TCP_KEEPINTVL,
        (6, 0x102) => libc::TCP_KEEPCNT,
        (6, 0x105) => libc::TCP_FASTOPEN,
        (6, 0x201) => libc::TCP_NOTSENT_LOWAT,
        (0, 1) => libc::IP_OPTIONS,
        (0, 2) => libc::IP_HDRINCL,
        (0, 3) => libc::IP_TOS,
        (0, 4) => libc::IP_TTL,
        (0, 5) => libc::IP_RECVOPTS,
        (0, 6) => libc::IP_RETOPTS,
        (0, 9) => libc::IP_MULTICAST_IF,
        (0, 10) => libc::IP_MULTICAST_TTL,
        (0, 11) => libc::IP_MULTICAST_LOOP,
        (0, 12) => libc::IP_ADD_MEMBERSHIP,
        (0, 13) => libc::IP_DROP_MEMBERSHIP,
        (0, 24) => libc::IP_RECVTTL,
        (0, 26) => libc::IP_PKTINFO,
        (0, 27) => libc::IP_RECVTOS,
        (0, 28) => libc::IP_MTU_DISCOVER, // IP_DONTFRAG; the value is translated in setsockopt
        (41, 4) => libc::IPV6_UNICAST_HOPS,
        (41, 9) => libc::IPV6_MULTICAST_IF,
        (41, 10) => libc::IPV6_MULTICAST_HOPS,
        (41, 11) => libc::IPV6_MULTICAST_LOOP,
        (41, 12) => libc::IPV6_ADD_MEMBERSHIP,
        (41, 13) => libc::IPV6_DROP_MEMBERSHIP,
        (41, 27) => libc::IPV6_V6ONLY,
        (41, 35) => libc::IPV6_RECVTCLASS,
        (41, 36) => libc::IPV6_TCLASS,
        (41, 37) => libc::IPV6_RECVHOPLIMIT,
        (41, 46) => libc::IPV6_PKTINFO,
        (41, 47) => libc::IPV6_HOPLIMIT,
        (41, 61) => libc::IPV6_RECVPKTINFO,
        (41, 62) => libc::IPV6_DONTFRAG,
        _ => return None,
    };
    Some((if level == 0xffff { libc::SOL_SOCKET } else { level }, n))
}
extern "C" fn setsockopt(fd: c_int, level: c_int, name: c_int, value: *const c_void, len: u32) -> c_int {
    let r = match sockopt(level, name) {
        // IP_DONTFRAG on/off is Linux's path-MTU-discovery mode DO/DONT.
        Some((l, n)) if n == libc::IP_MTU_DISCOVER && l == 0 && len >= 4 => {
            let v: c_int = if unsafe { *(value as *const c_int) } != 0 { libc::IP_PMTUDISC_DO } else { libc::IP_PMTUDISC_DONT };
            check(unsafe { libc::setsockopt(fd, l, n, (&raw const v).cast(), 4) })
        }
        Some((l, n)) => check(unsafe { libc::setsockopt(fd, l, n, value, len) }),
        None => 0,
    };
    if debug_net() {
        let v = if len >= 4 && !value.is_null() { unsafe { *(value as *const c_int) } } else { -1 };
        eprintln!("starlight-rt: setsockopt fd {fd} level {level:#x} name {name:#x} len {len} value {v} -> {r} (host {:?})", sockopt(level, name));
    }
    r
}
/// STARLIGHT_DEBUG_NET=1: log socket options as the client sets and reads them.
pub fn debug_net() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("STARLIGHT_DEBUG_NET").is_some())
}
/// Darwin AF_INET6 is 30.
pub fn family(f: c_int) -> c_int {
    if f == 30 { libc::AF_INET6 } else { f }
}
extern "C" fn socketpair(domain: c_int, kind: c_int, protocol: c_int, fds: *mut c_int) -> c_int {
    let r = check(unsafe { libc::socketpair(family(domain), kind, protocol, fds) });
    if r == 0 {
        // fds[1] is the end a Crashpad handshake server writes to (see fork).
        LAST_PIPE_WRITE.store(unsafe { *fds.add(1) }, std::sync::atomic::Ordering::Release);
    }
    r
}
extern "C" fn shutdown(fd: c_int, how: c_int) -> c_int {
    check(unsafe { libc::shutdown(fd, how) })
}

// ---- process odds and ends ------------------------------------------------------------------

/// glibc keeps atexit in libc_nonshared.a, so there is no shared symbol to pass through.
extern "C" fn atexit(f: extern "C" fn()) -> c_int {
    unsafe extern "C" {
        fn __cxa_atexit(f: extern "C" fn(usize), arg: usize, dso: usize) -> c_int;
    }
    extern "C" fn call(f: usize) {
        let f: extern "C" fn() = unsafe { std::mem::transmute(f) };
        f()
    }
    unsafe { __cxa_atexit(call, f as usize, 0) }
}
extern "C" fn strerror(e: c_int) -> *const c_char {
    unsafe { libc::strerror(super::to_linux(e)) }
}

/// CommonCrypto: 0 is success. StudioMCP makes its login token from these bytes.
extern "C" fn cc_random(buf: *mut c_void, n: usize) -> c_int {
    arc4random_buf(buf, n);
    0
}
/// Darwin's codes (see `net`), its wording.
extern "C" fn gai_strerror(e: c_int) -> *const c_char {
    match e {
        0 => c"success",
        2 => c"Temporary failure in name resolution",
        3 => c"Invalid value for ai_flags",
        4 => c"Non-recoverable failure in name resolution",
        5 => c"ai_family not supported",
        6 => c"Memory allocation failure",
        8 => c"nodename nor servname provided, or not known",
        9 => c"servname not supported for ai_socktype",
        10 => c"ai_socktype not supported",
        11 => c"System error",
        _ => c"Unknown error",
    }.as_ptr()
}
/// Darwin struct utsname: five fields of 256 bytes.
extern "C" fn uname(out: *mut [[u8; 256]; 5]) -> c_int {
    let fields: [&[u8]; 5] = [b"Darwin", b"localhost", b"24.0.0", b"Darwin Kernel Version 24.0.0", b"x86_64"];
    let out = unsafe { &mut *out };
    *out = [[0; 256]; 5];
    out.iter_mut().zip(fields).for_each(|(o, f)| o[..f.len()].copy_from_slice(f));
    0
}

/// Darwin struct passwd: name, passwd, uid, gid, change, class, gecos, dir, shell, expire.
#[repr(C)]
pub struct Passwd {
    name: *const c_char,
    passwd: *const c_char,
    uid: u32,
    gid: u32,
    change: i64,
    class: *const c_char,
    gecos: *const c_char,
    dir: *const c_char,
    shell: *const c_char,
    expire: i64,
}
/// The guest's home is Starlight's home directory, so ~/Library resolves inside it.
pub fn passwd_for(uid: u32) -> Passwd {
    static STRINGS: std::sync::OnceLock<(std::ffi::CString, std::ffi::CString)> = std::sync::OnceLock::new();
    let (name, dir) = STRINGS.get_or_init(|| {
        let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
        (std::ffi::CString::new(user).unwrap(), std::ffi::CString::new(crate::objc::system::home()).unwrap())
    });
    Passwd {
        name: name.as_ptr(),
        passwd: c"*".as_ptr(),
        uid,
        gid: unsafe { libc::getgid() },
        change: 0,
        class: c"".as_ptr(),
        gecos: name.as_ptr(),
        dir: dir.as_ptr(),
        shell: c"/bin/zsh".as_ptr(),
        expire: 0,
    }
}
extern "C" fn getpwuid(uid: u32) -> *mut Passwd {
    thread_local! {
        static ENTRY: std::cell::UnsafeCell<std::mem::MaybeUninit<Passwd>> = const { std::cell::UnsafeCell::new(std::mem::MaybeUninit::uninit()) };
    }
    ENTRY.with(|e| unsafe {
        (*e.get()).write(passwd_for(uid));
        (*e.get()).as_mut_ptr()
    })
}
extern "C" fn getpwuid_r(uid: u32, out: *mut Passwd, _buf: *mut c_char, _len: usize, result: *mut *mut Passwd) -> c_int {
    unsafe {
        out.write(passwd_for(uid));
        *result = out;
    }
    0
}

extern "C" fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int {
    let r = check(unsafe { libc::socket(family(domain), kind, protocol) });
    if r >= 0 && kind & 0xf == libc::SOCK_STREAM && matches!(family(domain), libc::AF_INET | libc::AF_INET6) {
        // A connection that died without a word (VPN switched, Wi-Fi changed) fails after 15 s without an answer, so Roblox opens
        // a new one. Without this, each request on the old one hangs for as long as Roblox waits: 120 s in Studio.
        let ms: c_int = 15_000;
        unsafe { libc::setsockopt(r, libc::IPPROTO_TCP, libc::TCP_USER_TIMEOUT, (&raw const ms).cast(), 4) };
    }
    r
}

/// Darwin fcntl: F_GETLK 7, F_SETLK 8, F_SETLKW 9, F_DUPFD_CLOEXEC 67; struct flock is
/// { start, len, pid, type, whence } with F_RDLCK 1, F_UNLCK 2, F_WRLCK 3.
extern "C" fn fcntl(fd: c_int, cmd: c_int, arg: usize) -> c_int {
    let flags_to_mac = |f: c_int| {
        const MAP: [(c_int, c_int); 3] = [(libc::O_NONBLOCK, 0x4), (libc::O_APPEND, 0x8), (libc::O_SYNC, 0x80)];
        MAP.iter().filter(|(l, _)| f & l != 0).fold(f & 3, |acc, (_, m)| acc | m)
    };
    unsafe {
        match cmd {
            0 | 67 => {
                let new = check(libc::fcntl(fd, if cmd == 0 { libc::F_DUPFD } else { libc::F_DUPFD_CLOEXEC }, arg as c_int));
                super::kqueue::duplicated(fd, new);
                new
            }
            1 | 2 => check(libc::fcntl(fd, cmd, arg as c_int)),
            3 => {
                let r = check(libc::fcntl(fd, libc::F_GETFL));
                if r < 0 { r } else { flags_to_mac(r) }
            }
            4 => check(libc::fcntl(fd, libc::F_SETFL, open_flags(arg as c_int))),
            7..=9 => {
                #[repr(C)]
                struct MacFlock {
                    start: i64,
                    len: i64,
                    pid: i32,
                    kind: i16,
                    whence: i16,
                }
                let m = &mut *(arg as *mut MacFlock);
                let mut l: libc::flock = std::mem::zeroed();
                l.l_start = m.start;
                l.l_len = m.len;
                l.l_pid = m.pid;
                l.l_whence = m.whence;
                l.l_type = match m.kind { 1 => libc::F_RDLCK, 3 => libc::F_WRLCK, _ => libc::F_UNLCK } as i16;
                let host = [libc::F_GETLK, libc::F_SETLK, libc::F_SETLKW][cmd as usize - 7];
                let r = check(libc::fcntl(fd, host, &mut l));
                if r == 0 && cmd == 7 {
                    m.kind = match l.l_type as c_int { libc::F_RDLCK => 1, libc::F_WRLCK => 3, _ => 2 };
                    m.start = l.l_start;
                    m.len = l.l_len;
                    m.pid = l.l_pid;
                }
                r
            }
            // F_NOCACHE, F_FULLFSYNC, F_SETNOSIGPIPE, F_RDAHEAD, ...: no Linux counterpart.
            _ => 0,
        }
    }
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

/// The compiler's atomics for values no single instruction can move (more than 16 bytes).
static WIDE: std::sync::Mutex<()> = std::sync::Mutex::new(());
extern "C" fn atomic_load(size: usize, from: *const u8, to: *mut u8, _order: c_int) {
    let _held = WIDE.lock();
    unsafe { std::ptr::copy_nonoverlapping(from, to, size) };
}
extern "C" fn atomic_store(size: usize, to: *mut u8, from: *const u8, _order: c_int) {
    let _held = WIDE.lock();
    unsafe { std::ptr::copy_nonoverlapping(from, to, size) };
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    table! {
        "___atomic_load" => atomic_load, "___atomic_store" => atomic_store,
        "_read" => read,
        "_write" => write,
        "_writev" => writev,
        "_pipe" => pipe,
        "_rmdir" => rmdir,
        "_rename" => rename,
        "_readlink" => readlink,
        "_mmap" => mmap,
        "__NSGetExecutablePath" => ns_get_executable_path,
        "_open" => open,
        "_fopen" => fopen,
        "_openat" => openat, "_shm_open" => shm_open, "_shm_unlink" => shm_unlink,
        "_unlinkat" => unlinkat,
        "_fchmodat" => fchmodat,
        "_utimensat" => utimensat, "_futimens" => futimens,
        "_stat" => stat,
        "_lstat" => lstat,
        "_fstat" => fstat,
        "_statvfs" => statvfs,
        "__NSGetEnviron" => ns_get_environ,
        "_madvise" => madvise,
        "_memset_s" => memset_s,
        "__availability_version_check" => availability_version_check,
        "_kqueue" => super::kqueue::kqueue,
        "_kevent" => super::kqueue::kevent,
        "_fstatfs" => fstatfs,
        "_backtrace" => backtrace,
        "_pthread_set_qos_class_self_np" => zero_ok,
        "_pthread_atfork" => pthread_atfork,
        "___floattidf" => floattidf,
        "___mulsc3" => mulsc3,
        "_getrlimit" => getrlimit,
        "_setrlimit" => setrlimit,
        "_clock_gettime_nsec_np" => clock_gettime_nsec_np,
        "_statfs" => statfs,
        "_opendir" => opendir,
        "_fdopendir" => fdopendir,
        "_readdir" => readdir,
        "_closedir" => closedir,
        "_clock_gettime" => clock_gettime,
        "_sysconf" => sysconf,
        "_arc4random" => arc4random,
        "_arc4random_buf" => arc4random_buf,
        "___divti3" => divti3,
        "_strerror_r" => strerror_r,
        "_copyfile_state_alloc" => copyfile_state_alloc,
        "_copyfile_state_free" => copyfile_state_free,
        "_fcopyfile" => fcopyfile,
        "_sysctl" => sysctl,
        "_sysctlbyname" => sysctlbyname,
        "_memset_pattern16" => memset_pattern16,
        "_getxattr" => getxattr, "_setxattr" => setxattr, "_removexattr" => removexattr, "_flock" => flock,
        "_uuid_generate" => uuid_generate, "_fork" => fork, "_waitpid" => waitpid,
        "_setgroups" => zero_ok,
        "__NSGetArgc" => ns_get_argc, "__NSGetArgv" => ns_get_argv, "_dirfd" => dirfd, "_gai_strerror" => gai_strerror,
        "_uname" => uname, "_CCRandomGenerateBytes" => cc_random, "_setsockopt" => setsockopt,
        "_socketpair" => socketpair, "_shutdown" => shutdown, "_atexit" => atexit, "_atexit_b" => zero_ok, "_strerror" => strerror,
        "_getpwuid" => getpwuid, "_getpwuid_r" => getpwuid_r, "_socket" => socket, "_fcntl" => fcntl,
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_dead_connection_gives_up() {
        let fd = super::socket(2, 1, 0);
        let (mut ms, mut len) = (0i32, 4);
        unsafe { libc::getsockopt(fd, libc::IPPROTO_TCP, libc::TCP_USER_TIMEOUT, (&raw mut ms).cast(), &mut len) };
        unsafe { libc::close(fd) };
        assert_eq!(ms, 15_000);
    }
    #[test]
    fn mod_paths() {
        let p = b"/d/RobloxPlayer.app/Contents/Resources/content/sounds/ouch.ogg";
        assert_eq!(super::resources_rel(p), Some(&b"content/sounds/ouch.ogg"[..]));
        assert_eq!(super::resources_rel(b"/d/RobloxPlayer.app/Contents/MacOS/RobloxPlayer"), None);
    }
    #[test]
    fn flags_and_layouts() {
        assert_eq!(super::map_flags(0x1002), libc::MAP_ANONYMOUS | libc::MAP_PRIVATE);
        assert_eq!(super::map_flags(0x1012 | 0x40), libc::MAP_ANONYMOUS | libc::MAP_PRIVATE | libc::MAP_FIXED | libc::MAP_NORESERVE);
        assert_eq!(super::open_flags(0x0602 | 0x1000000), libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC);
        assert_eq!(std::mem::size_of::<super::Stat>(), 144, "Darwin struct stat (64-bit inodes)");
        assert_eq!(std::mem::offset_of!(super::Stat, size), 96);
        assert_eq!(super::sockopt(6, 0x10), Some((libc::IPPROTO_TCP, libc::TCP_KEEPIDLE)), "Darwin TCP_KEEPALIVE");
        assert_eq!(super::sockopt(0, 3), Some((0, libc::IP_TOS)), "Darwin IP_TOS is 3, Linux 1");
        assert_eq!(super::sockopt(0xffff, 0x1022), None, "SO_NOSIGPIPE");
        assert!(super::availability_version_check(1, [[1, 11 << 16]].as_ptr()), "@available(macOS 11)");
        assert!(!super::availability_version_check(1, [[1, 26 << 16]].as_ptr()), "@available(macOS 26)");
    }
}
