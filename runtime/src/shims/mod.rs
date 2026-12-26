//! Host implementations of the guest's imports, by Mach-O symbol name.
//!
//! Three kinds: functions whose macOS and glibc ABIs are identical pass straight through to
//! the host (no wrapper in the call path); functions whose ABI differs (struct layouts,
//! flag values, errno numbers) are implemented here; data symbols point at statics.
//! Anything else stays unresolved and faults with its name (see fault.rs).

pub mod audio;
pub mod dispatch;
pub mod files;
pub mod fsevents;
pub mod iokit;
pub mod kqueue;
pub mod locale;
pub mod net;
pub mod relay;
pub mod signal;
pub mod posix;
pub mod process;
pub mod mach;
pub mod pthread;

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::OnceLock;

/// The guest's errno is the host's errno; wrappers translate Linux numbers to Darwin ones.
/// Numbers 1-34 are the same on both, except 11.
/// Darwin errno -> Linux (the inverse of `to_mac`, for functions taking an errno).
pub fn to_linux(e: c_int) -> c_int {
    (1..=133).find(|&l| to_mac(l) == e && l != 95 || (e == 45 && l == 95)).unwrap_or(e)
}

pub fn to_mac(e: c_int) -> c_int {
    match e {
        11 => 35,           // EAGAIN
        35 => 11,           // EDEADLK
        36 => 63,           // ENAMETOOLONG
        37 => 77,           // ENOLCK
        38 => 78,           // ENOSYS
        39 => 66,           // ENOTEMPTY
        40 => 62,           // ELOOP
        42 => 91,           // ENOMSG
        43 => 90,           // EIDRM
        61 => 96,           // ENODATA
        62 => 101,          // ETIME
        71 => 100,          // EPROTO
        74 => 94,           // EBADMSG
        75 => 84,           // EOVERFLOW
        84 => 92,           // EILSEQ
        88..=94 => e - 50,  // ENOTSOCK..ESOCKTNOSUPPORT = 38..44
        95 => 45,           // EOPNOTSUPP / ENOTSUP
        96..=111 => e - 50, // EPFNOSUPPORT..ECONNREFUSED = 46..61
        112 => 64,          // EHOSTDOWN
        113 => 65,          // EHOSTUNREACH
        114 => 37,          // EALREADY
        115 => 36,          // EINPROGRESS
        116 => 70,          // ESTALE
        122 => 69,          // EDQUOT
        125 => 89,          // ECANCELED
        130 => 105,         // EOWNERDEAD
        131 => 104,         // ENOTRECOVERABLE
        _ => e,
    }
}

/// Translates the host errno in place after a failed host call.
pub fn fix_errno() {
    unsafe {
        let e = libc::__errno_location();
        *e = to_mac(*e);
    }
}

