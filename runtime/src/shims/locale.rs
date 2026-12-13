//! ctype and xlocale with Darwin ABIs. Darwin `locale_t` values are glibc `locale_t`s, except
//! NULL, which on Darwin means the C locale (libc++ passes it as its C locale). `*_l`
//! functions run their plain glibc counterpart under `uselocale`.

use std::arch::naked_asm;
use std::ffi::{c_char, c_int, c_void};
use std::sync::OnceLock;

type Locale = *mut c_void;

// ---- _DefaultRuneLocale ------------------------------------------------------------------

/// Darwin's _RuneLocale; only the first 256 entries of each table are consulted inline.
#[repr(C)]
pub struct RuneLocale {
    magic: [u8; 8],
    encoding: [u8; 32],
    sgetrune: usize,
    sputrune: usize,
    invalid_rune: i32,
    pub runetype: [u32; 256],
    maplower: [i32; 256],
    mapupper: [i32; 256],
    ext: [[usize; 2]; 3],
    variable: usize,
    variable_len: i32,
    ncharclasses: i32,
    charclasses: usize,
}

const A: u32 = 0x100; // alpha
const C: u32 = 0x200; // control
const D: u32 = 0x400; // digit
const G: u32 = 0x800; // graph
const L: u32 = 0x1000; // lower
const P: u32 = 0x2000; // punct
const S: u32 = 0x4000; // space
const U: u32 = 0x8000; // upper
const X: u32 = 0x10000; // hex digit
const B: u32 = 0x20000; // blank
const R: u32 = 0x40000; // print
const SW1: u32 = 0x4000_0000; // display width 1

/// The C locale's classification of byte `c`, with the hex digit value in the low byte.
const fn runetype(c: u8) -> u32 {
    let mut t = 0;
    if c < 0x20 || c == 0x7f {
        t |= C;
    }
    if c == b' ' || c == b'\t' {
        t |= B;
    }
    if matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') {
        t |= S;
    }
    if c >= 0x20 && c < 0x7f {
        t |= R | SW1;
    }
    if c > 0x20 && c < 0x7f {
        t |= G;
        if !c.is_ascii_alphanumeric() {
            t |= P;
        }
    }
    if c.is_ascii_uppercase() {
        t |= U | A;
    }
    if c.is_ascii_lowercase() {
        t |= L | A;
    }
    if c.is_ascii_digit() {
        t |= D | X | (c - b'0') as u32;
    }
    if matches!(c, b'a'..=b'f') {
        t |= X | (c - b'a' + 10) as u32;
    }
    if matches!(c, b'A'..=b'F') {
        t |= X | (c - b'A' + 10) as u32;
    }
    t
}

pub static DEFAULT_RUNE_LOCALE: RuneLocale = {
    let mut r = RuneLocale {
        magic: *b"RuneMagA",
        encoding: [0; 32],
        sgetrune: 0,
        sputrune: 0,
        invalid_rune: 0xFFFD,
        runetype: [0; 256],
        maplower: [0; 256],
        mapupper: [0; 256],
        ext: [[0; 2]; 3],
        variable: 0,
        variable_len: 0,
        ncharclasses: 0,
        charclasses: 0,
    };
    r.encoding[0] = b'N';
    r.encoding[1] = b'O';
    r.encoding[2] = b'N';
    r.encoding[3] = b'E';
    let mut i = 0;
    while i < 256 {
        let c = i as u8;
        r.runetype[i] = runetype(c);
        r.maplower[i] = c.to_ascii_lowercase() as i32;
        r.mapupper[i] = c.to_ascii_uppercase() as i32;
        i += 1;
    }
    r
};

extern "C" fn maskrune(c: c_int, mask: u32) -> u32 {
    if (0..256).contains(&c) { DEFAULT_RUNE_LOCALE.runetype[c as usize] & mask } else { 0 }
}
extern "C" fn maskrune_l(c: c_int, mask: u32, _l: Locale) -> u32 {
    maskrune(c, mask)
}
extern "C" fn tolower(c: c_int) -> c_int {
    if (0..256).contains(&c) { DEFAULT_RUNE_LOCALE.maplower[c as usize] } else { c }
}
extern "C" fn toupper(c: c_int) -> c_int {
    if (0..256).contains(&c) { DEFAULT_RUNE_LOCALE.mapupper[c as usize] } else { c }
}
extern "C" fn tolower_l(c: c_int, _l: Locale) -> c_int {
    tolower(c)
}
extern "C" fn toupper_l(c: c_int, _l: Locale) -> c_int {
    toupper(c)
}

