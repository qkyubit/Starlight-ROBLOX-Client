//! Objective-C runtime (Apple's modern ABI, x86-64).
//!
//! Classes keep Apple's `objc_class` layout, so the guest's static classes (in its
//! `__objc_data`) and ours (built in Rust) live in one hierarchy. Method tables live in a
//! side registry; each class's `cache` field points at an immutable open-addressing table that
//! `objc_msgSend` (msgsend.rs) probes in assembly, falling back to `lookup` here on a miss.
//!
//! Objects we allocate carry a hidden 32-byte header before `isa` (refcount, flags and a
//! pointer to framework state), so no framework class needs ivars of its own. Objects that
//! live inside a loaded image (constant strings, global blocks, the guest's classes) are
//! static: retain and release leave them alone.

/// `sel!("name:")`: interned once per call site. (Defined before the submodules so they see it.)
macro_rules! sel {
    ($name:literal) => {{
        static S: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        *S.get_or_init(|| $crate::objc::sel($name))
    }};
}

pub mod cf;
pub mod collections;
pub mod format;
pub mod foundation;
pub mod msgsend;
pub mod prefs;
pub mod reflect;
pub mod system;
pub mod web;

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicPtr, AtomicU32, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock, RwLock};

pub type Id = usize;
pub type Sel = usize;

#[repr(C)]
pub struct Class {
    pub isa: *mut Class,
    pub superclass: *mut Class,
    pub cache: AtomicPtr<Cache>,
    vtable: usize,
    data: usize,
}

/// Probed by objc_msgSend: `byte_mask` = (slots - 1) * 16; entries follow the header.
#[repr(C)]
pub struct Cache {
    byte_mask: u64,
    occupied: u64,
}

#[repr(C)]
struct Entry {
    sel: Sel,
    imp: usize,
}

/// `__objc_empty_cache`: zero mask, one empty entry, so every probe misses at once.
#[repr(C)]
pub struct EmptyCache {
    header: Cache,
    entry: Entry,
}
pub static EMPTY_CACHE: EmptyCache = EmptyCache { header: Cache { byte_mask: 0, occupied: 0 }, entry: Entry { sel: 0, imp: 0 } };

fn empty_cache() -> *mut Cache {
    &EMPTY_CACHE as *const EmptyCache as *mut Cache
}

// ---- selectors ------------------------------------------------------------------------------

fn selectors() -> &'static Mutex<HashMap<Vec<u8>, Sel>> {
    static SELS: OnceLock<Mutex<HashMap<Vec<u8>, Sel>>> = OnceLock::new();
    SELS.get_or_init(Default::default)
}

/// The unique selector for `name`. `existing` (a C string in an image) becomes the selector
/// if the name is new, as the real runtime does.
fn intern(name: &[u8], existing: Option<usize>) -> Sel {
    let mut sels = selectors().lock().unwrap();
    if let Some(&s) = sels.get(name) {
        return s;
    }
    let s = existing.unwrap_or_else(|| CString::new(name).unwrap().into_raw() as usize);
    sels.insert(name.to_vec(), s);
    s
}

pub fn sel(name: &str) -> Sel {
    intern(name.as_bytes(), None)
}

pub fn sel_name(s: Sel) -> String {
    if s == 0 { "(null)".into() } else { unsafe { CStr::from_ptr(s as *const c_char) }.to_string_lossy().into_owned() }
}

// ---- class registry -----------------------------------------------------------------------

struct ClassInfo {
    name: String,
    meta: bool,
    methods: HashMap<Sel, usize>,
    instance_size: usize,
    protocols: Vec<String>,
    initialized: AtomicBool,
    /// C++ ivar constructors (.cxx_construct, root class first) and destructors (.cxx_destruct,
    /// this class first) of the class chain, worked out at the first allocation.
    structors: std::sync::OnceLock<Structors>,
}
#[derive(Default)]
struct Structors {
    ctors: Vec<usize>,
    dtors: Vec<usize>,
}
fn structors_of(r: &Registry, cls: *mut Class) -> Structors {
    let (construct, destruct) = (sel(".cxx_construct"), sel(".cxx_destruct"));
    let mut s = Structors::default();
    let mut c = cls;
    while !c.is_null() {
        if let Some(i) = r.classes.get(&(c as usize)) {
            s.ctors.extend(i.methods.get(&construct));
            s.dtors.extend(i.methods.get(&destruct));
        }
        c = unsafe { (*c).superclass };
    }
    s.ctors.reverse();
    s
}
/// The structors of `cls`'s chain (empty for every framework class of ours).
fn structors(cls: *mut Class, pick: fn(&Structors) -> &Vec<usize>) -> Vec<usize> {
    let r = registry().read().unwrap();
    r.classes.get(&(cls as usize)).map_or_else(Vec::new, |i| pick(i.structors.get_or_init(|| structors_of(&r, cls))).clone())
}