/// Host functions with the same ABI on macOS and Linux (errno values they set are <= 34).
/// The guest name is this name with a leading underscore.
const PASSTHROUGH: &[&str] = &[
    // memory and strings
    "memchr", "memcmp", "memcpy", "memmove", "memset", "bzero", "strcat", "strchr", "strcmp",
    "strcpy", "strcspn", "strdup", "strlen", "strncat", "strncmp", "strncpy", "strnlen",
    "strpbrk", "strrchr", "strspn", "strstr", "strtok_r", "strcasecmp", "strncasecmp",
    "strlcpy", "strlcat", "wcscpy", "wcslen", "wmemcmp", "wmemcpy", "basename",
    "__memcpy_chk", "__memmove_chk", "__memset_chk", "__strcat_chk", "__strlcpy_chk",
    // allocation
    "malloc", "calloc", "realloc", "free", "posix_memalign",
    // conversion, sorting, formatting (FILE* values are host FILE*s, see the stdio statics)
    "atof", "atoi", "atol", "atoll", "strtod", "strtof", "strtol", "strtoll", "strtoul",
    "strtoull", "bsearch", "qsort", "rand", "rand_r", "srand", "snprintf", "sprintf",
    "vsnprintf", "sscanf", "__sprintf_chk", "__vsnprintf_chk", "printf", "puts", "fprintf",
    "vfprintf", "fputc", "fputs", "fwrite", "fread", "fgets", "fflush", "fclose", "feof",
    "ferror", "clearerr", "fileno", "fseek", "fseeko", "ftell", "ftello", "rewind", "setbuf",
    "setvbuf", "getenv", "setenv", "time", "difftime", "clock", "gmtime", "gmtime_r",
    "localtime", "localtime_r", "mktime", "timegm", "strftime", "localeconv",
    // files and time whose errors are all <= 34
    "lseek", "access", "getcwd", "chdir", "mkdir", "unlink", "mprotect", "munmap",
    "setsid", "utime", "gettimeofday", "nanosleep", "usleep", "gethostname", "isatty", "remove",
    "symlink", "link", "truncate", "ftruncate", "fchmod", "realpath", "select", "poll", "aligned_alloc", "if_nametoindex", "if_indextoname",
    // wide characters (wchar_t is 32-bit on both) and the rest of stdio
    "strtold", "wcstol", "wcstoul", "wcstoll", "wcstoull", "wcstof", "wcstod", "wcstold",
    "swprintf", "wmemchr", "getc", "ungetc", "getwc", "ungetwc", "fputwc", "catopen", "catgets",
    "catclose",
    // process
    "__cxa_atexit", "exit", "_exit", "_Exit", "abort", "__stack_chk_fail",
    "getpid", "getuid", "geteuid", "getgid", "getegid", "getpagesize", "sched_yield",
    // 0.750 additions with identical ABIs: math (long double is x87 on both), files, strings
    "log2", "exp2", "ilogb", "scalbn", "nextafter", "nextafterf", "nan", "nanf", "modff", "remainderf", "remquof",
    "sinhf", "asinhf", "cbrtf", "erff", "lroundf", "roundl", "powl", "frexpl", "ldexpl", "llroundl", "fmal", "lldiv",
    "pread", "pwrite", "readv", "fchown", "chown", "lchown", "chmod", "dup2", "fsync", "getppid", "fdopen", "fgetc",
    "putchar", "random", "strtok", "strndup", "valloc", "wcscmp", "wcsncpy", "unsetenv", "mkstemp", "mkdtemp", "mlock",
    "munlock", "dup", "getentropy", "pause", "setuid", "setgid", "setpgid", "chroot", "tzset", "backtrace_symbols", "timezone", "daylight", "tzname", "futimes", "lutimes", "utimes", "vsscanf", "ttyname_r",
    // for Studio: strings, time, stdio, names (struct group, servent and hostent are laid out alike)
    "strcoll", "strsignal", "strptime", "ctime", "srandom", "wcscoll", "wcsrchr", "wmemset", "vsprintf", "vasprintf", "perror", "tempnam", "getchar",
    "flockfile", "funlockfile", "putenv", "posix_madvise", "getgrgid_r", "getservbyname", "getservbyport", "gethostbyname", "ttyname", "hypot",
    "mbstowcs", "mbsrtowcs", "mbtowc", "wcstombs", "wcsrtombs", "wctomb", "expm1f", "logb", "j0", "j1", "jn", "y0", "y1", "yn",
    // math
    "acos", "acosf", "asin", "asinf", "atan", "atan2", "atan2f", "atanf", "cbrt", "ceil",
    "ceilf", "cos", "cosf", "cosh", "coshf", "erfcf", "exp", "exp2f", "expf", "expm1", "floor",
    "floorf", "fmod", "fmodf", "frexp", "frexpf", "hypotf", "ldexp", "ldexpf", "llround",
    "llroundf", "log", "log10", "log10f", "log2f", "logbf", "logf", "lround", "modf", "pow",
    "powf", "rint", "rintf", "round", "roundf", "scalbnf", "sin", "sinf", "sinh", "tan",
    "tanf", "tanh", "tanhf", "trunc", "truncf",
];

/// Guest names that differ from the host name only by Darwin decoration.
const RENAMED: &[(&str, &str)] = &[
    ("___bzero", "bzero"),
    ("__exit", "_exit"),
    ("__Exit", "_Exit"),
    ("_malloc_size", "malloc_usable_size"),
    ("___exp10", "exp10"),
    ("___exp10f", "exp10f"),
    ("_vfree", "free"),
    ("___strlcat_chk", "strlcat"), // the trailing object-size argument is ignored
    ("___strncpy_chk", "strncpy"),
];