// ---- locales ------------------------------------------------------------------------------

fn c_locale() -> Locale {
    static C_LOCALE: OnceLock<usize> = OnceLock::new();
    *C_LOCALE.get_or_init(|| unsafe { libc::newlocale(libc::LC_ALL_MASK, c"C".as_ptr(), std::ptr::null_mut()) as usize }) as Locale
}

fn host(l: Locale) -> libc::locale_t {
    (if l.is_null() { c_locale() } else { l }) as libc::locale_t
}

/// Darwin LC_* categories: ALL 0, COLLATE 1, CTYPE 2, MONETARY 3, NUMERIC 4, TIME 5, MESSAGES 6.
fn category(c: c_int) -> c_int {
    use libc::*;
    [LC_ALL, LC_COLLATE, LC_CTYPE, LC_MONETARY, LC_NUMERIC, LC_TIME, LC_MESSAGES].get(c as usize).copied().unwrap_or(-1)
}

/// Darwin LC_*_MASK bits: COLLATE 1, CTYPE 2, MESSAGES 4, MONETARY 8, NUMERIC 16, TIME 32.
fn mask(m: c_int) -> c_int {
    use libc::*;
    let bits = [LC_COLLATE_MASK, LC_CTYPE_MASK, LC_MESSAGES_MASK, LC_MONETARY_MASK, LC_NUMERIC_MASK, LC_TIME_MASK];
    bits.iter().enumerate().filter(|(i, _)| m & (1 << i) != 0).fold(0, |acc, (_, b)| acc | b)
}

extern "C" fn setlocale(cat: c_int, name: *const c_char) -> *mut c_char {
    unsafe { libc::setlocale(category(cat), name) }
}
extern "C" fn newlocale(m: c_int, name: *const c_char, base: Locale) -> Locale {
    let base = if base.is_null() { std::ptr::null_mut() } else { base as libc::locale_t };
    let l = unsafe { libc::newlocale(mask(m), name, base) };
    if l.is_null() {
        super::fix_errno();
    }
    l as Locale
}
extern "C" fn freelocale(l: Locale) -> c_int {
    if !l.is_null() && l != c_locale() {
        unsafe { libc::freelocale(l as libc::locale_t) };
    }
    0
}

/// Runs `f` with the calling thread's locale switched to `l`.
fn with<T>(l: Locale, f: impl FnOnce() -> T) -> T {
    let old = unsafe { libc::uselocale(host(l)) };
    let r = f();
    unsafe { libc::uselocale(old) };
    r
}

unsafe extern "C" {
    fn localeconv() -> *mut c_void;
    fn nl_langinfo(item: libc::nl_item) -> *mut c_char;
    fn strcoll(a: *const c_char, b: *const c_char) -> c_int;
    fn strxfrm(d: *mut c_char, s: *const c_char, n: usize) -> usize;
    fn wcscoll(a: *const libc::wchar_t, b: *const libc::wchar_t) -> c_int;
    fn wcsxfrm(d: *mut libc::wchar_t, s: *const libc::wchar_t, n: usize) -> usize;
    fn strtod(s: *const c_char, end: *mut *mut c_char) -> f64;
    fn strtof(s: *const c_char, end: *mut *mut c_char) -> f32;
    fn strtold();
    fn strftime(s: *mut c_char, n: usize, f: *const c_char, tm: *const c_void) -> usize;
    fn btowc(c: c_int) -> u32;
    fn wctob(c: u32) -> c_int;
    fn wcrtomb(s: *mut c_char, wc: libc::wchar_t, ps: *mut c_void) -> usize;
    fn mbrtowc(pwc: *mut libc::wchar_t, s: *const c_char, n: usize, ps: *mut c_void) -> usize;
    fn mbtowc(pwc: *mut libc::wchar_t, s: *const c_char, n: usize) -> c_int;
    fn mbrlen(s: *const c_char, n: usize, ps: *mut c_void) -> usize;
    fn mbsrtowcs(d: *mut libc::wchar_t, s: *mut *const c_char, n: usize, ps: *mut c_void) -> usize;
    fn mbsnrtowcs(d: *mut libc::wchar_t, s: *mut *const c_char, nms: usize, n: usize, ps: *mut c_void) -> usize;
    fn wcsnrtombs(d: *mut c_char, s: *mut *const libc::wchar_t, nwc: usize, n: usize, ps: *mut c_void) -> usize;
    fn __ctype_get_mb_cur_max() -> usize;
    fn vsnprintf(s: *mut c_char, n: usize, f: *const c_char, ap: *mut c_void) -> c_int;
    fn vasprintf(s: *mut *mut c_char, f: *const c_char, ap: *mut c_void) -> c_int;
    fn vsscanf(s: *const c_char, f: *const c_char, ap: *mut c_void) -> c_int;
}

