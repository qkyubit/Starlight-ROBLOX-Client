//! The Windows functions `libxess.dll` imports: C runtime, kernel32 and friends. It sees a machine without files,
//! registry, device tree or DXGI, so it takes its built-in Vulkan path. Imports missing here get a stub that names them
//! when called and gives up (with `STARLIGHT_DEBUG_XESS=log`: returns 0 instead, to list them all in one run).

use super::{bail, cxx, debug, host_function, spawn, stub, teb, wait, wake};
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

type P = *mut c_void;

/// Names of imports without an implementation, by stub index.
static MISSING: Mutex<Vec<String>> = Mutex::new(Vec::new());
static NAMES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The address an import binds to.
pub fn import(name: &str) -> usize {
    if let Some(f) = find(name) {
        if debug() && !cxx::is_data(name) {
            let mut n = NAMES.lock().unwrap();
            n.push(name.into());
            return stub(n.len() as u32 - 1, f, traced as *const () as usize);
        }
        return f;
    }
    let mut m = MISSING.lock().unwrap();
    m.push(name.into());
    stub(m.len() as u32 - 1, 0, missing_stub as *const () as usize)
}

fn find(name: &str) -> Option<usize> {
    static T: OnceLock<HashMap<&'static str, usize>> = OnceLock::new();
    T.get_or_init(|| symbols().into_iter().chain(cxx::symbols()).collect()).get(name).copied()
}

#[unsafe(naked)]
unsafe extern "C" fn missing_stub() {
    std::arch::naked_asm!("mov ecx, eax", "jmp {f}", f = sym missing)
}
extern "win64" fn missing(index: u32) -> usize {
    static SEEN: Mutex<Vec<u32>> = Mutex::new(Vec::new());
    let name = MISSING.lock().unwrap()[index as usize].clone();
    let mut seen = SEEN.lock().unwrap();
    let first = !seen.contains(&index);
    if first {
        seen.push(index);
    }
    drop(seen);
    if std::env::var("STARLIGHT_DEBUG_XESS").is_ok_and(|v| v == "log") {
        if first {
            eprintln!("starlight-rt: XeSS: unresolved {name}");
        }
        return 0;
    }
    let why = format!("needs {name}, which is not implemented");
    drop(name);
    give_up(why)
}

/// `bail` with a built message, freed first.
fn give_up(why: String) -> ! {
    let mut b = [0u8; 240];
    let n = why.len().min(b.len());
    b[..n].copy_from_slice(&why.as_bytes()[..n]);
    drop(why);
    bail(&String::from_utf8_lossy(&b[..n]))
}

/// Debug: names each import on its first call, then jumps to it with every argument register intact.
#[unsafe(naked)]
unsafe extern "C" fn traced() {
    std::arch::naked_asm!(
        "push rcx", "push rdx", "push r8", "push r9", "push r10",
        "sub rsp, 96",
        "movups [rsp + 32], xmm0", "movups [rsp + 48], xmm1", "movups [rsp + 64], xmm2", "movups [rsp + 80], xmm3",
        "mov ecx, eax",
        "call {f}",
        "movups xmm0, [rsp + 32]", "movups xmm1, [rsp + 48]", "movups xmm2, [rsp + 64]", "movups xmm3, [rsp + 80]",
        "add rsp, 96",
        "pop r10", "pop r9", "pop r8", "pop rdx", "pop rcx",
        "jmp r10",
        f = sym trace,
    )
}
extern "win64" fn trace(index: u32) {
    static SEEN: Mutex<Vec<bool>> = Mutex::new(Vec::new());
    let mut s = SEEN.lock().unwrap();
    if s.len() <= index as usize {
        s.resize(index as usize + 1, false);
    }
    if !std::mem::replace(&mut s[index as usize], true) {
        eprintln!("starlight-rt: XeSS: calls {}", NAMES.lock().unwrap()[index as usize]);
    }
}

// ---- strings ---------------------------------------------------------------------------------