#[derive(Default)]
struct Registry {
    classes: HashMap<usize, ClassInfo>,
    by_name: HashMap<String, usize>,
}

fn registry() -> &'static RwLock<Registry> {
    static REG: OnceLock<RwLock<Registry>> = OnceLock::new();
    REG.get_or_init(Default::default)
}

/// Serializes cache growth (readers never lock: they probe immutable tables).
static CACHE_LOCK: Mutex<()> = Mutex::new(());

fn register(cls: *mut Class, name: &str, meta: bool, size: usize, methods: HashMap<Sel, usize>, protocols: Vec<String>) {
    // STARLIGHT_DEBUG_CLASS=Name: list a class's methods as it registers (debug aid).
    if cfg!(feature = "dev") && std::env::var("STARLIGHT_DEBUG_CLASS").is_ok_and(|v| v == name) {
        let mut names: Vec<String> = methods.iter().map(|(&m, &imp)| format!("{}@{imp:#x}", sel_name(m))).collect();
        names.sort();
        eprintln!("starlight-rt: {}{name} protocols {protocols:?}: {}", if meta { "+" } else { "-" }, names.join(" "));
    }
    let mut r = registry().write().unwrap();
    if !meta {
        r.by_name.insert(name.to_owned(), cls as usize);
    }
    let info = ClassInfo { name: name.to_owned(), meta, methods, instance_size: size, protocols, initialized: AtomicBool::new(false), structors: std::sync::OnceLock::new() };
    r.classes.insert(cls as usize, info);
}

pub fn class_named(name: &str) -> Option<*mut Class> {
    registry().read().unwrap().by_name.get(name).map(|&c| c as *mut Class)
}

pub fn class_name(cls: *mut Class) -> String {
    registry().read().unwrap().classes.get(&(cls as usize)).map_or_else(|| format!("{cls:p}"), |i| i.name.clone())
}

pub fn is_metaclass(cls: *mut Class) -> bool {
    registry().read().unwrap().classes.get(&(cls as usize)).is_some_and(|i| i.meta)
}

pub fn instance_size(cls: *mut Class) -> usize {
    let r = registry().read().unwrap();
    let mut c = cls;
    while !c.is_null() {
        if let Some(i) = r.classes.get(&(c as usize)) {
            return i.instance_size.max(8);
        }
        c = unsafe { (*c).superclass };
    }
    8
}

/// Adds or replaces methods (categories, or our own classes extended after creation).
pub fn add_methods(cls: *mut Class, methods: impl IntoIterator<Item = (Sel, usize)>) {
    let mut r = registry().write().unwrap();
    if let Some(info) = r.classes.get_mut(&(cls as usize)) {
        info.methods.extend(methods);
    }
    drop(r);
    flush_caches();
}

/// Method edits invalidate every cache (rare: only at image load and class setup).
fn flush_caches() {
    let _g = CACHE_LOCK.lock().unwrap();
    for &c in registry().read().unwrap().classes.keys() {
        unsafe { (*(c as *mut Class)).cache.store(empty_cache(), Release) };
    }
}

pub fn conforms_to(cls: *mut Class, protocol: &str) -> bool {
    let r = registry().read().unwrap();
    let mut c = cls;
    while !c.is_null() {
        if r.classes.get(&(c as usize)).is_some_and(|i| i.protocols.iter().any(|p| p == protocol)) {
            return true;
        }
        c = unsafe { (*c).superclass };
    }
    false
}