/// `name(args.., locale)` -> `host(args..)` under `uselocale(locale)`.
macro_rules! with_locale {
    ($($name:ident => $host:ident($($a:ident: $t:ty),*) -> $r:ty;)*) => {$(
        extern "C" fn $name($($a: $t,)* l: Locale) -> $r {
            with(l, || unsafe { $host($($a),*) })
        }
    )*};
}

with_locale! {
    localeconv_l => localeconv() -> *mut c_void;
    strcoll_l => strcoll(a: *const c_char, b: *const c_char) -> c_int;
    strxfrm_l => strxfrm(d: *mut c_char, s: *const c_char, n: usize) -> usize;
    wcscoll_l => wcscoll(a: *const libc::wchar_t, b: *const libc::wchar_t) -> c_int;
    wcsxfrm_l => wcsxfrm(d: *mut libc::wchar_t, s: *const libc::wchar_t, n: usize) -> usize;
    strtod_l => strtod(s: *const c_char, end: *mut *mut c_char) -> f64;
    strtof_l => strtof(s: *const c_char, end: *mut *mut c_char) -> f32;
    strftime_l => strftime(s: *mut c_char, n: usize, f: *const c_char, tm: *const c_void) -> usize;
    btowc_l => btowc(c: c_int) -> u32;
    wctob_l => wctob(c: u32) -> c_int;
    wcrtomb_l => wcrtomb(s: *mut c_char, wc: libc::wchar_t, ps: *mut c_void) -> usize;
    mbrtowc_l => mbrtowc(pwc: *mut libc::wchar_t, s: *const c_char, n: usize, ps: *mut c_void) -> usize;
    mbtowc_l => mbtowc(pwc: *mut libc::wchar_t, s: *const c_char, n: usize) -> c_int;
    mbrlen_l => mbrlen(s: *const c_char, n: usize, ps: *mut c_void) -> usize;
    mbsrtowcs_l => mbsrtowcs(d: *mut libc::wchar_t, s: *mut *const c_char, n: usize, ps: *mut c_void) -> usize;
    mbsnrtowcs_l => mbsnrtowcs(d: *mut libc::wchar_t, s: *mut *const c_char, nms: usize, n: usize, ps: *mut c_void) -> usize;
    wcsnrtombs_l => wcsnrtombs(d: *mut c_char, s: *mut *const libc::wchar_t, nwc: usize, n: usize, ps: *mut c_void) -> usize;
    mb_cur_max_l => __ctype_get_mb_cur_max() -> usize;
}

/// Darwin nl_item numbering -> glibc's.
fn nl_item(item: c_int) -> Option<libc::nl_item> {
    use libc::*;
    Some(match item {
        0 => CODESET,
        1 => D_T_FMT,
        2 => D_FMT,
        3 => T_FMT,
        4 => T_FMT_AMPM,
        5 => AM_STR,
        6 => PM_STR,
        7..=13 => DAY_1 + (item - 7),
        14..=20 => ABDAY_1 + (item - 14),
        21..=32 => MON_1 + (item - 21),
        33..=44 => ABMON_1 + (item - 33),
        45 => ERA,
        46 => ERA_D_FMT,
        47 => ERA_D_T_FMT,
        48 => ERA_T_FMT,
        49 => ALT_DIGITS,
        50 => RADIXCHAR,
        51 => THOUSEP,
        52 => YESEXPR,
        53 => NOEXPR,
        56 => CRNCYSTR,
        _ => return None,
    })
}
extern "C" fn nl_langinfo_l(item: c_int, l: Locale) -> *mut c_char {
    match nl_item(item) {
        Some(i) => with(l, || unsafe { nl_langinfo(i) }),
        None => c"".as_ptr() as *mut c_char,
    }
}