fn wide_len(s: *const u16) -> usize {
    (0..).take_while(|&i| unsafe { *s.add(i) } != 0).count()
}
fn from_wide(s: *const u16) -> String {
    if s.is_null() { String::new() } else { String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(s, wide_len(s)) }) }
}
fn from_c(s: *const c_char) -> String {
    if s.is_null() { String::new() } else { unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned() }
}
/// Copies a string with its terminator into `out` (`size` units); returns the length, or `size` if it did not fit.
fn put<T: Copy + Default>(s: &[T], out: *mut T, size: usize) -> u32 {
    if out.is_null() || size == 0 {
        return 0;
    }
    let n = s.len().min(size - 1);
    unsafe {
        std::ptr::copy_nonoverlapping(s.as_ptr(), out, n);
        *out.add(n) = T::default();
    }
    if s.len() < size { n as u32 } else { size as u32 }
}
extern "win64" fn strcpy_s(d: *mut c_char, size: usize, s: *const c_char) -> c_int {
    let s = unsafe { CStr::from_ptr(s) }.to_bytes();
    if s.len() >= size { return 34 }
    put(s, d.cast(), size);
    0
}
extern "win64" fn strcat_s(d: *mut c_char, size: usize, s: *const c_char) -> c_int {
    let n = unsafe { libc::strnlen(d, size) };
    strcpy_s(unsafe { d.add(n) }, size - n, s)
}
extern "win64" fn wcscpy_s(d: *mut u16, size: usize, s: *const u16) -> c_int {
    let n = wide_len(s);
    if n >= size { return 34 }
    put(unsafe { std::slice::from_raw_parts(s, n) }, d, size);
    0
}
extern "win64" fn wcschr(s: *const u16, c: u16) -> *const u16 {
    let n = wide_len(s);
    (0..=n).map(|i| unsafe { s.add(i) }).find(|&p| unsafe { *p } == c).unwrap_or(std::ptr::null())
}
extern "win64" fn wcsrchr(s: *const u16, c: u16) -> *const u16 {
    let n = wide_len(s);
    (0..=n).rev().map(|i| unsafe { s.add(i) }).find(|&p| unsafe { *p } == c).unwrap_or(std::ptr::null())
}
extern "win64" fn wcsstr(s: *const u16, sub: *const u16) -> *const u16 {
    let (h, n) = unsafe { (std::slice::from_raw_parts(s, wide_len(s)), std::slice::from_raw_parts(sub, wide_len(sub))) };
    (0..=h.len()).find(|&i| h[i..].starts_with(n)).map_or(std::ptr::null(), |i| unsafe { s.add(i) })
}
extern "win64" fn wcstol(s: *const u16, end: *mut *const u16, base: c_int) -> i32 {
    let text = std::ffi::CString::new(from_wide(s)).unwrap();
    let mut stop = std::ptr::null_mut();
    let v = unsafe { libc::strtol(text.as_ptr(), &mut stop, base) };
    if !end.is_null() {
        unsafe { *end = s.add(stop as usize - text.as_ptr() as usize) }; // same offset: numbers are ASCII
    }
    v.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}
extern "win64" fn multi_byte_to_wide(_cp: u32, _flags: u32, s: *const u8, n: c_int, out: *mut u16, size: c_int) -> c_int {
    let len = if n < 0 { unsafe { libc::strlen(s.cast()) + 1 } } else { n as usize };
    let w: Vec<u16> = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(s, len) }).encode_utf16().collect();
    convert(&w, out, size)
}
extern "win64" fn wide_to_multi_byte(_cp: u32, _flags: u32, s: *const u16, n: c_int, out: *mut u8, size: c_int, _def: P, used: *mut c_int) -> c_int {
    let len = if n < 0 { wide_len(s) + 1 } else { n as usize };
    if !used.is_null() {
        unsafe { *used = 0 };
    }
    convert(String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(s, len) }).as_bytes(), out, size)
}
/// Both conversions: with size 0 the needed length, 0 if `out` is too small.
fn convert<T: Copy>(s: &[T], out: *mut T, size: c_int) -> c_int {
    if size == 0 {
        return s.len() as c_int;
    }
    if s.len() > size as usize {
        set_error(122);
        return 0;
    }
    unsafe { std::ptr::copy_nonoverlapping(s.as_ptr(), out, s.len()) };
    s.len() as c_int
}
/// The file name and extension of a path (its drive and directory come back empty: the library only names itself).
extern "win64" fn split_path(path: *const c_char, drive: *mut u8, dn: usize, dir: *mut u8, rn: usize, name: *mut u8, nn: usize, ext: *mut u8, en: usize) -> c_int {
    let p = unsafe { CStr::from_ptr(path) }.to_bytes();
    let file = p.rsplit(|c| matches!(c, b'\\' | b'/')).next().unwrap_or(p);
    let (stem, dot) = file.split_at(file.iter().rposition(|&c| c == b'.').unwrap_or(file.len()));
    put(&[], drive, dn);
    put(&[], dir, rn);
    put(stem, name, nn);
    put(dot, ext, en);
    0
}
extern "win64" fn path_remove_file_spec(path: *mut u16) -> c_int {
    let n = wide_len(path);
    let cut = (0..n).rev().find(|&i| unsafe { *path.add(i) } == b'\\' as u16).unwrap_or(0);
    unsafe { *path.add(cut) = 0 };
    (cut < n) as c_int
}

// ---- C runtime -------------------------------------------------------------------------------

type Init = Option<extern "win64" fn() -> c_int>;
extern "win64" fn initterm(mut from: *const Init, to: *const Init) {
    while from < to {
        if let Some(f) = unsafe { *from } {
            f();
        }
        from = unsafe { from.add(1) };
    }
}
extern "win64" fn initterm_e(mut from: *const Init, to: *const Init) -> c_int {
    while from < to {
        if let Some(r) = unsafe { *from }.map(|f| f()).filter(|&r| r != 0) {
            return r;
        }
        from = unsafe { from.add(1) };
    }
    0
}
extern "win64" fn initialize_onexit_table(t: *mut [usize; 3]) -> c_int {
    unsafe { *t = [0; 3] };
    0
}
pub extern "win64" fn zero() -> usize {
    0
}
pub extern "win64" fn one() -> usize {
    1
}
extern "win64" fn errno() -> *mut c_int {
    unsafe { libc::__errno_location() }
}
extern "win64" fn abort() {
    bail("it aborted (abort)");
}
extern "win64" fn terminate() {
    bail("it aborted (std::terminate)");
}
extern "win64" fn invalid_parameter() {
    bail("it aborted (invalid parameter)");
}
extern "win64" fn purecall() {
    bail("it aborted (pure virtual call)");
}
extern "win64" fn exception_handler() {
    bail("it raised an exception");
}
extern "win64" fn dupenv(buf: *mut usize, n: *mut usize, _name: *const c_char) -> c_int {
    unsafe {
        *buf = 0;
        if !n.is_null() {
            *n = 0;
        }
    }
    0
}
extern "win64" fn wgetenv(n: *mut usize, buf: *mut u16, size: usize, _name: *const u16) -> c_int {
    unsafe { *n = 0 };
    put(&[], buf, size);
    0
}