/// Builds a class and its metaclass in Rust. `superclass` None makes a root class.
pub fn define_class(name: &str, superclass: Option<*mut Class>, size: usize, methods: &[(&str, usize)], class_methods: &[(&str, usize)]) -> *mut Class {
    let new = || {
        let p = alloc_raw(std::mem::size_of::<Class>()) as *mut Class;
        // Classes never die.
        unsafe { (*header(p as Id)).refs.store(isize::MAX / 2, Relaxed) };
        p
    };
    let (cls, meta) = (new(), new());
    unsafe {
        match superclass {
            Some(sup) => {
                let root_meta = { let mut m = (*sup).isa; while !(*m).isa.is_null() && (*m).isa != m { m = (*m).isa; } m };
                (*meta).isa = root_meta;
                (*meta).superclass = (*sup).isa;
                (*cls).superclass = sup;
            }
            None => {
                (*meta).isa = meta;
                (*meta).superclass = cls;
            }
        }
        (*cls).isa = meta;
        (*cls).cache = AtomicPtr::new(empty_cache());
        (*meta).cache = AtomicPtr::new(empty_cache());
    }
    let table = |list: &[(&str, usize)]| list.iter().map(|&(n, imp)| (sel(n), imp)).collect();
    register(cls, name, false, size, table(methods), Vec::new());
    register(meta, name, true, 0, table(class_methods), Vec::new());
    cls
}

// ---- method lookup (objc_msgSend's slow path) ----------------------------------------------

fn find_method(cls: *mut Class, sel: Sel) -> Option<usize> {
    let r = registry().read().unwrap();
    let mut c = cls;
    while !c.is_null() {
        if let Some(&imp) = r.classes.get(&(c as usize)).and_then(|i| i.methods.get(&sel)) {
            return Some(imp);
        }
        c = unsafe { (*c).superclass };
    }
    None
}

pub fn responds(cls: *mut Class, sel: Sel) -> bool {
    find_method(cls, sel).is_some()
}

fn cache_insert(cls: *mut Class, sel: Sel, imp: usize) {
    let _g = CACHE_LOCK.lock().unwrap();
    unsafe {
        let old = (*cls).cache.load(Acquire);
        let old_slots = ((*old).byte_mask / 16 + 1) as usize;
        let used = (*old).occupied as usize;
        let slots = if old == empty_cache() { 8 } else if (used + 1) * 4 > old_slots * 3 { old_slots * 2 } else { old_slots };
        let table = libc::calloc(1, 16 + slots * 16) as *mut Cache;
        (*table).byte_mask = ((slots - 1) * 16) as u64;
        let entries = table.add(1) as *mut Entry;
        let put = |s: Sel, i: usize| {
            let mut off = ((s << 1) as u64 & (*table).byte_mask) as usize / 16;
            while (*entries.add(off)).sel != 0 {
                if (*entries.add(off)).sel == s {
                    return;
                }
                off = (off + 1) & (slots - 1);
            }
            *entries.add(off) = Entry { sel: s, imp: i };
            (*table).occupied += 1;
        };
        if old != empty_cache() {
            let old_entries = old.add(1) as *const Entry;
            for k in 0..old_slots {
                let e = &*old_entries.add(k);
                if e.sel != 0 {
                    put(e.sel, e.imp);
                }
            }
        }
        put(sel, imp);
        // Readers may still be probing `old`: it is never freed.
        (*cls).cache.store(table, Release);
    }
}

/// Sends +initialize to `cls` (and its superclasses first) on its first message.
fn initialize(cls: *mut Class) {
    let first = {
        let r = registry().read().unwrap();
        r.classes.get(&(cls as usize)).is_some_and(|i| !i.initialized.swap(true, AcqRel))
    };
    if !first {
        return;
    }
    let sup = unsafe { (*cls).superclass };
    if !sup.is_null() {
        initialize(sup);
    }
    if find_method(unsafe { (*cls).isa }, sel!("initialize")).is_some() {
        msg0(cls as Id, sel!("initialize"));
    }
}

static LOG_MISSING: OnceLock<bool> = OnceLock::new();

extern "C" fn return_zero() -> usize {
    0
}

/// Slow path: the method for `sel` sent to an instance of `cls` (whose instances include
/// `receiver`), cached for the next probe.
pub fn lookup(receiver: Id, cls: *mut Class, sel: Sel) -> usize {
    if is_metaclass(cls) {
        initialize(receiver as *mut Class);
    }
    let imp = match find_method(cls, sel) {
        Some(imp) => imp,
        None => {
            let kind = if is_metaclass(cls) { '+' } else { '-' };
            let what = format!("{kind}[{} {}]", class_name(if is_metaclass(cls) { receiver as *mut Class } else { cls }), sel_name(sel));
            if !*LOG_MISSING.get_or_init(|| std::env::var("STARLIGHT_UNRESOLVED").is_ok_and(|v| v == "log")) {
                eprintln!("starlight-rt: unrecognized selector {what}");
                std::process::abort();
            }
            eprintln!("unresolved method {what}");
            return_zero as *const () as usize
        }
    };
    cache_insert(cls, sel, imp);
    imp
}