fn host_symbol(name: &str) -> Option<usize> {
    static LIBM: OnceLock<usize> = OnceLock::new();
    let libm = *LIBM.get_or_init(|| unsafe { libc::dlopen(c"libm.so.6".as_ptr(), libc::RTLD_NOW) as usize });
    let c = std::ffi::CString::new(name).ok()?;
    let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c.as_ptr()) };
    let p = if p.is_null() && libm != 0 { unsafe { libc::dlsym(libm as *mut c_void, c.as_ptr()) } } else { p };
    (!p.is_null()).then_some(p as usize)
}

// ---- data symbols -------------------------------------------------------------------

#[repr(C, align(16))]
pub struct Data<const N: usize>(pub [u8; N]);
unsafe impl<const N: usize> Sync for Data<N> {}

static STACK_CHK_GUARD: OnceLock<u64> = OnceLock::new();
static IN6ADDR_ANY: Data<16> = Data([0; 16]);
static IN6ADDR_LOOPBACK: Data<16> = Data([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
static VM_PAGE_SIZE: usize = 4096;
/// NDR_record: little-endian x86 data representation.
static NDR_RECORD: Data<8> = Data([0, 0, 0, 0, 1, 0, 0, 0]);

unsafe extern "C" {
    static stdin: *mut libc::FILE;
    static stdout: *mut libc::FILE;
    static stderr: *mut libc::FILE;
    static environ: *const *const c_char;
}

// ---- small functions with Darwin-specific ABIs --------------------------------------

#[repr(C)]
struct SinCos {
    sin: f64,
    cos: f64,
}
#[repr(C)]
struct SinCosF {
    sin: f32,
    cos: f32,
}
extern "C" fn sincos_stret(x: f64) -> SinCos {
    SinCos { sin: x.sin(), cos: x.cos() }
}
extern "C" fn sincosf_stret(x: f32) -> SinCosF {
    SinCosF { sin: x.sin(), cos: x.cos() }
}

/// Darwin FP_* numbering: NAN 1, INFINITE 2, ZERO 3, NORMAL 4, SUBNORMAL 5.
fn fpclass(c: std::num::FpCategory) -> c_int {
    use std::num::FpCategory::*;
    match c {
        Nan => 1,
        Infinite => 2,
        Zero => 3,
        Normal => 4,
        Subnormal => 5,
    }
}
extern "C" fn fpclassifyd(x: f64) -> c_int {
    fpclass(x.classify())
}
extern "C" fn fpclassifyf(x: f32) -> c_int {
    fpclass(x.classify())
}

extern "C" fn udivti3(a: u128, b: u128) -> u128 {
    a / b
}

extern "C" fn assert_rtn(func: *const c_char, file: *const c_char, line: c_int, expr: *const c_char) -> ! {
    let s = |p: *const c_char| if p.is_null() { "?".into() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy() };
    eprintln!("Assertion failed: ({}), function {}, file {}, line {line}.", s(expr), s(func), s(file));
    std::process::abort()
}

extern "C" fn error_location() -> *mut c_int {
    unsafe { libc::__errno_location() }
}

extern "C" fn check_fd_set_overflow(fd: c_int, _set: *const c_void, unlimited: c_int) -> c_int {
    (unlimited != 0 || (0..1024).contains(&fd)) as c_int
}

extern "C" fn os_atomic_add32_barrier(amount: i32, value: *const std::sync::atomic::AtomicI32) -> i32 {
    unsafe { (*value).fetch_add(amount, std::sync::atomic::Ordering::SeqCst) + amount }
}
extern "C" fn os_atomic_cas32_barrier(old: i32, new: i32, value: *const std::sync::atomic::AtomicI32) -> bool {
    unsafe { (*value).compare_exchange(old, new, std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst) }.is_ok()
}
extern "C" fn os_memory_barrier() {
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst)
}

// ---- registry -----------------------------------------------------------------------

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

fn build() -> HashMap<&'static str, usize> {
    let guard = STACK_CHK_GUARD.get_or_init(|| {
        let mut g = 0u64;
        unsafe { libc::getrandom((&raw mut g).cast(), 8, 0) };
        g & !0xFF // low byte zero stops string overreads, as glibc does
    });
    let mut t: HashMap<&'static str, usize> = table! {
        "___error" => error_location,
        "___sincos_stret" => sincos_stret,
        "___sincosf_stret" => sincosf_stret,
        "___fpclassifyd" => fpclassifyd,
        "___fpclassifyf" => fpclassifyf,
        "___udivti3" => udivti3,
        "___assert_rtn" => assert_rtn,
        "___darwin_check_fd_set_overflow" => check_fd_set_overflow,
        "_OSAtomicAdd32Barrier" => os_atomic_add32_barrier,
        "_OSAtomicCompareAndSwap32Barrier" => os_atomic_cas32_barrier,
        "_OSAtomicCompareAndSwapIntBarrier" => os_atomic_cas32_barrier,
        "_OSMemoryBarrier" => os_memory_barrier,
    }
    .into_iter()
    .collect();
    let data: [(&'static str, usize); 9] = [
        ("___stack_chk_guard", guard as *const u64 as usize),
        ("___stdinp", &raw const stdin as usize),
        ("___stdoutp", &raw const stdout as usize),
        ("___stderrp", &raw const stderr as usize),
        ("_environ", &raw const environ as usize),
        ("_in6addr_any", &IN6ADDR_ANY as *const _ as usize),
        ("_in6addr_loopback", &IN6ADDR_LOOPBACK as *const _ as usize),
        ("_vm_page_size", &VM_PAGE_SIZE as *const _ as usize),
        ("_NDR_record", &NDR_RECORD as *const _ as usize),
    ];
    t.extend(data);
    t.extend(pthread::symbols());
    t.extend(posix::symbols());
    t.extend(files::symbols());
    t.extend(fsevents::symbols());
    t.extend(process::symbols());
    t.extend(locale::symbols());
    t.extend(crate::objc::symbols());
    t.extend(dispatch::symbols());
    t.extend(net::symbols());
    t.extend(signal::symbols());
    t.extend(crate::appkit::symbols());
    t.extend(mach::symbols());
    t.extend(audio::symbols());
    t.extend(iokit::symbols());
    t.extend(crate::metal::symbols());
    t
}