/// A Windows va_list is a pointer to 8-byte slots: a System V va_list whose registers are used up reads the same.
#[repr(C)]
struct VaList {
    gp: u32,
    fp: u32,
    stack: *const usize,
    regs: usize,
}
unsafe extern "C" {
    fn vsnprintf(buf: *mut c_char, size: usize, format: *const c_char, args: *mut c_void) -> c_int;
}
fn format(buf: *mut c_char, size: usize, f: *const c_char, args: *const usize) -> c_int {
    let mut va = VaList { gp: 48, fp: 176, stack: args, regs: 0 };
    // Microsoft's 64-bit length prefix.
    let text = unsafe { CStr::from_ptr(f) }.to_bytes_with_nul();
    let fixed = String::from_utf8_lossy(text).replace("I64", "ll");
    unsafe { vsnprintf(buf, size, fixed.as_ptr().cast(), (&raw mut va).cast()) }
}
extern "win64" fn vsprintf(options: u64, buf: *mut c_char, size: usize, f: *const c_char, _locale: P, args: *const usize) -> c_int {
    let n = format(buf, if buf.is_null() { 0 } else { size }, f, args);
    // Option 2: C99 behaviour (the needed length); otherwise -1 when it does not fit.
    if buf.is_null() || options & 2 != 0 || (n as usize) < size { n } else { -1 }
}
extern "win64" fn vsprintf_s(_options: u64, buf: *mut c_char, size: usize, f: *const c_char, _locale: P, args: *const usize) -> c_int {
    let n = format(buf, size, f, args);
    if (n as usize) < size { n } else { -1 }
}
extern "win64" fn vfprintf(_options: u64, file: *mut libc::FILE, f: *const c_char, _locale: P, args: *const usize) -> c_int {
    let mut buf = [0u8; 2048];
    let n = format(buf.as_mut_ptr().cast(), buf.len(), f, args);
    unsafe { libc::fwrite(buf.as_ptr().cast(), 1, (n.max(0) as usize).min(buf.len() - 1), file) };
    n
}
extern "win64" fn iob(_i: u32) -> *mut libc::FILE {
    unsafe extern "C" {
        static stderr: *mut libc::FILE;
    }
    unsafe { stderr }
}
extern "win64" fn buffer_pointers(_file: P, base: *mut usize, ptr: *mut usize, count: *mut usize) -> c_int {
    // An always empty buffer: iostreams then go through fgetc and fputc.
    let cells = Box::leak(Box::new([0usize; 3])).as_ptr() as usize;
    unsafe {
        *base = cells;
        *ptr = cells + 8;
        *count = cells + 16;
    }
    0
}

/// `{const char* what; bool owned}`, the data of std::exception.
#[repr(C)]
struct What {
    text: *mut c_char,
    owned: bool,
}
extern "win64" fn exception_copy(from: *const What, to: *mut What) {
    unsafe {
        let copy = (*from).owned && !(*from).text.is_null();
        *to = What { text: if copy { libc::strdup((*from).text) } else { (*from).text }, owned: copy };
    }
}
extern "win64" fn exception_destroy(w: *mut What) {
    unsafe {
        if (*w).owned {
            libc::free((*w).text.cast());
        }
        *w = What { text: std::ptr::null_mut(), owned: false };
    }
}
/// Type descriptors carry their decorated name after a cached pointer.
extern "win64" fn type_info_compare(a: usize, b: usize) -> c_int {
    if a == b { 0 } else { unsafe { libc::strcmp((a + 8) as *const c_char, (b + 8) as *const c_char) } }
}
extern "win64" fn throw(_object: usize, info: *const u32) {
    // ThrowInfo → CatchableTypeArray → CatchableType → TypeDescriptor, all as offsets from the image.
    let base = super::RANGE.get().map_or(0, |r| r.0);
    let mut name = String::from("unknown type");
    if !info.is_null() {
        unsafe {
            let array = base + *info.add(3) as usize;
            let first = base + *((array + 4) as *const u32) as usize;
            let ty = base + *((first + 4) as *const u32) as usize;
            name = from_c((ty + 16) as *const c_char);
        }
    }
    give_up(format!("it threw a C++ exception ({name})"));
}
extern "win64" fn current_exception() -> *mut usize {
    &mut teb().exception[0]
}
extern "win64" fn current_exception_context() -> *mut usize {
    &mut teb().exception[1]
}

