//! The parts of Microsoft's C++ library (MSVCP140) that `libxess.dll` calls.

//! Layouts and behaviour follow its published source (github.com/microsoft/STL). Text streams cover what the library
//! uses: building strings from text and numbers in the "C" locale.

use super::shims::{Recursive, counter, counter_frequency, now, one, schedule, thread_id, zero};
use super::{bail, wait, wake};
use std::ffi::{CStr, c_char, c_int};
use std::sync::atomic::{AtomicU32, Ordering::*};
use std::time::Duration;

/// Imported objects rather than functions.
pub fn is_data(name: &str) -> bool {
    name.contains("@@2V0locale@2@A") || name.starts_with("?cerr@")
}

// ---- mutexes and condition variables (std::mutex, std::condition_variable) --------------------

extern "win64" fn mutex_init(m: *mut [usize; 10], kind: c_int) {
    unsafe {
        *m = [0; 10];
        (*m)[0] = kind as usize;
    }
}
extern "win64" fn mutex_lock(m: &Recursive) -> c_int {
    m.lock();
    0
}
extern "win64" fn mutex_unlock(m: &Recursive) -> c_int {
    m.unlock();
    0
}
extern "win64" fn mutex_mine(m: &Recursive) -> c_int {
    m.mine() as c_int
}

/// 72 zeroed bytes; ours is a counter of wake-ups.
#[repr(C)]
struct Condition {
    _head: usize,
    wakes: AtomicU32,
}
extern "win64" fn condition_init(c: *mut [usize; 9]) {
    unsafe { *c = [0; 9] };
}
fn condition_sleep(c: &Condition, m: &Recursive, timeout: Option<Duration>) {
    let seen = c.wakes.load(Acquire);
    m.unlock();
    wait(c.wakes.as_ptr(), seen, timeout);
    m.lock();
}
extern "win64" fn condition_wait(c: &Condition, m: &Recursive) -> c_int {
    condition_sleep(c, m, None); // may return early, which callers must expect
    0
}
extern "win64" fn condition_timed_wait(c: &Condition, m: &Recursive, until: &[i64; 2]) -> c_int {
    // {seconds, nanoseconds} since 1970.
    let left = until[0] * 10_000_000 + (until[1] & 0xffff_ffff) / 100 - now();
    if left <= 0 {
        return 2; // timed out
    }
    condition_sleep(c, m, Some(Duration::from_nanos(left as u64 * 100)));
    0
}
extern "win64" fn condition_broadcast(c: &Condition) -> c_int {
    c.wakes.fetch_add(1, AcqRel);
    wake(c.wakes.as_ptr());
    0
}

// ---- errors ----------------------------------------------------------------------------------

extern "win64" fn throw_text(text: *const c_char) {
    let mut b = [0u8; 120];
    let t = unsafe { CStr::from_ptr(text) }.to_bytes();
    let n = t.len().min(b.len());
    b[..n].copy_from_slice(&t[..n]);
    bail(std::str::from_utf8(&b[..n]).unwrap_or("it threw a C++ exception"));
}
extern "win64" fn throw_other() {
    bail("it threw a C++ exception");
}

/// std::exception_ptr: two words, always empty here (nothing is ever caught).
extern "win64" fn no_exception(p: *mut [usize; 2]) {
    unsafe { *p = [0; 2] };
}

// ---- streams ---------------------------------------------------------------------------------

/// std::ios_base and basic_ios<char>.
#[repr(C)]
struct Ios {
    vtable: usize,
    standard: usize,
    state: u32,
    exceptions: u32,
    flags: u32,
    precision: i64,
    width: i64,
    array: usize,
    calls: usize,
    locale: usize,
    buffer: *mut Buffer,
    tie: usize,
    fill: u8,
}
const BAD: u32 = 4;
const UNIT_BUFFER: u32 = 2;
const UPPERCASE: u32 = 4;
const SHOW_BASE: u32 = 8;
const LEFT: u32 = 0x40;
const INTERNAL: u32 = 0x100;
const OCT: u32 = 0x400;
const HEX: u32 = 0x800;
const SCIENTIFIC: u32 = 0x1000;
const FIXED: u32 = 0x2000;
const SKIP_SPACE_DEC: u32 = 1 | 0x200;