// ---- objects --------------------------------------------------------------------------------

#[repr(C)]
pub struct Header {
    /// `Box<Box<dyn Any>>` of framework state, or null.
    pub state: AtomicPtr<c_void>,
    pub refs: AtomicIsize,
    pub flags: AtomicU32,
    magic: u32,
    _pad: u64,
}
const HEADER: usize = std::mem::size_of::<Header>();
const MAGIC: u32 = 0x5354_4C52;
const HAS_WEAK: u32 = 1;
const HAS_ASSOCIATED: u32 = 2;

fn alloc_raw(size: usize) -> Id {
    let p = unsafe { libc::calloc(1, HEADER + size) } as usize;
    unsafe { (*(p as *mut Header)).magic = MAGIC };
    p + HEADER
}

pub fn header(obj: Id) -> *mut Header {
    (obj - HEADER) as *mut Header
}

/// Address ranges of loaded images (lock-free: checked on every retain and release).
static RANGES: [(AtomicUsize, AtomicUsize); 64] = [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; 64];
static RANGE_COUNT: AtomicUsize = AtomicUsize::new(0);

pub fn add_static_range(lo: usize, hi: usize) {
    let i = RANGE_COUNT.load(Acquire);
    assert!(i < RANGES.len(), "too many images");
    RANGES[i].0.store(lo, Relaxed);
    RANGES[i].1.store(hi, Relaxed);
    RANGE_COUNT.store(i + 1, Release);
}

/// Objects inside a loaded image (constant strings, global blocks, classes) are static.
#[inline]
fn is_static(obj: Id) -> bool {
    let n = RANGE_COUNT.load(Acquire);
    RANGES[..n].iter().any(|(lo, hi)| obj >= lo.load(Relaxed) && obj < hi.load(Relaxed))
}

/// Whether `obj` carries our header (refcount, state). Static objects and stack blocks do not:
/// guest code calls objc_retain on stack blocks, which Apple treats as a no-op, and touching
/// a header there would scribble on the guest's stack.
#[inline]
fn counted(obj: Id) -> bool {
    if obj == 0 || is_static(obj) {
        return false;
    }
    let magic = unsafe { (*header(obj)).magic };
    #[cfg(feature = "dev")]
    if magic == DEAD {
        used_after_free(obj);
    }
    magic == MAGIC
}
/// `STARLIGHT_DEBUG_ZOMBIES=1`: freed objects stay in memory under this mark, and each later use of one is reported with the calls that led to it.
#[cfg(feature = "dev")]
const DEAD: u32 = 0x4441_4544;
#[cfg(feature = "dev")]
fn keep_zombies() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("STARLIGHT_DEBUG_ZOMBIES").is_some())
}
#[cfg(feature = "dev")]
#[cold]
fn used_after_free(obj: Id) {
    static SEEN: std::sync::Mutex<Vec<Id>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap();
    if seen.len() < 40 && !seen.contains(&obj) {
        seen.push(obj);
        drop(seen);
        eprintln!("starlight-rt: ZOMBIE {} {obj:#x} used after it was freed\n{}", class_name(isa(obj)), std::backtrace::Backtrace::force_capture());
    }
}

/// A new instance of `cls`, retain count 1, with its C++ ivars constructed (Apple's
/// class_createInstance runs every .cxx_construct of the chain, superclass first).
pub fn create_instance(cls: *mut Class) -> Id {
    let obj = alloc_raw(instance_size(cls));
    unsafe { *(obj as *mut *mut Class) = cls };
    for ctor in structors(cls, |s| &s.ctors) {
        let f: extern "C" fn(Id, Sel) -> Id = unsafe { std::mem::transmute(ctor) };
        f(obj, sel(".cxx_construct"));
    }
    obj
}

pub fn isa(obj: Id) -> *mut Class {
    unsafe { *(obj as *const *mut Class) }
}