/// `dynamic_cast` from the RTTI beside the object's vtable (offsets are from the image).
extern "win64" fn dynamic_cast(object: usize, vf_delta: i32, _source: usize, target: usize, is_ref: c_int) -> usize {
    if object == 0 {
        return 0;
    }
    unsafe {
        let base = super::RANGE.get().map_or(0, |r| r.0);
        let at = |p: usize| *(p as *const i32);
        let vtable = *((object + vf_delta as usize) as *const usize);
        let locator = *((vtable - 8) as *const usize);
        let cd = at(locator + 8);
        let whole = object + vf_delta as usize - at(locator + 4) as usize - if cd != 0 { *((object + vf_delta as usize - cd as usize) as *const i32) as usize } else { 0 };
        let class = base + at(locator + 16) as usize;
        let (count, list) = (at(class + 8) as usize, base + at(class + 12) as usize);
        for i in 0..count {
            // Base class descriptor: type, contained bases, then where it lies: member offset, vbtable offset (-1: not
            // virtual) and the slot in the vbtable.
            let d = base + at(list + i * 4) as usize;
            if type_info_compare(base + at(d) as usize + 8, target + 8) == 0 {
                let mut p = whole + at(d + 8) as usize;
                if at(d + 12) != -1 {
                    let vb = whole + at(d + 12) as usize;
                    p += at(d + 12) as usize + at(*(vb as *const usize) + at(d + 16) as usize) as usize;
                }
                return p;
            }
        }
    }
    if is_ref != 0 {
        bail("a dynamic_cast failed");
    }
    0
}

// ---- kernel32 --------------------------------------------------------------------------------

/// Stand-in module handles.
const VULKAN: usize = 0x10_0000;
const EXE: usize = 0x20_0000;
const KERNEL32: usize = 0x30_0000;
const D3D12: usize = 0x40_0000;

fn set_error(code: u32) {
    teb().words[13] = code as usize; // LastErrorValue
}
extern "win64" fn last_error() -> u32 {
    teb().words[13] as u32
}
fn load_library(name: &str) -> usize {
    let file = name.rsplit(['\\', '/']).next().unwrap_or(name).to_ascii_lowercase();
    if debug() {
        eprintln!("starlight-rt: XeSS: loads {name}");
    }
    if file == "vulkan-1.dll" || file == "vulkan-1" {
        return VULKAN;
    }
    if file == "kernel32.dll" {
        return KERNEL32; // its start-up code insists; functions it then asks for come from `find`
    }
    if file == "d3d12.dll" {
        return D3D12; // for root signatures only, see `d3d12`
    }
    set_error(126);
    0
}
/// The text of a system error. Flag 0x100: `buf` is a pointer to fill with a string the caller gives to LocalFree.
extern "win64" fn format_message(flags: u32, _source: P, id: u32, _language: u32, buf: *mut c_char, size: u32, _args: P) -> u32 {
    let mut text = [0u8; 32];
    let n = unsafe { libc::snprintf(text.as_mut_ptr().cast(), text.len(), c"Windows error %u".as_ptr(), id) } as usize;
    if flags & 0x100 == 0 {
        return put(&text[..n], buf.cast(), size as usize);
    }
    unsafe { *buf.cast::<*mut c_char>() = libc::strdup(text.as_ptr().cast()) };
    n as u32
}
/// Only frees what `format_message` allocated.
extern "win64" fn local_free(p: P) -> P {
    unsafe { libc::free(p) };
    std::ptr::null_mut()
}
extern "win64" fn load_library_a(name: *const c_char) -> usize {
    load_library(&from_c(name))
}
extern "win64" fn load_library_w(name: *const u16) -> usize {
    load_library(&from_wide(name))
}
extern "win64" fn module_handle_a(name: *const c_char) -> usize {
    if name.is_null() { EXE } else { load_library(&from_c(name)) }
}
extern "win64" fn module_handle_w(name: *const u16) -> usize {
    if name.is_null() { EXE } else { load_library(&from_wide(name)) }
}
fn module_handle_ex(flags: u32, name: impl Fn() -> usize, out: *mut usize) -> c_int {
    // Flag 4: the module holding an address, which only the library itself asks for.
    let h = if flags & 4 != 0 { super::RANGE.get().map_or(EXE, |r| r.0) } else { name() };
    unsafe { *out = h };
    (h != 0) as c_int
}
extern "win64" fn module_handle_ex_a(flags: u32, name: *const c_char, out: *mut usize) -> c_int {
    module_handle_ex(flags, || module_handle_a(name), out)
}
extern "win64" fn module_handle_ex_w(flags: u32, name: *const u16, out: *mut usize) -> c_int {
    module_handle_ex(flags, || module_handle_w(name), out)
}
fn module_name(h: usize) -> &'static str {
    if h == 0 || h == EXE { "C:\\starlight\\starlight.exe" } else { "C:\\starlight\\libxess.dll" }
}
extern "win64" fn module_file_name_a(h: usize, out: *mut u8, size: u32) -> u32 {
    put(module_name(h).as_bytes(), out, size as usize)
}
extern "win64" fn module_file_name_w(h: usize, out: *mut u16, size: u32) -> u32 {
    let w: Vec<u16> = module_name(h).encode_utf16().collect();
    put(&w, out, size as usize)
}
extern "win64" fn directory_w(size: u32, out: *mut u16) -> u32 {
    let w: Vec<u16> = "C:\\starlight\\".encode_utf16().collect();
    if (size as usize) <= w.len() { w.len() as u32 + 1 } else { put(&w, out, size as usize) }
}