/// basic_streambuf<char>: its own six positions, and pointers to the ones in use (a file's may live elsewhere).
#[repr(C)]
struct Buffer {
    vtable: *const usize,
    get_first: *mut u8,
    put_first: *mut u8,
    at_get_first: *mut *mut u8,
    at_put_first: *mut *mut u8,
    get_next: *mut u8,
    put_next: *mut u8,
    at_get_next: *mut *mut u8,
    at_put_next: *mut *mut u8,
    get_count: i32,
    put_count: i32,
    at_get_count: *mut i32,
    at_put_count: *mut i32,
    locale: usize,
}
/// Slots of its virtual functions.
const OVERFLOW: usize = 3;
const UNDERFLOW: usize = 6;
const XSPUTN: usize = 9;
const SYNC: usize = 13;

impl Buffer {
    fn method(&self, slot: usize) -> usize {
        unsafe { *self.vtable.add(slot) }
    }
    fn put(&mut self, c: u8) -> bool {
        unsafe {
            if !(*self.at_put_next).is_null() && *self.at_put_count > 0 {
                *pninc(self) = c;
                return true;
            }
            let f: extern "win64" fn(&mut Buffer, c_int) -> c_int = std::mem::transmute(self.method(OVERFLOW));
            f(self, c as c_int) != -1
        }
    }
}
extern "win64" fn buffer_reset(b: &mut Buffer) {
    b.at_get_first = &mut b.get_first;
    b.at_put_first = &mut b.put_first;
    b.at_get_next = &mut b.get_next;
    b.at_put_next = &mut b.put_next;
    b.at_get_count = &mut b.get_count;
    b.at_put_count = &mut b.put_count;
    let none = std::ptr::null_mut();
    (b.get_first, b.put_first, b.get_next, b.put_next) = (none, none, none, none);
    (b.get_count, b.put_count) = (0, 0);
}
extern "win64" fn buffer_new(b: *mut Buffer) -> *mut Buffer {
    unsafe {
        std::ptr::write_bytes(b, 0, 1);
        (*b).locale = LOCALE.as_ptr() as usize;
        buffer_reset(&mut *b);
    }
    b
}
/// Stands for the "C" locale; nothing looks inside.
static LOCALE: [AtomicU32; 8] = [const { AtomicU32::new(0) }; 8];
extern "win64" fn eback(b: &Buffer) -> *mut u8 {
    unsafe { *b.at_get_first }
}
extern "win64" fn gptr(b: &Buffer) -> *mut u8 {
    unsafe { *b.at_get_next }
}
extern "win64" fn egptr(b: &Buffer) -> *mut u8 {
    unsafe { (*b.at_get_next).offset(*b.at_get_count as isize) }
}
extern "win64" fn pbase(b: &Buffer) -> *mut u8 {
    unsafe { *b.at_put_first }
}
extern "win64" fn pptr(b: &Buffer) -> *mut u8 {
    unsafe { *b.at_put_next }
}
extern "win64" fn pninc(b: &Buffer) -> *mut u8 {
    unsafe {
        *b.at_put_count -= 1;
        let p = *b.at_put_next;
        *b.at_put_next = p.add(1);
        p
    }
}
extern "win64" fn sputc(b: &mut Buffer, c: u8) -> c_int {
    if b.put(c) { c as c_int } else { -1 }
}
extern "win64" fn sputn(b: &mut Buffer, p: *const u8, n: i64) -> i64 {
    let f: extern "win64" fn(&mut Buffer, *const u8, i64) -> i64 = unsafe { std::mem::transmute(b.method(XSPUTN)) };
    f(b, p, n)
}
extern "win64" fn xsputn(b: &mut Buffer, p: *const u8, n: i64) -> i64 {
    (0..n).take_while(|&i| b.put(unsafe { *p.add(i as usize) })).count() as i64
}
extern "win64" fn uflow(b: &mut Buffer) -> c_int {
    unsafe {
        let f: extern "win64" fn(&mut Buffer) -> c_int = std::mem::transmute(b.method(UNDERFLOW));
        if f(b) == -1 {
            return -1;
        }
        *b.at_get_count -= 1;
        let p = *b.at_get_next;
        *b.at_get_next = p.add(1);
        *p as c_int
    }
}
extern "win64" fn xsgetn(b: &mut Buffer, out: *mut u8, n: i64) -> i64 {
    let mut got = 0;
    while got < n {
        let c = unsafe {
            if !gptr(b).is_null() && *b.at_get_count > 0 {
                *b.at_get_count -= 1;
                let p = gptr(b);
                *b.at_get_next = p.add(1);
                *p as c_int
            } else {
                uflow(b)
            }
        };
        if c == -1 {
            break;
        }
        unsafe { *out.add(got as usize) = c as u8 };
        got += 1;
    }
    got
}
extern "win64" fn setbuf(b: usize) -> usize {
    b
}