static EXECUTABLE: OnceLock<std::ffi::CString> = OnceLock::new();

/// Records the guest executable's path (for _NSGetExecutablePath and friends).
pub fn set_executable_path(path: &str) {
    let abs = std::fs::canonicalize(path).map_or_else(|_| path.to_owned(), |p| p.display().to_string());
    let _ = EXECUTABLE.set(std::ffi::CString::new(abs).unwrap_or_default());
}

pub fn executable_path() -> &'static std::ffi::CStr {
    EXECUTABLE.get().map_or(c"", |p| p.as_c_str())
}

/// Last resort for a non-weak import nothing provides: framework classes get a stub class
/// (so the guest's subclasses and class references work) whose methods report themselves.
pub fn fallback(_library: &str, symbol: &str) -> Option<usize> {
    crate::objc::stub_class_symbol(symbol).or_else(|| constant(symbol))
}

/// Framework constants we do not define one by one: string keys and notification names
/// become stable NSString constants (compared by identity or contents, never parsed).
fn constant(symbol: &str) -> Option<usize> {
    static ZEROS: Data<1024> = Data([0; 1024]);
    let name = symbol.strip_prefix('_')?;
    // Zero-valued data: geometry constants (CGPointZero, NSZeroRect, ...), an invalid CMTime, the
    // default os_log handle and the resolver state (__res) start out all zeros.
    if matches!(name, "kCMTimeInvalid" | "kIOMasterPortDefault" | "_os_log_default" | "_res")
        || (name.starts_with("CG") || name.starts_with("NS")) && name.contains("Zero")
    {
        return Some(&ZEROS as *const _ as usize);
    }
    if let Some(value) = crate::appkit::gamepad::apple_constant(name) {
        return Some(crate::objc::foundation::string_constant(value));
    }
    const SUFFIXES: [&str; 6] = ["Key", "Notification", "Domain", "Type", "Mode", "Name"];
    let looks_constant = name.starts_with('k') && name.chars().nth(1).is_some_and(|c| c.is_ascii_uppercase())
        // (a function such as CFBundleGetValueForInfoDictionaryKey is none)
        || name.starts_with(|c: char| c.is_ascii_uppercase()) && SUFFIXES.iter().any(|s| name.ends_with(s)) && !["Get", "Copy", "Create", "Set", "Add", "Run", "Is", "Contains"].iter().any(|verb| name.contains(verb))
        || name.starts_with("AVMediaType") || name.starts_with("UTType") || name.starts_with("WKWebsiteDataType")
        // AppKit/Foundation string constants: NSRunLoopCommonModes, NSDeviceSize, NSAppearanceNameAqua, ...
        // (NS functions such as NSTemporaryDirectory or NSInsetRect must be implemented, not land here.)
        || name.starts_with("NS") && name.chars().nth(2).is_some_and(|c| c.is_ascii_uppercase()) && !name.contains("From");
    looks_constant.then(|| crate::objc::foundation::string_constant(name))
}