/// Host Vulkan entry points, wrapped for win64 callers. The two that hand out more of them wrap those too.
fn vulkan(name: &CStr) -> usize {
    match name.to_bytes() {
        b"vkGetInstanceProcAddr" => instance_proc as *const () as usize,
        b"vkGetDeviceProcAddr" => device_proc as *const () as usize,
        _ => host_function(vulkan_symbol(name)),
    }
}
fn vulkan_symbol(name: &CStr) -> usize {
    unsafe {
        let lib = libc::dlopen(c"libvulkan.so.1".as_ptr(), libc::RTLD_NOW);
        libc::dlsym(lib, name.as_ptr()) as usize
    }
}
type GetProc = unsafe extern "C" fn(usize, *const c_char) -> usize;
fn proc(getter: &CStr, owner: usize, name: *const c_char) -> usize {
    let n = unsafe { CStr::from_ptr(name) };
    if matches!(n.to_bytes(), b"vkGetInstanceProcAddr" | b"vkGetDeviceProcAddr") {
        return vulkan(n);
    }
    let get: GetProc = unsafe { std::mem::transmute(vulkan_symbol(getter)) };
    let f = unsafe { get(owner, name) };
    if f != 0 && as_intel() && let Some(ours) = posing(n, f) {
        return host_function(ours);
    }
    if f == 0 && debug() {
        eprintln!("starlight-rt: XeSS: Vulkan has no {}", n.to_string_lossy());
    }
    host_function(f)
}
/// Debug: `STARLIGHT_DEBUG_XESS_GPU=intel` tells the library the GPU is an Intel one (Panther Lake on Mesa), to walk
/// its code for those on another GPU.
fn as_intel() -> bool {
    static I: OnceLock<bool> = OnceLock::new();
    *I.get_or_init(|| std::env::var("STARLIGHT_DEBUG_XESS_GPU").is_ok_and(|v| v == "intel"))
}
static REAL: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
fn posing(name: &CStr, real: usize) -> Option<usize> {
    let (slot, ours) = match name.to_bytes() {
        b"vkGetPhysicalDeviceProperties" => (0, intel_properties as *const () as usize),
        b"vkGetPhysicalDeviceProperties2" | b"vkGetPhysicalDeviceProperties2KHR" => (1, intel_properties2 as *const () as usize),
        _ => return None,
    };
    REAL[slot].store(real, Relaxed);
    Some(ours)
}
unsafe fn pose(properties: *mut u32) {
    unsafe {
        *properties.add(2) = 0x8086; // vendorID
        *properties.add(3) = 0xb080; // deviceID
        *properties.add(4) = 1; // integrated
        put(b"Intel(R) Graphics (PTL)", properties.add(5).cast(), 256);
    }
}
unsafe extern "C" fn intel_properties(phys: usize, out: *mut u32) {
    unsafe {
        let real: unsafe extern "C" fn(usize, *mut u32) = std::mem::transmute(REAL[0].load(Relaxed));
        real(phys, out);
        pose(out);
    }
}
unsafe extern "C" fn intel_properties2(phys: usize, out: *mut u32) {
    unsafe {
        let real: unsafe extern "C" fn(usize, *mut u32) = std::mem::transmute(REAL[1].load(Relaxed));
        real(phys, out);
        pose(out.add(4));
        let mut next = *out.add(2).cast::<*mut u32>();
        while !next.is_null() {
            eprintln!("starlight-rt: XeSS: asks for properties {}", *next);
            if *next == 1_000_196_000 {
                *next.add(4) = 6; // VkPhysicalDeviceDriverProperties: Mesa's Intel driver
                put(b"Intel open-source Mesa driver", next.add(5).cast(), 256);
                put(b"Mesa 26.3.2-arch3.3", next.add(69).cast(), 256);
            }
            next = *next.add(2).cast::<*mut u32>();
        }
    }
}
extern "win64" fn instance_proc(instance: usize, name: *const c_char) -> usize {
    proc(c"vkGetInstanceProcAddr", instance, name)
}
extern "win64" fn device_proc(device: usize, name: *const c_char) -> usize {
    proc(c"vkGetDeviceProcAddr", device, name)
}
extern "win64" fn proc_address(module: usize, name: *const c_char) -> usize {
    if (name as usize) < 0x1_0000 {
        return 0; // by ordinal
    }
    let n = unsafe { CStr::from_ptr(name) };
    let f = if module == VULKAN { vulkan(n) } else { find(&n.to_string_lossy()).unwrap_or(0) };
    if f == 0 {
        if debug() {
            eprintln!("starlight-rt: XeSS: no {}", n.to_string_lossy());
        }
        set_error(127);
    }
    f
}

extern "win64" fn heap_alloc(_heap: usize, flags: u32, size: usize) -> P {
    unsafe { if flags & 8 != 0 { libc::calloc(1, size.max(1)) } else { libc::malloc(size.max(1)) } }
}
extern "win64" fn heap_free(_heap: usize, _flags: u32, p: P) -> c_int {
    unsafe { libc::free(p) };
    1
}
extern "win64" fn current_process() -> usize {
    usize::MAX
}
extern "win64" fn output_debug_string(s: *const c_char) {
    if debug() {
        eprintln!("starlight-rt: XeSS: {}", from_c(s).trim_end());
    }
}