/// The basic_ios of a stream: a virtual base, found through the offset table its first word points at.
fn ios(stream: *const *const i32) -> &'static mut Ios {
    unsafe { &mut *((stream as usize + *(*stream).add(1) as usize) as *mut Ios) }
}
type Stream = *mut *const i32;

/// Offset tables for streams the C++ library itself would complete ({0, distance to basic_ios}).
static OSTREAM_BASES: [i32; 2] = [0, 16];
static ISTREAM_BASES: [i32; 2] = [0, 24];
static IOSTREAM_BASES: [i32; 2] = [0, 32];
static IOSTREAM_OUT_BASES: [i32; 2] = [0, 16];

extern "win64" fn ios_new(i: *mut Ios) -> *mut Ios {
    unsafe { std::ptr::write_bytes(i, 0, 1) };
    i
}
fn ios_init(i: &mut Ios, buffer: *mut Buffer) {
    i.standard = 0;
    i.state = if buffer.is_null() { BAD } else { 0 };
    i.exceptions = 0;
    i.flags = SKIP_SPACE_DEC;
    (i.precision, i.width, i.array, i.calls, i.tie) = (6, 0, 0, 0, 0);
    i.locale = LOCALE.as_ptr() as usize;
    i.buffer = buffer;
    i.fill = b' ';
}
extern "win64" fn set_state(i: &mut Ios, state: u32, _again: bool) {
    i.state |= state;
    if i.state & i.exceptions != 0 {
        throw_other();
    }
}
extern "win64" fn widen(_i: &Ios, c: u8) -> u8 {
    c
}
/// Constructors take `whole` last: the object is not a base of another, so the virtual base is theirs to build.
extern "win64" fn ostream_new(s: Stream, buffer: *mut Buffer, _standard: bool, whole: c_int) -> Stream {
    if whole != 0 {
        unsafe { *s = OSTREAM_BASES.as_ptr() };
        ios_new(ios(s));
    }
    ios_init(ios(s), buffer);
    s
}
extern "win64" fn istream_new(s: Stream, buffer: *mut Buffer, _standard: bool, whole: c_int) -> Stream {
    if whole != 0 {
        unsafe { *s = ISTREAM_BASES.as_ptr() };
        ios_new(ios(s));
    }
    unsafe { *s.add(1) = std::ptr::null() }; // characters read
    ios_init(ios(s), buffer);
    s
}
extern "win64" fn iostream_new(s: Stream, buffer: *mut Buffer, whole: c_int) -> Stream {
    if whole != 0 {
        unsafe {
            *s = IOSTREAM_BASES.as_ptr();
            *s.add(2) = IOSTREAM_OUT_BASES.as_ptr();
        }
        ios_new(ios(s));
    }
    istream_new(s, buffer, false, 0)
}