/// long double comes back in x87 st0, which Rust cannot name: tail-jump to strtold and
/// leave st0 untouched. The locale is ignored (libc++ only parses in the C locale).
#[unsafe(naked)]
extern "C" fn strtold_l() {
    naked_asm!("jmp {f}", f = sym strtold)
}

// ---- variadic *_l: an asm trampoline builds a va_list, then the v* function runs ----------

extern "C" fn vsnprintf_l(s: *mut c_char, n: usize, l: Locale, f: *const c_char, ap: *mut c_void) -> c_int {
    with(l, || unsafe { vsnprintf(s, n, f, ap) })
}
extern "C" fn vasprintf_l(s: *mut *mut c_char, l: Locale, f: *const c_char, ap: *mut c_void) -> c_int {
    with(l, || unsafe { vasprintf(s, f, ap) })
}
extern "C" fn vsscanf_l(s: *const c_char, l: Locale, f: *const c_char, ap: *mut c_void) -> c_int {
    with(l, || unsafe { vsscanf(s, f, ap) })
}

variadic!(snprintf_l, "4", "r8", vsnprintf_l);
variadic!(asprintf_l, "3", "rcx", vasprintf_l);
variadic!(sscanf_l, "3", "rcx", vsscanf_l);

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    let mut t = table! {
        "___maskrune" => maskrune,
        "___maskrune_l" => maskrune_l,
        "___tolower" => tolower,
        "___toupper" => toupper,
        "____tolower_l" => tolower_l,
        "____toupper_l" => toupper_l,
        "_setlocale" => setlocale,
        "_newlocale" => newlocale,
        "_freelocale" => freelocale,
        "_localeconv_l" => localeconv_l,
        "_nl_langinfo_l" => nl_langinfo_l,
        "_strcoll_l" => strcoll_l,
        "_strxfrm_l" => strxfrm_l,
        "_wcscoll_l" => wcscoll_l,
        "_wcsxfrm_l" => wcsxfrm_l,
        "_strtod_l" => strtod_l,
        "_strtof_l" => strtof_l,
        "_strtold_l" => strtold_l,
        "_strftime_l" => strftime_l,
        "_btowc_l" => btowc_l,
        "_wctob_l" => wctob_l,
        "_wcrtomb_l" => wcrtomb_l,
        "_mbrtowc_l" => mbrtowc_l,
        "_mbtowc_l" => mbtowc_l,
        "_mbrlen_l" => mbrlen_l,
        "_mbsrtowcs_l" => mbsrtowcs_l,
        "_mbsnrtowcs_l" => mbsnrtowcs_l,
        "_wcsnrtombs_l" => wcsnrtombs_l,
        "____mb_cur_max_l" => mb_cur_max_l,
        "_snprintf_l" => snprintf_l,
        "_asprintf_l" => asprintf_l,
        "_sscanf_l" => sscanf_l,
    };
    t.push(("__DefaultRuneLocale", &DEFAULT_RUNE_LOCALE as *const RuneLocale as usize));
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runes_and_variadic() {
        assert_eq!(std::mem::offset_of!(RuneLocale, runetype), 60, "Darwin _RuneLocale layout");
        assert_eq!(std::mem::size_of::<RuneLocale>(), 3208);
        assert_eq!(maskrune(b'f' as c_int, X | 0xFF), X | 15);
        assert_eq!(maskrune(b' ' as c_int, S | B), S | B);
        assert_eq!(tolower(b'Q' as c_int), b'q' as c_int);
        assert_eq!(mask(2 | 16), libc::LC_CTYPE_MASK | libc::LC_NUMERIC_MASK);

        // snprintf_l through the trampoline, with an integer, a double and a NULL (C) locale.
        let f: extern "C" fn(*mut c_char, usize, Locale, *const c_char, ...) -> c_int =
            unsafe { std::mem::transmute(snprintf_l as *const ()) };
        let mut buf = [0 as c_char; 64];
        let n = f(buf.as_mut_ptr(), 64, std::ptr::null_mut(), c"%d %.2f %s".as_ptr(), 42, 1.5f64, c"ok".as_ptr());
        let s = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap();
        assert_eq!((n, s), (10, "42 1.50 ok"));
    }
}