/// 100 ns ticks of a clock.
fn ticks(clock: libc::clockid_t) -> i64 {
    let mut t: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe { libc::clock_gettime(clock, &mut t) };
    t.tv_sec * 10_000_000 + t.tv_nsec / 100
}
pub extern "win64" fn counter() -> i64 {
    ticks(libc::CLOCK_MONOTONIC)
}
pub extern "win64" fn counter_frequency() -> i64 {
    10_000_000
}
pub extern "win64" fn now() -> i64 {
    ticks(libc::CLOCK_REALTIME) // since 1970
}
extern "win64" fn query_counter(out: *mut i64) -> c_int {
    unsafe { *out = counter() };
    1
}
extern "win64" fn system_time(out: *mut i64) {
    unsafe { *out = now() + 116_444_736_000_000_000 }; // since 1601
}
extern "win64" fn system_info(out: *mut u32) {
    let cpus = std::thread::available_parallelism().map_or(4, |n| n.get());
    unsafe {
        std::ptr::write_bytes(out, 0, 12);
        *out = 9; // x86-64
        *out.add(1) = 4096;
        *out.cast::<usize>().add(1) = 0x1_0000;
        *out.cast::<usize>().add(2) = 0x7fff_fffe_ffff;
        *out.cast::<usize>().add(3) = if cpus >= 64 { usize::MAX } else { (1 << cpus) - 1 };
        *out.add(8) = cpus as u32;
        *out.add(10) = 0x1_0000;
    }
}
pub extern "win64" fn thread_id() -> u32 {
    teb().words[9] as u32
}
extern "win64" fn process_id() -> u32 {
    teb().words[8] as u32
}
extern "win64" fn processor_feature(n: u32) -> c_int {
    matches!(n, 6 | 10 | 13) as c_int // SSE, SSE2, SSE3
}
extern "win64" fn startup_info(out: *mut u8) {
    unsafe { std::ptr::write_bytes(out, 0, 104) };
}
/// The library asks to write to its own data, which stays writable here.
extern "win64" fn virtual_protect(_at: usize, _size: usize, _prot: u32, old: *mut u32) -> c_int {
    unsafe { *old = 4 };
    1
}
extern "win64" fn virtual_query(at: usize, out: *mut usize, _size: usize) -> usize {
    let r = super::RANGE.get().copied().unwrap_or((0, 0));
    let (committed, private, read_write) = (0x1000usize, 0x2_0000usize, 4usize);
    // Base, allocation base, protection there, size, state | protection, type.
    unsafe { std::ptr::copy_nonoverlapping([at & !4095, r.0, read_write, 4096, committed | read_write << 32, private].as_ptr(), out, 6) };
    48
}
extern "win64" fn raise(code: u32, _flags: u32, _count: u32, _args: usize) {
    if code != 0x406d_1388 {
        // Not a debugger's thread name
        give_up(format!("it raised exception {code:#x}"));
    }
}

// Absent things: files, registry keys, devices.
extern "win64" fn no_file_handle() -> usize {
    set_error(2);
    usize::MAX
}
extern "win64" fn no_file_attributes() -> u32 {
    set_error(2);
    u32::MAX
}
extern "win64" fn no_file() -> usize {
    set_error(2);
    0
}
extern "win64" fn no_key() -> u32 {
    2
}
extern "win64" fn no_device() -> u32 {
    13
}
extern "win64" fn no_dxgi() -> u32 {
    0x8000_4005
}

// ---- locks and events ------------------------------------------------------------------------

/// Slim reader/writer lock: a zeroed 8-byte word. Its value: readers, or `WRITER`.
const WRITER: u32 = u32::MAX;
fn try_lock(l: &AtomicU32, write: bool) -> Result<(), u32> {
    let mut v = l.load(Relaxed);
    loop {
        if v == WRITER || (write && v != 0) {
            return Err(v);
        }
        match l.compare_exchange_weak(v, if write { WRITER } else { v + 1 }, Acquire, Relaxed) {
            Ok(_) => return Ok(()),
            Err(now) => v = now,
        }
    }
}
pub fn lock(l: &AtomicU32, write: bool) {
    while let Err(v) = try_lock(l, write) {
        wait(l.as_ptr(), v, None);
    }
}
pub fn unlock(l: &AtomicU32, write: bool) {
    let left = if write { l.store(0, Release); 0 } else { l.fetch_sub(1, Release) - 1 };
    if left == 0 {
        wake(l.as_ptr());
    }
}
extern "win64" fn srw_lock(l: &AtomicU32) {
    lock(l, true);
}
extern "win64" fn srw_unlock(l: &AtomicU32) {
    unlock(l, true);
}
extern "win64" fn srw_lock_shared(l: &AtomicU32) {
    lock(l, false);
}
extern "win64" fn srw_unlock_shared(l: &AtomicU32) {
    unlock(l, false);
}
extern "win64" fn srw_try(l: &AtomicU32) -> u8 {
    try_lock(l, true).is_ok() as u8
}
extern "win64" fn srw_try_shared(l: &AtomicU32) -> u8 {
    try_lock(l, false).is_ok() as u8
}

/// A recursive lock inside Windows' 40-byte CRITICAL_SECTION and the C++ library's 80-byte mutex (both are zero or
/// have only their first word set when they start out).
#[repr(C)]
pub struct Recursive {
    _head: usize,
    lock: AtomicU32,
    owner: AtomicU32,
    count: AtomicU32,
}
impl Recursive {
    pub fn lock(&self) {
        if self.owner.load(Relaxed) != thread_id() {
            lock(&self.lock, true);
            self.owner.store(thread_id(), Relaxed);
        }
        self.count.fetch_add(1, Relaxed);
    }
    pub fn unlock(&self) {
        if self.count.fetch_sub(1, Relaxed) == 1 {
            self.owner.store(0, Relaxed);
            unlock(&self.lock, true);
        }
    }
    pub fn mine(&self) -> bool {
        self.owner.load(Relaxed) == thread_id()
    }
}
extern "win64" fn section_init(s: *mut [usize; 5], _spin: u32) -> c_int {
    unsafe { *s = [0; 5] };
    1
}
extern "win64" fn section_delete(_s: usize) {}
extern "win64" fn section_enter(s: &Recursive) {
    s.lock();
}
extern "win64" fn section_leave(s: &Recursive) {
    s.unlock();
}