extern "win64" fn finish(s: Stream) {
    let i = ios(s);
    if i.state == 0 && i.flags & UNIT_BUFFER != 0 {
        flush(s);
    }
}
extern "win64" fn flush(s: Stream) -> Stream {
    let i = ios(s);
    if i.state == 0 && !i.buffer.is_null() {
        let b = unsafe { &mut *i.buffer };
        let f: extern "win64" fn(&mut Buffer) -> c_int = unsafe { std::mem::transmute(b.method(SYNC)) };
        if f(b) == -1 {
            i.state |= BAD;
        }
    }
    s
}
fn write_all(s: Stream, text: &[u8]) -> Stream {
    let i = ios(s);
    if i.state == 0 && !text.iter().all(|&c| unsafe { (*i.buffer).put(c) }) {
        i.state |= BAD;
    }
    finish(s);
    s
}
extern "win64" fn put_char(s: Stream, c: u8) -> Stream {
    write_all(s, &[c])
}
extern "win64" fn write(s: Stream, p: *const u8, n: i64) -> Stream {
    if n <= 0 { s } else { write_all(s, unsafe { std::slice::from_raw_parts(p, n as usize) }) }
}
/// A formatted number, padded to the stream's width (which applies once). `lead`: sign or base prefix length.
fn number(s: Stream, text: String, lead: usize) -> Stream {
    let i = ios(s);
    let pad = vec![i.fill; (std::mem::take(&mut i.width).max(0) as usize).saturating_sub(text.len())];
    let at = if i.flags & LEFT != 0 { text.len() } else if i.flags & INTERNAL != 0 { lead } else { 0 };
    let (a, b) = text.as_bytes().split_at(at);
    write_all(s, &[a, &pad, b].concat())
}
fn unsigned_text(flags: u32, v: u64) -> (String, usize) {
    let base = if flags & SHOW_BASE != 0 && v != 0 { 2 } else { 0 };
    match (flags & HEX != 0, flags & OCT != 0, flags & UPPERCASE != 0) {
        (true, _, true) => (format!("{}{v:X}", &"0X"[..base]), base),
        (true, _, false) => (format!("{}{v:x}", &"0x"[..base]), base),
        (_, true, _) => (format!("{}{v:o}", &"0"[..base / 2]), 0),
        _ => (v.to_string(), 0),
    }
}
fn signed(s: Stream, v: i64, bits: u64) -> Stream {
    let flags = ios(s).flags;
    let (text, lead) = if flags & (HEX | OCT) != 0 { unsigned_text(flags, v as u64 & bits) } else { (v.to_string(), (v < 0) as usize) };
    number(s, text, lead)
}
extern "win64" fn put_i32(s: Stream, v: i32) -> Stream {
    signed(s, v as i64, u32::MAX as u64)
}
extern "win64" fn put_i64(s: Stream, v: i64) -> Stream {
    signed(s, v, u64::MAX)
}
extern "win64" fn put_u32(s: Stream, v: u32) -> Stream {
    put_u64(s, v as u64)
}
extern "win64" fn put_u64(s: Stream, v: u64) -> Stream {
    let (text, lead) = unsigned_text(ios(s).flags, v);
    number(s, text, lead)
}
extern "win64" fn put_f32(s: Stream, v: f32) -> Stream {
    let i = ios(s);
    let kind = match i.flags & (FIXED | SCIENTIFIC) { FIXED => c"%.*f", SCIENTIFIC => c"%.*e", _ => c"%.*g" };
    let mut b = [0u8; 400];
    let n = unsafe { libc::snprintf(b.as_mut_ptr().cast(), b.len(), kind.as_ptr(), i.precision.clamp(0, 300) as c_int, v as f64) };
    number(s, String::from_utf8_lossy(&b[..n.max(0) as usize]).into_owned(), (v < 0.0) as usize)
}
/// `stream << manipulator`, for ones taking the ios_base (std::hex) and the stream (std::endl).
extern "win64" fn manipulate_ios(s: Stream, f: extern "win64" fn(*mut Ios) -> *mut Ios) -> Stream {
    f(ios(s));
    s
}
extern "win64" fn manipulate(s: Stream, f: extern "win64" fn(Stream) -> Stream) -> Stream {
    f(s)
}
extern "win64" fn set_precision(i: &mut Ios, n: i64) {
    i.precision = n;
}
extern "win64" fn precision_manipulator(out: *mut [usize; 2], n: i64) -> *mut [usize; 2] {
    unsafe { *out = [set_precision as *const () as usize, n as usize] };
    out
}
/// task_continuation_context: {null, false}.
extern "win64" fn two_zeros(p: *mut [usize; 2]) -> *mut [usize; 2] {
    unsafe { *p = [0; 2] };
    p
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    table! {
        "_Mtx_init_in_situ" => mutex_init, "_Mtx_destroy_in_situ" => zero, "_Mtx_lock" => mutex_lock,
        "_Mtx_unlock" => mutex_unlock, "_Mtx_current_owns" => mutex_mine,
        "_Cnd_init_in_situ" => condition_init, "_Cnd_destroy_in_situ" => zero, "_Cnd_wait" => condition_wait,
        "_Cnd_timedwait" => condition_timed_wait, "_Cnd_broadcast" => condition_broadcast,
        "_Cnd_register_at_thread_exit" => zero, "_Cnd_unregister_at_thread_exit" => zero,
        "_Xtime_get_ticks" => now, "_Query_perf_counter" => counter, "_Query_perf_frequency" => counter_frequency,
        "?_Schedule_chore@details@Concurrency@@YAHPEAU_Threadpool_chore@12@@Z" => schedule,
        "?_Release_chore@details@Concurrency@@YAXPEAU_Threadpool_chore@12@@Z" => zero,
        "?GetCurrentThreadId@platform@details@Concurrency@@YAJXZ" => thread_id,
        "?uncaught_exception@std@@YA_NXZ" => zero,
        "?_Xlength_error@std@@YAXPEBD@Z" => throw_text, "?_Xout_of_range@std@@YAXPEBD@Z" => throw_text,
        "?_Xbad_alloc@std@@YAXXZ" => throw_other, "?_Xbad_function_call@std@@YAXXZ" => throw_other,
        "?_Throw_C_error@std@@YAXH@Z" => throw_other, "?_Throw_Cpp_error@std@@YAXH@Z" => throw_other,
        "?_Throw_future_error@std@@YAXAEBVerror_code@1@@Z" => throw_other,

        "?__ExceptionPtrCreate@@YAXPEAX@Z" => no_exception, "?__ExceptionPtrCurrentException@@YAXPEAX@Z" => no_exception,
        "?__ExceptionPtrDestroy@@YAXPEAX@Z" => zero, "?__ExceptionPtrCopy@@YAXPEAXPEBX@Z" => no_exception,
        "?__ExceptionPtrAssign@@YAXPEAXPEBX@Z" => no_exception, "?__ExceptionPtrToBool@@YA_NPEBX@Z" => zero,
        "?__ExceptionPtrRethrow@@YAXPEBX@Z" => throw_other,
        "??0task_continuation_context@Concurrency@@AEAA@XZ" => two_zeros,
        "?_Reset@_ContextCallback@details@Concurrency@@AEAAXXZ" => zero, "?_Capture@_ContextCallback@details@Concurrency@@AEAAXXZ" => zero,
        "?_LogScheduleTask@_TaskEventLogger@details@Concurrency@@QEAAX_N@Z" => zero,
        "?_LogCancelTask@_TaskEventLogger@details@Concurrency@@QEAAXXZ" => zero,
        "?_LogTaskCompleted@_TaskEventLogger@details@Concurrency@@QEAAXXZ" => zero,
        "?_LogTaskExecutionCompleted@_TaskEventLogger@details@Concurrency@@QEAAXXZ" => zero,
        "?_LogWorkItemStarted@_TaskEventLogger@details@Concurrency@@QEAAXXZ" => zero,
        "?_LogWorkItemCompleted@_TaskEventLogger@details@Concurrency@@QEAAXXZ" => zero,

        "??0?$basic_streambuf@DU?$char_traits@D@std@@@std@@IEAA@XZ" => buffer_new, "??1?$basic_streambuf@DU?$char_traits@D@std@@@std@@UEAA@XZ" => zero, "?_Init@?$basic_streambuf@DU?$char_traits@D@std@@@std@@IEAAXXZ" => buffer_reset,
        "?eback@?$basic_streambuf@DU?$char_traits@D@std@@@std@@IEBAPEADXZ" => eback, "?gptr@?$basic_streambuf@DU?$char_traits@D@std@@@std@@IEBAPEADXZ" => gptr, "?egptr@?$basic_streambuf@DU?$char_traits@D@std@@@std@@IEBAPEADXZ" => egptr,
        "?pbase@?$basic_streambuf@DU?$char_traits@D@std@@@std@@IEBAPEADXZ" => pbase, "?pptr@?$basic_streambuf@DU?$char_traits@D@std@@@std@@IEBAPEADXZ" => pptr, "?_Pninc@?$basic_streambuf@DU?$char_traits@D@std@@@std@@IEAAPEADXZ" => pninc,
        "?sputc@?$basic_streambuf@DU?$char_traits@D@std@@@std@@QEAAHD@Z" => sputc, "?sputn@?$basic_streambuf@DU?$char_traits@D@std@@@std@@QEAA_JPEBD_J@Z" => sputn,
        "?_Lock@?$basic_streambuf@DU?$char_traits@D@std@@@std@@UEAAXXZ" => zero, "?_Unlock@?$basic_streambuf@DU?$char_traits@D@std@@@std@@UEAAXXZ" => zero, "?imbue@?$basic_streambuf@DU?$char_traits@D@std@@@std@@MEAAXAEBVlocale@2@@Z" => zero,
        "?setbuf@?$basic_streambuf@DU?$char_traits@D@std@@@std@@MEAAPEAV12@PEAD_J@Z" => setbuf, "?showmanyc@?$basic_streambuf@DU?$char_traits@D@std@@@std@@MEAA_JXZ" => zero, "?sync@?$basic_streambuf@DU?$char_traits@D@std@@@std@@MEAAHXZ" => zero,
        "?uflow@?$basic_streambuf@DU?$char_traits@D@std@@@std@@MEAAHXZ" => uflow, "?xsgetn@?$basic_streambuf@DU?$char_traits@D@std@@@std@@MEAA_JPEAD_J@Z" => xsgetn, "?xsputn@?$basic_streambuf@DU?$char_traits@D@std@@@std@@MEAA_JPEBD_J@Z" => xsputn,
        "??0?$basic_ios@DU?$char_traits@D@std@@@std@@IEAA@XZ" => ios_new, "??1?$basic_ios@DU?$char_traits@D@std@@@std@@UEAA@XZ" => zero, "?setstate@?$basic_ios@DU?$char_traits@D@std@@@std@@QEAAXH_N@Z" => set_state, "?widen@?$basic_ios@DU?$char_traits@D@std@@@std@@QEBADD@Z" => widen,
        "??0?$basic_ostream@DU?$char_traits@D@std@@@std@@QEAA@PEAV?$basic_streambuf@DU?$char_traits@D@std@@@1@_N@Z" => ostream_new, "??1?$basic_ostream@DU?$char_traits@D@std@@@std@@UEAA@XZ" => zero,
        "??0?$basic_istream@DU?$char_traits@D@std@@@std@@QEAA@PEAV?$basic_streambuf@DU?$char_traits@D@std@@@1@_N@Z" => istream_new, "??1?$basic_istream@DU?$char_traits@D@std@@@std@@UEAA@XZ" => zero,
        "??0?$basic_iostream@DU?$char_traits@D@std@@@std@@QEAA@PEAV?$basic_streambuf@DU?$char_traits@D@std@@@1@@Z" => iostream_new, "??1?$basic_iostream@DU?$char_traits@D@std@@@std@@UEAA@XZ" => zero,
        "?_Osfx@?$basic_ostream@DU?$char_traits@D@std@@@std@@QEAAXXZ" => finish, "?flush@?$basic_ostream@DU?$char_traits@D@std@@@std@@QEAAAEAV12@XZ" => flush, "?put@?$basic_ostream@DU?$char_traits@D@std@@@std@@QEAAAEAV12@D@Z" => put_char,
        "?write@?$basic_ostream@DU?$char_traits@D@std@@@std@@QEAAAEAV12@PEBD_J@Z" => write, "??6?$basic_ostream@DU?$char_traits@D@std@@@std@@QEAAAEAV01@H@Z" => put_i32, "??6?$basic_ostream@DU?$char_traits@D@std@@@std@@QEAAAEAV01@I@Z" => put_u32,
        "??6?$basic_ostream@DU?$char_traits@D@std@@@std@@QEAAAEAV01@K@Z" => put_u32, "??6?$basic_ostream@DU?$char_traits@D@std@@@std@@QEAAAEAV01@_J@Z" => put_i64, "??6?$basic_ostream@DU?$char_traits@D@std@@@std@@QEAAAEAV01@_K@Z" => put_u64,
        "??6?$basic_ostream@DU?$char_traits@D@std@@@std@@QEAAAEAV01@M@Z" => put_f32, "??6?$basic_ostream@DU?$char_traits@D@std@@@std@@QEAAAEAV01@P6AAEAVios_base@1@AEAV21@@Z@Z" => manipulate_ios,
        "??6?$basic_ostream@DU?$char_traits@D@std@@@std@@QEAAAEAV01@P6AAEAV01@AEAV01@@Z@Z" => manipulate, "?setprecision@std@@YA?AU?$_Smanip@_J@1@_J@Z" => precision_manipulator,
        "?_Fiopen@std@@YAPEAU_iobuf@@PEB_WHH@Z" => zero, "?_Fiopen@std@@YAPEAU_iobuf@@PEBDHH@Z" => zero,
        "?always_noconv@codecvt_base@std@@QEBA_NXZ" => one,
    }
}