/// Frees an object: zeroes weak references, drops framework state, releases memory.
pub fn dispose(obj: Id) {
    if !counted(obj) {
        return;
    }
    // C++ (and ARC strong) ivars go first, subclass first, as in objc_destructInstance.
    for dtor in structors(isa(obj), |s| &s.dtors) {
        let f: extern "C" fn(Id, Sel) = unsafe { std::mem::transmute(dtor) };
        f(obj, sel(".cxx_destruct"));
    }
    let h = header(obj);
    unsafe {
        if (*h).flags.load(Acquire) & HAS_WEAK != 0 {
            clear_weak(obj);
        }
        if (*h).flags.load(Acquire) & HAS_ASSOCIATED != 0 {
            reflect::clear_associated(obj);
        }
        let state = (*h).state.swap(std::ptr::null_mut(), AcqRel);
        if !state.is_null() {
            drop(Box::from_raw(state as *mut Box<dyn std::any::Any>));
        }
        #[cfg(feature = "dev")]
        if keep_zombies() {
            (*h).magic = DEAD;
            return;
        }
        libc::free(h.cast());
    }
}

/// Framework state attached to an object we allocated.
pub fn set_state<T: 'static>(obj: Id, value: T) {
    let b: Box<Box<dyn std::any::Any>> = Box::new(Box::new(value));
    let old = unsafe { (*header(obj)).state.swap(Box::into_raw(b).cast(), AcqRel) };
    if !old.is_null() {
        drop(unsafe { Box::from_raw(old as *mut Box<dyn std::any::Any>) });
    }
}

pub fn state<T: 'static>(obj: Id) -> Option<&'static mut T> {
    if !counted(obj) {
        return None;
    }
    let p = unsafe { (*header(obj)).state.load(Acquire) } as *mut Box<dyn std::any::Any>;
    if p.is_null() { None } else { unsafe { (**p).downcast_mut::<T>() } }
}

/// objc_unsafeClaimAutoreleasedReturnValue: take an autoreleased result without retaining it.
extern "C" fn claim_unretained(obj: Id) -> Id {
    obj
}
pub extern "C" fn retain(obj: Id) -> Id {
    if counted(obj) {
        unsafe { (*header(obj)).refs.fetch_add(1, Relaxed) };
    }
    obj
}

pub extern "C" fn release(obj: Id) {
    if !counted(obj) {
        return;
    }
    if unsafe { (*header(obj)).refs.fetch_sub(1, Release) } == 0 {
        std::sync::atomic::fence(Acquire);
        msg0(obj, sel!("dealloc"));
    }
}

pub fn retain_count(obj: Id) -> usize {
    if !counted(obj) { usize::MAX } else { unsafe { (*header(obj)).refs.load(Relaxed) as usize + 1 } }
}

// ---- autorelease pools ----------------------------------------------------------------------