/// An event object: signalled, and whether it stays so until reset.
struct Event {
    set: AtomicU32,
    manual: bool,
}
extern "win64" fn create_event(_attr: usize, manual: c_int, initial: c_int, _name: usize) -> *mut Event {
    Box::into_raw(Box::new(Event { set: AtomicU32::new((initial != 0) as u32), manual: manual != 0 }))
}
extern "win64" fn set_event(e: &Event) -> c_int {
    e.set.store(1, Release);
    wake(e.set.as_ptr());
    1
}
extern "win64" fn reset_event(e: &Event) -> c_int {
    e.set.store(0, Release);
    1
}
extern "win64" fn wait_object(e: &Event, ms: u32, _alertable: c_int) -> u32 {
    let end = (ms != u32::MAX).then(|| std::time::Instant::now() + Duration::from_millis(ms as u64));
    loop {
        if if e.manual { e.set.load(Acquire) == 1 } else { e.set.swap(0, AcqRel) == 1 } {
            return 0;
        }
        let left = end.map(|t| t.saturating_duration_since(std::time::Instant::now()));
        if left.is_some_and(|t| t.is_zero()) {
            return 258; // WAIT_TIMEOUT
        }
        wait(e.set.as_ptr(), 0, left);
    }
}
extern "win64" fn close_handle(_h: usize) -> c_int {
    1 // ponytail: events leak (a handful, made once); free them if a call per frame ever makes one
}

/// INIT_ONCE: 0 new, 1 running, 2 done; the context in the bits above.
extern "win64" fn once_begin(o: &AtomicUsize, _flags: u32, pending: *mut c_int, context: *mut usize) -> c_int {
    loop {
        match o.compare_exchange(0, 1, Acquire, Acquire) {
            Ok(_) => {
                unsafe { *pending = 1 };
                return 1;
            }
            Err(1) => wait(o.as_ptr().cast(), 1, None),
            Err(v) => {
                unsafe {
                    *pending = 0;
                    if !context.is_null() {
                        *context = v & !3;
                    }
                }
                return 1;
            }
        }
    }
}
extern "win64" fn once_complete(o: &AtomicUsize, flags: u32, context: usize) -> c_int {
    o.store(if flags & 4 != 0 { 0 } else { context & !3 | 2 }, Release); // flag 4: it failed, the next caller tries
    wake(o.as_ptr().cast());
    1
}

/// Runs a thread-pool item: `{work handle, callback, argument}`, kept by the caller until it has run.
pub extern "win64" fn schedule(item: &[usize; 3]) -> c_int {
    spawn(item[1], item[2]);
    0
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}
macro_rules! host {
    ($($name:ident),* $(,)?) => { vec![$((stringify!($name), host_function(libc::$name as *const () as usize))),*] };
}