/// Strips Darwin symbol variant suffixes ($UNIX2003, $INODE64, ...): the shims implement
/// only the modern variant of each function.
fn base_name(symbol: &str) -> &str {
    const SUFFIXES: [&str; 5] = ["$UNIX2003", "$INODE64", "$DARWIN_EXTSN", "$NOCANCEL", "$1050"];
    let mut s = symbol;
    while let Some(stripped) = SUFFIXES.iter().find_map(|suf| s.strip_suffix(suf)) {
        s = stripped;
    }
    s
}

/// zlib has the same interface and structures on both systems, so the host's own serves.
fn zlib(symbol: &str) -> Option<usize> {
    static LIB: OnceLock<usize> = OnceLock::new();
    let lib = *LIB.get_or_init(|| unsafe { libc::dlopen(c"libz.so.1".as_ptr(), libc::RTLD_NOW) } as usize);
    let name = std::ffi::CString::new(symbol.strip_prefix('_')?).ok()?;
    let found = if lib == 0 { std::ptr::null_mut() } else { unsafe { libc::dlsym(lib as *mut _, name.as_ptr()) } };
    (!found.is_null()).then_some(found as usize)
}
/// Host address for `symbol` imported from guest library `library`.
pub fn lookup(library: &str, symbol: &str) -> Option<usize> {
    let symbol = base_name(symbol);
    #[cfg(feature = "dev")]
    if symbol == "_fwrite" && std::env::var_os("STARLIGHT_DEBUG_CRASH").is_some() {
        return Some(crate::fault::watched_fwrite as *const () as usize);
    }
    static TABLE: OnceLock<HashMap<&'static str, usize>> = OnceLock::new();
    if let Some(&a) = TABLE.get_or_init(build).get(symbol) {
        return Some(a);
    }
    if symbol.starts_with("_OBJC_CLASS_$_") || symbol.starts_with("_OBJC_METACLASS_$_") {
        return crate::objc::class_symbol(symbol);
    }
    if library == "OpenGL" {
        return crate::appkit::gl::gl_symbol(symbol);
    }
    if library == "libz.1.dylib" {
        return zlib(symbol);
    }
    if library != "libSystem.B.dylib" {
        return None;
    }
    if let Some((_, host)) = RENAMED.iter().find(|(guest, _)| *guest == symbol) {
        return host_symbol(host);
    }
    let name = symbol.strip_prefix('_')?;
    PASSTHROUGH.contains(&name).then(|| host_symbol(name)).flatten()
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errno_and_passthrough() {
        assert_eq!(to_mac(11), 35);
        assert_eq!(to_mac(110), 60); // ETIMEDOUT
        assert_eq!(to_mac(111), 61); // ECONNREFUSED
        assert_eq!(to_mac(88), 38); // ENOTSOCK
        assert_eq!(to_mac(2), 2);
        assert!(lookup("libSystem.B.dylib", "_strlen").is_some());
        assert!(lookup("libSystem.B.dylib", "_sqrt").is_none(), "not on the allowlist");
        assert!(lookup("libSystem.B.dylib", "_malloc_size").is_some());
        assert_eq!(base_name("_opendir$INODE64$UNIX2003"), "_opendir");
        assert!(lookup("libSystem.B.dylib", "_fopen$DARWIN_EXTSN").is_some());
        assert_eq!(fpclassifyd(f64::NAN), 1);
    }
}