thread_local! {
    static POOL: std::cell::RefCell<Vec<Id>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub extern "C" fn autorelease(obj: Id) -> Id {
    if counted(obj) {
        POOL.with_borrow_mut(|p| p.push(obj));
    }
    obj
}
pub extern "C" fn pool_push() -> usize {
    POOL.with_borrow(|p| p.len()) + 1
}
pub extern "C" fn pool_pop(token: usize) {
    loop {
        // Releasing may autorelease more objects: pop one at a time.
        let next = POOL.with_borrow_mut(|p| if p.len() >= token { p.pop() } else { None });
        match next {
            Some(obj) => release(obj),
            None => break,
        }
    }
}

// ---- weak references ------------------------------------------------------------------------

static WEAK: Mutex<Option<HashMap<Id, Vec<usize>>>> = Mutex::new(None);

fn weak_add(slot: *mut Id, obj: Id) {
    if !counted(obj) {
        return;
    }
    unsafe { (*header(obj)).flags.fetch_or(HAS_WEAK, Release) };
    WEAK.lock().unwrap().get_or_insert_default().entry(obj).or_default().push(slot as usize);
}
fn weak_remove(slot: *mut Id, obj: Id) {
    if let Some(slots) = WEAK.lock().unwrap().get_or_insert_default().get_mut(&obj) {
        slots.retain(|&s| s != slot as usize);
    }
}
fn clear_weak(obj: Id) {
    if let Some(slots) = WEAK.lock().unwrap().get_or_insert_default().remove(&obj) {
        for s in slots {
            unsafe { *(s as *mut Id) = 0 };
        }
    }
}
extern "C" fn init_weak(slot: *mut Id, obj: Id) -> Id {
    unsafe { *slot = obj };
    weak_add(slot, obj);
    obj
}
extern "C" fn store_weak(slot: *mut Id, obj: Id) -> Id {
    weak_remove(slot, unsafe { *slot });
    init_weak(slot, obj)
}
extern "C" fn load_weak_retained(slot: *mut Id) -> Id {
    let _g = WEAK.lock().unwrap();
    retain(unsafe { *slot })
}
extern "C" fn destroy_weak(slot: *mut Id) {
    weak_remove(slot, unsafe { *slot });
    unsafe { *slot = 0 };
}
extern "C" fn copy_weak(dst: *mut Id, src: *mut Id) {
    let obj = load_weak_retained(src);
    init_weak(dst, obj);
    release(obj);
}
extern "C" fn move_weak(dst: *mut Id, src: *mut Id) {
    copy_weak(dst, src);
    destroy_weak(src);
}

// ---- ARC entry points and properties -------------------------------------------------------

extern "C" fn retain_autorelease(obj: Id) -> Id {
    autorelease(retain(obj))
}
extern "C" fn store_strong(slot: *mut Id, obj: Id) {
    retain(obj);
    let old = unsafe { std::mem::replace(&mut *slot, obj) };
    release(old);
}
extern "C" fn alloc(cls: Id) -> Id {
    msg0(cls, sel!("alloc"))
}
static PROPERTY_LOCK: Mutex<()> = Mutex::new(());
extern "C" fn get_property(obj: Id, _cmd: Sel, offset: isize, atomic: bool) -> Id {
    let slot = (obj as isize + offset) as *const Id;
    if !atomic {
        return unsafe { *slot };
    }
    let _g = PROPERTY_LOCK.lock().unwrap();
    retain_autorelease(unsafe { *slot })
}
fn set_property(obj: Id, offset: isize, value: Id) {
    let slot = (obj as isize + offset) as *mut Id;
    let old = {
        let _g = PROPERTY_LOCK.lock().unwrap();
        unsafe { std::mem::replace(&mut *slot, value) }
    };
    release(old);
}
extern "C" fn set_property_atomic(obj: Id, _cmd: Sel, value: Id, offset: isize) {
    set_property(obj, offset, retain(value));
}
extern "C" fn set_property_atomic_copy(obj: Id, _cmd: Sel, value: Id, offset: isize) {
    set_property(obj, offset, msg0(value, sel!("copy")));
}
extern "C" fn enumeration_mutation(obj: Id) {
    eprintln!("starlight-rt: collection {obj:#x} was mutated while being enumerated");
    std::process::abort()
}

// ---- messaging from Rust --------------------------------------------------------------------

pub fn msg0(obj: Id, sel: Sel) -> Id {
    let f: extern "C" fn(Id, Sel) -> Id = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
    f(obj, sel)
}
pub fn msg1(obj: Id, sel: Sel, a: usize) -> Id {
    let f: extern "C" fn(Id, Sel, usize) -> Id = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
    f(obj, sel, a)
}

// ---- image registration ---------------------------------------------------------------------

/// A section's (address, size) in a mapped image, from its load commands.
pub fn section(header: usize, slide: usize, seg: &[u8], sect: &[u8]) -> (usize, usize) {
    let name_is = |p: usize, want: &[u8]| unsafe {
        let n = std::slice::from_raw_parts(p as *const u8, 16);
        n.starts_with(want) && (want.len() == 16 || n[want.len()] == 0)
    };
    unsafe {
        let ncmds = *((header + 16) as *const u32);
        let mut cmd = header + 32;
        for _ in 0..ncmds {
            let (kind, size) = (*(cmd as *const u32), *((cmd + 4) as *const u32) as usize);
            if kind == 0x19 {
                for i in 0..*((cmd + 64) as *const u32) as usize {
                    let s = cmd + 72 + i * 80;
                    if name_is(s, sect) && name_is(s + 16, seg) {
                        return (*((s + 32) as *const u64) as usize + slide, *((s + 40) as *const u64) as usize);
                    }
                }
            }
            cmd += size;
        }
    }
    (0, 0)
}

fn read<T: Copy>(addr: usize) -> T {
    unsafe { (addr as *const T).read_unaligned() }
}

fn cstr_at(addr: usize) -> String {
    if addr == 0 { String::new() } else { unsafe { CStr::from_ptr(addr as *const c_char) }.to_string_lossy().into_owned() }
}

/// A method_list_t: classic {name, types, imp} entries or relative (32-bit offset) ones.
fn methods_of(list: usize) -> HashMap<Sel, usize> {
    let mut out = HashMap::new();
    if list == 0 {
        return out;
    }
    let (flags, count) = (read::<u32>(list), read::<u32>(list + 4));
    let relative = flags & 0x8000_0000 != 0;
    let entsize = (flags & 0xFFFC) as usize;
    for i in 0..count as usize {
        let m = list + 8 + i * entsize;
        let (sel, imp) = if relative {
            let name_ref = (m as isize + read::<i32>(m) as isize) as usize; // -> a selref
            let imp = (m as isize + 8 + read::<i32>(m + 8) as isize) as usize;
            (read::<usize>(name_ref), imp)
        } else {
            let name = read::<usize>(m);
            (intern(cstr_at(name).as_bytes(), Some(name)), read::<usize>(m + 16))
        };
        out.insert(sel, imp);
    }
    out
}

fn protocols_of(list: usize) -> Vec<String> {
    if list == 0 {
        return Vec::new();
    }
    (0..read::<u64>(list) as usize).map(|i| cstr_at(read::<usize>(read::<usize>(list + 8 + i * 8) + 8))).collect()
}

/// class_ro_t fields we use: (instance size, name, methods, protocols).
fn class_ro(cls: *mut Class) -> (usize, String, usize, usize) {
    let ro = unsafe { (*cls).data } & !7;
    (read::<u32>(ro + 8) as usize, cstr_at(read::<usize>(ro + 24)), read::<usize>(ro + 32), read::<usize>(ro + 40))
}

/// Registers an image's classes, categories and selectors (after binding, before its
/// initializers run): what libobjc's map_images does.
pub fn register_image(header: usize, slide: usize, lo: usize, hi: usize) {
    add_static_range(lo, hi);
    let (selrefs, n) = section(header, slide, b"__DATA", b"__objc_selrefs");
    for i in 0..n / 8 {
        let slot = (selrefs + i * 8) as *mut usize;
        unsafe { *slot = intern(cstr_at(*slot).as_bytes(), Some(*slot)) };
    }

    let (list, n) = section(header, slide, b"__DATA", b"__objc_classlist");
    for i in 0..n / 8 {
        let cls = read::<usize>(list + i * 8) as *mut Class;
        let meta = unsafe { (*cls).isa };
        let (size, name, methods, protocols) = class_ro(cls);
        let (_, _, class_methods, _) = class_ro(meta);
        register(cls, &name, false, size, methods_of(methods), protocols_of(protocols));
        register(meta, &name, true, 0, methods_of(class_methods), Vec::new());
    }

    let (list, n) = section(header, slide, b"__DATA", b"__objc_catlist");
    for i in 0..n / 8 {
        let cat = read::<usize>(list + i * 8);
        let cls = read::<usize>(cat + 8) as *mut Class;
        if cls.is_null() {
            continue; // category on a weak-linked class that is absent
        }
        add_methods(cls, methods_of(read::<usize>(cat + 16)));
        add_methods(unsafe { (*cls).isa }, methods_of(read::<usize>(cat + 24)));
    }
    flush_caches();
}

/// Offset of instance variable `name` in a guest class (or its guest superclasses), from the
/// class_ro_t ivar lists: ivar_t { offset*, name, type, alignment, size }.
pub fn ivar_offset(cls: *mut Class, name: &str) -> Option<isize> {
    let mut c = cls;
    while !c.is_null() {
        let ro = unsafe { (*c).data } & !7;
        let list = if ro != 0 { read::<usize>(ro + 48) } else { 0 };
        if list != 0 {
            let (entsize, count) = (read::<u32>(list) as usize, read::<u32>(list + 4) as usize);
            for i in 0..count {
                let iv = list + 8 + i * entsize;
                if cstr_at(read::<usize>(iv + 8)) == name {
                    return Some(read::<i32>(read::<usize>(iv)) as isize);
                }
            }
        }
        c = unsafe { (*c).superclass };
    }
    None
}

/// Class objects for `_OBJC_CLASS_$_Name` / `_OBJC_METACLASS_$_Name` binds.
pub fn class_symbol(symbol: &str) -> Option<usize> {
    foundation::init();
    if let Some(name) = symbol.strip_prefix("_OBJC_CLASS_$_") {
        return class_named(name).map(|c| c as usize);
    }
    let name = symbol.strip_prefix("_OBJC_METACLASS_$_")?;
    class_named(name).map(|c| unsafe { (*c).isa } as usize)
}

/// A stand-in for a framework class we do not implement yet: an empty NSObject subclass whose
/// missing methods report themselves.
pub fn stub_class_symbol(symbol: &str) -> Option<usize> {
    let meta = symbol.starts_with("_OBJC_METACLASS_$_");
    let name = symbol.strip_prefix("_OBJC_CLASS_$_").or_else(|| symbol.strip_prefix("_OBJC_METACLASS_$_"))?;
    foundation::init();
    let cls = class_named(name).unwrap_or_else(|| {
        if std::env::var("STARLIGHT_UNRESOLVED").is_ok_and(|v| v == "log") {
            eprintln!("stub class {name}");
        }
        define_class(name, class_named("NSObject"), 8, &[], &[])
    });
    Some(if meta { unsafe { (*cls).isa as usize } } else { cls as usize })
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

extern "C" fn sel_register(name: *const std::ffi::c_char) -> Sel {
    if name.is_null() { 0 } else { sel(&unsafe { std::ffi::CStr::from_ptr(name) }.to_string_lossy()) }
}
extern "C" fn get_class(name: *const c_char) -> usize {
    class_named(&unsafe { CStr::from_ptr(name) }.to_string_lossy()).map_or(0, |c| c as usize)
}
extern "C" fn get_isa(obj: Id) -> usize {
    if obj == 0 { 0 } else { unsafe { *(obj as *const usize) } }
}
/// A C string that stays valid, as selectors do.
extern "C" fn object_class_name(obj: Id) -> usize {
    sel(&if obj == 0 { "nil".into() } else { class_name(get_isa(obj) as *mut Class) })
}
extern "C" fn class_from_string(name: Id) -> Id {
    class_named(&foundation::string(name)).map_or(0, |c| c as Id)
}
extern "C" fn is_meta(cls: *mut Class) -> bool {
    is_metaclass(cls)
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    let mut t = table! {
        "_sel_registerName" => sel_register, "_objc_getClass" => get_class, "_object_getClass" => get_isa, "_class_isMetaClass" => is_meta,
        "_object_getClassName" => object_class_name, "_NSClassFromString" => class_from_string,
        "_objc_msgSend" => msgsend::objc_msgSend,
        "_objc_msgSend_stret" => msgsend::objc_msgSend_stret,
        "_objc_msgSendSuper2" => msgsend::objc_msgSendSuper2,
        "_objc_msgSendSuper2_stret" => msgsend::objc_msgSendSuper2_stret,
        "_objc_retain" => retain,
        "_objc_release" => release,
        "_objc_autorelease" => autorelease,
        "_objc_autoreleasePoolPush" => pool_push,
        "_objc_autoreleasePoolPop" => pool_pop,
        "_objc_autoreleaseReturnValue" => autorelease,
        "_objc_retainAutoreleasedReturnValue" => retain,
        "_objc_unsafeClaimAutoreleasedReturnValue" => claim_unretained,
        "_objc_retainAutoreleaseReturnValue" => retain_autorelease,
        "_objc_retainAutorelease" => retain_autorelease,
        "_objc_storeStrong" => store_strong,
        "_objc_alloc" => alloc,
        "_objc_initWeak" => init_weak,
        "_objc_storeWeak" => store_weak,
        "_objc_loadWeakRetained" => load_weak_retained,
        "_objc_destroyWeak" => destroy_weak,
        "_objc_copyWeak" => copy_weak,
        "_objc_moveWeak" => move_weak,
        "_objc_getProperty" => get_property,
        "_objc_setProperty_atomic" => set_property_atomic,
        "_objc_setProperty_atomic_copy" => set_property_atomic_copy,
        "_objc_enumerationMutation" => enumeration_mutation,
    };
    t.push(("__objc_empty_cache", &EMPTY_CACHE as *const EmptyCache as usize));
    t.extend(foundation::symbols());
    t.extend(format::symbols());
    t.extend(collections::symbols());
    t.extend(cf::symbols());
    t.extend(prefs::symbols());
    t.extend(reflect::symbols());
    t.extend(system::symbols());
    t.extend(web::symbols());
    t
}