fn symbols() -> Vec<(&'static str, usize)> {
    unsafe extern "C" {
        fn ceilf(x: f32) -> f32;
    }
    // Same meaning on both systems; numbers and pointers only (or floats that stay in xmm0).
    let mut t = host! {
        memcpy, memmove, memset, memcmp, memchr, strchr, strncmp, malloc, calloc, free, atoi, atof, fwrite, fflush, fputc,
    };
    t.push(("ceilf", host_function(ceilf as *const () as usize)));
    t.push(("_stricmp", host_function(libc::strcasecmp as *const () as usize)));
    t.extend(table! {
        "strcpy_s" => strcpy_s, "strcat_s" => strcat_s, "wcscpy_s" => wcscpy_s, "wcschr" => wcschr, "wcsrchr" => wcsrchr,
        "wcsstr" => wcsstr, "wcstol" => wcstol, "MultiByteToWideChar" => multi_byte_to_wide,
        "WideCharToMultiByte" => wide_to_multi_byte, "PathRemoveFileSpecW" => path_remove_file_spec,
        "_splitpath_s" => split_path,
        "_initterm" => initterm, "_initterm_e" => initterm_e, "_initialize_onexit_table" => initialize_onexit_table,
        "_register_onexit_function" => zero, "_execute_onexit_table" => zero, "_crt_atexit" => zero, "_crt_at_quick_exit" => zero,
        "_cexit" => zero, "_configure_narrow_argv" => zero, "_initialize_narrow_environment" => zero, "_seh_filter_dll" => zero,
        "_errno" => errno, "_callnewh" => zero, "___lc_codepage_func" => zero, "_lock_file" => zero, "_unlock_file" => zero,
        "getenv" => zero, "_dupenv_s" => dupenv, "_wgetenv_s" => wgetenv,
        "abort" => abort, "terminate" => terminate, "__std_terminate" => terminate, "_purecall" => purecall,
        "_invalid_parameter_noinfo" => invalid_parameter, "_invalid_parameter_noinfo_noreturn" => invalid_parameter,
        "TerminateProcess" => abort, "__C_specific_handler" => exception_handler, "__CxxFrameHandler4" => exception_handler,
        "__stdio_common_vsprintf" => vsprintf, "__stdio_common_vsprintf_s" => vsprintf_s, "__stdio_common_vfprintf" => vfprintf,
        "__acrt_iob_func" => iob, "_get_stream_buffer_pointers" => buffer_pointers, "fopen" => no_file, "_waccess" => no_file_handle,
        "__std_exception_copy" => exception_copy, "__std_exception_destroy" => exception_destroy,
        "__std_type_info_compare" => type_info_compare, "__std_type_info_destroy_list" => zero, "_CxxThrowException" => throw,
        "__current_exception" => current_exception, "__current_exception_context" => current_exception_context,
        "__RTDynamicCast" => dynamic_cast,

        "GetLastError" => last_error, "LoadLibraryA" => load_library_a, "LoadLibraryW" => load_library_w,
        "LoadLibraryExA" => load_library_a, "LoadLibraryExW" => load_library_w, "FreeLibrary" => one,
        "GetModuleHandleA" => module_handle_a, "GetModuleHandleW" => module_handle_w, "GetModuleHandleExA" => module_handle_ex_a,
        "GetModuleHandleExW" => module_handle_ex_w, "GetModuleFileNameA" => module_file_name_a,
        "GetModuleFileNameW" => module_file_name_w, "GetProcAddress" => proc_address, "DisableThreadLibraryCalls" => one,
        "K32EnumProcessModules" => zero, "K32GetModuleFileNameExW" => zero, "OutputDebugStringA" => output_debug_string,
        "FormatMessageA" => format_message, "LocalFree" => local_free, "HeapAlloc" => heap_alloc, "HeapFree" => heap_free, "GetProcessHeap" => one,
        "GetCurrentProcess" => current_process, "GetCurrentProcessId" => process_id, "GetCurrentThreadId" => thread_id,
        "QueryPerformanceCounter" => query_counter, "GetSystemTimeAsFileTime" => system_time, "GetSystemInfo" => system_info,
        "IsProcessorFeaturePresent" => processor_feature, "IsDebuggerPresent" => zero, "GetStartupInfoW" => startup_info,
        "VirtualProtect" => virtual_protect, "VirtualQuery" => virtual_query, "RaiseException" => raise,
        "SetUnhandledExceptionFilter" => zero, "UnhandledExceptionFilter" => zero, "AreFileApisANSI" => one,

        "GetCurrentDirectoryW" => directory_w, "GetTempPathW" => directory_w, "SetCurrentDirectoryW" => no_file,
        "CreateFileW" => no_file_handle, "FindFirstFileExW" => no_file_handle, "FindNextFileW" => no_file, "FindClose" => one,
        "GetFileAttributesW" => no_file_attributes, "GetFileAttributesExW" => no_file, "CreateDirectoryW" => no_file,
        "CreateDirectoryExW" => no_file, "GetFullPathNameW" => no_file, "GetFinalPathNameByHandleW" => no_file,
        "GetFileInformationByHandle" => no_file, "GetFileInformationByHandleEx" => no_file, "GetDiskFreeSpaceExW" => no_file,
        "SetFileAttributesW" => no_file, "SetFileInformationByHandle" => no_file, "SetFilePointerEx" => no_file,
        "SetFileTime" => no_file, "SetEndOfFile" => no_file, "MoveFileExW" => no_file, "CopyFileW" => no_file,
        "CreateSymbolicLinkW" => no_file, "CreateHardLinkW" => no_file, "DeviceIoControl" => no_file,
        "RegOpenKeyExA" => no_key, "RegGetValueA" => no_key, "RegQueryInfoKeyA" => no_key, "RegEnumKeyExA" => no_key,
        "RegCloseKey" => zero, "CM_Locate_DevNodeW" => no_device, "CM_Get_Device_ID_List_SizeW" => no_device,
        "CM_Get_Device_ID_ListW" => no_device, "CM_Get_DevNode_PropertyW" => no_device, "CM_MapCrToWin32Err" => no_key,
        "SetupGetInfDriverStoreLocationW" => zero, "CreateDXGIFactory1" => no_dxgi,
        "D3D12CreateRootSignatureDeserializer" => super::d3d12::create_deserializer, "StringFromGUID2" => zero,

        "AcquireSRWLockExclusive" => srw_lock, "ReleaseSRWLockExclusive" => srw_unlock, "AcquireSRWLockShared" => srw_lock_shared,
        "ReleaseSRWLockShared" => srw_unlock_shared, "TryAcquireSRWLockExclusive" => srw_try, "TryAcquireSRWLockShared" => srw_try_shared,
        "InitializeCriticalSectionAndSpinCount" => section_init, "DeleteCriticalSection" => section_delete,
        "EnterCriticalSection" => section_enter, "LeaveCriticalSection" => section_leave, "CreateEventW" => create_event,
        "SetEvent" => set_event, "ResetEvent" => reset_event, "WaitForSingleObjectEx" => wait_object, "CloseHandle" => close_handle,
        "InitOnceBeginInitialize" => once_begin, "InitOnceComplete" => once_complete, "InitializeSListHead" => slist_init,
    });
    t
}
extern "win64" fn slist_init(l: *mut [usize; 2]) {
    unsafe { *l = [0; 2] };
}
