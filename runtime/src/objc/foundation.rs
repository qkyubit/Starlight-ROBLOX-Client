//! The root class, strings, autorelease pools and the Blocks runtime: the Foundation
//! pieces every other framework class builds on.

use super::*;
use std::sync::Once;

// ---- NSObject -------------------------------------------------------------------------------

extern "C" fn obj_self(this: Id, _: Sel) -> Id {
    this
}
extern "C" fn obj_dealloc(this: Id, _: Sel) {
    dispose(this)
}
extern "C" fn obj_retain(this: Id, _: Sel) -> Id {
    retain(this)
}
extern "C" fn obj_release(this: Id, _: Sel) {
    release(this)
}
extern "C" fn obj_autorelease(this: Id, _: Sel) -> Id {
    autorelease(this)
}
extern "C" fn obj_retain_count(this: Id, _: Sel) -> usize {
    retain_count(this)
}
extern "C" fn obj_class(this: Id, _: Sel) -> Id {
    isa(this) as Id
}
extern "C" fn obj_superclass(this: Id, _: Sel) -> Id {
    unsafe { (*isa(this)).superclass as Id }
}
fn inherits(mut c: *mut Class, target: *mut Class) -> bool {
    while !c.is_null() {
        if c == target {
            return true;
        }
        c = unsafe { (*c).superclass };
    }
    false
}
extern "C" fn obj_is_kind(this: Id, _: Sel, cls: Id) -> bool {
    inherits(isa(this), cls as *mut Class)
}
extern "C" fn obj_is_member(this: Id, _: Sel, cls: Id) -> bool {
    isa(this) as Id == cls
}
extern "C" fn obj_responds(this: Id, _: Sel, s: Sel) -> bool {
    responds(isa(this), s)
}
/// Protocol objects: protocol_t { isa, name, ... }.
extern "C" fn obj_conforms(this: Id, _: Sel, protocol: Id) -> bool {
    protocol != 0 && conforms_to(isa(this), &cstr_at(read::<usize>(protocol + 8)))
}
extern "C" fn obj_hash(this: Id, _: Sel) -> usize {
    this
}
extern "C" fn obj_is_equal(this: Id, _: Sel, other: Id) -> bool {
    this == other
}
extern "C" fn obj_description(this: Id, _: Sel) -> Id {
    autorelease(nsstring(&format!("<{}: {this:#x}>", class_name(isa(this)))))
}
extern "C" fn obj_copy(this: Id, _: Sel) -> Id {
    msg1(this, sel!("copyWithZone:"), 0)
}
extern "C" fn obj_mutable_copy(this: Id, _: Sel) -> Id {
    msg1(this, sel!("mutableCopyWithZone:"), 0)
}
extern "C" fn obj_perform(this: Id, _: Sel, s: Sel, a: Id, b: Id) -> Id {
    let f: extern "C" fn(Id, Sel, Id, Id) -> Id = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
    f(this, s, a, b)
}
extern "C" fn obj_zero(_: Id, _: Sel) -> usize {
    0
}
extern "C" fn obj_method_for(this: Id, _: Sel, s: Sel) -> usize {
    lookup(this, isa(this), s)
}

extern "C" fn cls_alloc(this: Id, _: Sel) -> Id {
    create_instance(this as *mut Class)
}
extern "C" fn cls_new(this: Id, _: Sel) -> Id {
    msg0(msg0(this, sel!("alloc")), sel!("init"))
}
extern "C" fn cls_superclass(this: Id, _: Sel) -> Id {
    unsafe { (*(this as *mut Class)).superclass as Id }
}
extern "C" fn cls_instances_respond(this: Id, _: Sel, s: Sel) -> bool {
    responds(this as *mut Class, s)
}
extern "C" fn cls_is_subclass(this: Id, _: Sel, other: Id) -> bool {
    inherits(this as *mut Class, other as *mut Class)
}
extern "C" fn cls_conforms(this: Id, _: Sel, protocol: Id) -> bool {
    protocol != 0 && conforms_to(this as *mut Class, &cstr_at(read::<usize>(protocol + 8)))
}
extern "C" fn cls_description(this: Id, _: Sel) -> Id {
    autorelease(nsstring(&class_name(this as *mut Class)))
}
extern "C" fn nothing(_: Id, _: Sel) {}

// ---- strings --------------------------------------------------------------------------------

/// A dynamic string's contents (NSString/NSMutableString instances we create).
pub struct Str {
    pub s: String,
    c: Option<CString>,
}

impl Str {
    pub fn new(s: String) -> Self {
        Str { s, c: None }
    }
}

static CONSTANT_STRING: AtomicUsize = AtomicUsize::new(0);

/// A new NSString holding `s`, retain count 1.
pub fn nsstring(s: &str) -> Id {
    let obj = create_instance(class_named("NSString").unwrap());
    set_state(obj, Str { s: s.to_owned(), c: None });
    obj
}

/// The address of a never-freed `NSString *` variable holding `text`: what an exported
/// `CFStringRef kSomething` constant is.
pub fn string_constant(text: &str) -> usize {
    let obj = nsstring(text);
    unsafe { (*header(obj)).refs.store(isize::MAX / 2, Relaxed) };
    Box::leak(Box::new(obj)) as *const usize as usize
}

/// The contents of any NSString/CFString: constant (`__cfstring` layout) or dynamic.
pub fn string(obj: Id) -> String {
    if obj == 0 {
        return String::new();
    }
    if isa(obj) as usize == CONSTANT_STRING.load(Relaxed) {
        // { isa, flags, chars, length }; flag 0x10 marks UTF-16 contents.
        let (flags, chars, len) = (read::<u32>(obj + 8), read::<usize>(obj + 16), read::<usize>(obj + 24));
        return if flags & 0x10 != 0 {
            String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(chars as *const u16, len) })
        } else {
            String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(chars as *const u8, len) }).into_owned()
        };
    }
    state::<Str>(obj).map_or_else(String::new, |s| s.s.clone())
}

extern "C" fn str_init(this: Id, _: Sel) -> Id {
    set_state(this, Str { s: String::new(), c: None });
    this
}
extern "C" fn str_init_utf8(this: Id, _: Sel, p: *const c_char) -> Id {
    if p.is_null() {
        release(this);
        return 0;
    }
    set_state(this, Str { s: unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned(), c: None });
    this
}
extern "C" fn str_init_string(this: Id, _: Sel, other: Id) -> Id {
    set_state(this, Str { s: string(other), c: None });
    this
}
/// NSStringEncoding: ASCII 1, UTF8 4, ISOLatin1 5, Unicode/UTF16 10, UTF16LE 0x94000100.
extern "C" fn str_init_bytes(this: Id, _: Sel, p: *const u8, n: usize, encoding: usize) -> Id {
    let bytes = if p.is_null() { &[][..] } else { unsafe { std::slice::from_raw_parts(p, n) } };
    let s = match encoding {
        10 | 0x9400_0100 => String::from_utf16_lossy(&bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>()),
        5 | 12 => bytes.iter().map(|&b| b as char).collect(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    };
    set_state(this, Str { s, c: None });
    this
}
/// -stringByExpandingTildeInPath: "~" is the guest's home directory.
extern "C" fn str_expand_tilde(this: Id, _: Sel) -> Id {
    let t = string(this);
    let expanded = match t.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{}{rest}", super::system::home()),
        _ => t,
    };
    autorelease(nsstring(&expanded))
}
/// -stringByStandardizingPath: the home directory filled in, "." and ".." and double slashes taken out.
extern "C" fn str_standard_path(this: Id, cmd: Sel) -> Id {
    let t = string(str_expand_tilde(this, cmd));
    let mut parts: Vec<&str> = Vec::new();
    for part in t.split('/') {
        match part {
            "" | "." => {}
            ".." if t.starts_with('/') => drop(parts.pop()),
            _ => parts.push(part),
        }
    }
    let root = if t.starts_with('/') { "/" } else { "" };
    autorelease(nsstring(&format!("{root}{}", parts.join("/"))))
}
/// -dataUsingEncoding: (UTF-8 for every 8-bit encoding; UTF-16 little-endian for 10).
extern "C" fn str_data_encoding(this: Id, _: Sel, encoding: usize) -> Id {
    let text = string(this);
    let bytes = match encoding {
        10 | 0x9400_0100 => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
        _ => text.into_bytes(),
    };
    autorelease(super::collections::data(bytes))
}
/// -initWithData:encoding: (nil data gives nil, as in Foundation).
extern "C" fn str_init_data(this: Id, s: Sel, data: Id, encoding: usize) -> Id {
    let Some(b) = state::<super::collections::Bytes>(data) else {
        release(this);
        return 0;
    };
    str_init_bytes(this, s, b.0.as_ptr(), b.0.len(), encoding)
}
extern "C" fn str_init_cstring(this: Id, s: Sel, p: *const c_char, _encoding: usize) -> Id {
    str_init_utf8(this, s, p)
}
extern "C" fn str_class_utf8(cls: Id, s: Sel, p: *const c_char) -> Id {
    autorelease(str_init_utf8(create_instance(cls as *mut Class), s, p))
}
extern "C" fn str_class_string(cls: Id, s: Sel, other: Id) -> Id {
    autorelease(str_init_string(create_instance(cls as *mut Class), s, other))
}
extern "C" fn str_class_empty(cls: Id, s: Sel) -> Id {
    autorelease(str_init(create_instance(cls as *mut Class), s))
}
extern "C" fn str_class_cstring(cls: Id, s: Sel, p: *const c_char, _e: usize) -> Id {
    str_class_utf8(cls, s, p)
}
/// A NUL-terminated UTF-8 copy that lives as long as the string.
pub fn utf8_ptr(this: Id) -> *const c_char {
    if isa(this) as usize == CONSTANT_STRING.load(Relaxed) && read::<u32>(this + 8) & 0x10 == 0 {
        return read::<usize>(this + 16) as *const c_char;
    }
    match state::<Str>(this) {
        Some(st) => {
            let c = CString::new(st.s.replace('\0', "")).unwrap();
            st.c.insert(c).as_ptr()
        }
        // Constant UTF-16 strings: convert once and keep it (they live forever too).
        None => CString::new(string(this)).unwrap().into_raw(),
    }
}
extern "C" fn str_utf8(this: Id, _: Sel) -> *const c_char {
    utf8_ptr(this)
}
extern "C" fn str_cstring(this: Id, _: Sel, _encoding: usize) -> *const c_char {
    utf8_ptr(this)
}
extern "C" fn str_length(this: Id, _: Sel) -> usize {
    string(this).encode_utf16().count()
}
extern "C" fn str_char_at(this: Id, _: Sel, i: usize) -> u16 {
    string(this).encode_utf16().nth(i).unwrap_or(0)
}
extern "C" fn str_get_chars(this: Id, _: Sel, out: *mut u16, range: Range) {
    for (i, u) in string(this).encode_utf16().skip(range.location).take(range.length).enumerate() {
        unsafe { *out.add(i) = u };
    }
}
extern "C" fn str_class_chars(_cls: Id, _: Sel, p: *const u16, n: usize) -> Id {
    autorelease(nsstring(&String::from_utf16_lossy(if n > 0 { unsafe { std::slice::from_raw_parts(p, n) } } else { &[] })))
}
extern "C" fn str_equal(this: Id, _: Sel, other: Id) -> bool {
    other != 0 && responds(isa(other), sel!("UTF8String")) && string(this) == string(other)
}
extern "C" fn str_hash(this: Id, _: Sel) -> usize {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    string(this).hash(&mut h);
    h.finish() as usize
}
extern "C" fn str_copy(this: Id, _: Sel, _zone: usize) -> Id {
    if isa(this) == class_named("NSString").unwrap() || isa(this) as usize == CONSTANT_STRING.load(Relaxed) {
        retain(this)
    } else {
        nsstring(&string(this))
    }
}
extern "C" fn str_mutable_copy(this: Id, _: Sel, _zone: usize) -> Id {
    let obj = create_instance(class_named("NSMutableString").unwrap());
    set_state(obj, Str { s: string(this), c: None });
    obj
}
extern "C" fn str_has_prefix(this: Id, _: Sel, other: Id) -> bool {
    string(this).starts_with(&string(other))
}
extern "C" fn str_has_suffix(this: Id, _: Sel, other: Id) -> bool {
    string(this).ends_with(&string(other))
}
extern "C" fn str_contains(this: Id, _: Sel, other: Id) -> bool {
    string(this).contains(&string(other))
}
extern "C" fn str_append(this: Id, _: Sel, other: Id) -> Id {
    autorelease(nsstring(&(string(this) + &string(other))))
}
extern "C" fn str_lower(this: Id, _: Sel) -> Id {
    autorelease(nsstring(&string(this).to_lowercase()))
}
extern "C" fn str_upper(this: Id, _: Sel) -> Id {
    autorelease(nsstring(&string(this).to_uppercase()))
}
fn leading_number(s: &str) -> f64 {
    let t = s.trim_start();
    let end = t.char_indices().take_while(|&(i, c)| c.is_ascii_digit() || c == '.' || (i == 0 && (c == '-' || c == '+'))).count();
    t[..end].parse().unwrap_or(0.0)
}
extern "C" fn str_int(this: Id, _: Sel) -> i64 {
    leading_number(&string(this)) as i64
}
extern "C" fn str_double(this: Id, _: Sel) -> f64 {
    leading_number(&string(this))
}
extern "C" fn str_float(this: Id, _: Sel) -> f32 {
    leading_number(&string(this)) as f32
}
extern "C" fn str_bool(this: Id, _: Sel) -> bool {
    let s = string(this);
    let t = s.trim_start();
    t.starts_with(['Y', 'y', 'T', 't']) || leading_number(t) != 0.0
}
/// NSComparisonResult: -1, 0, 1.
extern "C" fn str_compare(this: Id, _: Sel, other: Id) -> isize {
    string(this).cmp(&string(other)) as isize
}
/// UTF-16 unit range of `this` as a new string (NSString indices count UTF-16 units).
fn utf16_slice(this: Id, start: usize, end: usize) -> Id {
    let units: Vec<u16> = string(this).encode_utf16().collect();
    let (a, b) = (start.min(units.len()), end.min(units.len()));
    autorelease(nsstring(&String::from_utf16_lossy(&units[a..b.max(a)])))
}
extern "C" fn str_substring_from(this: Id, _: Sel, i: usize) -> Id {
    utf16_slice(this, i, usize::MAX)
}
extern "C" fn str_substring_to(this: Id, _: Sel, i: usize) -> Id {
    utf16_slice(this, 0, i)
}
extern "C" fn str_substring_range(this: Id, _: Sel, r: Range) -> Id {
    utf16_slice(this, r.location, r.location.saturating_add(r.length))
}
extern "C" fn str_replacing(this: Id, _: Sel, target: Id, replacement: Id) -> Id {
    let (text, t) = (string(this), string(target));
    autorelease(nsstring(&if t.is_empty() { text } else { text.replace(&t, &string(replacement)) }))
}
extern "C" fn str_components(this: Id, _: Sel, separator: Id) -> Id {
    let (text, sep) = (string(this), string(separator));
    let parts: Vec<Id> = if sep.is_empty() { vec![nsstring(&text)] } else { text.split(sep.as_str()).map(nsstring).collect() };
    let list = autorelease(super::collections::array(parts.clone()));
    parts.into_iter().for_each(|o| release(o));
    list
}
extern "C" fn str_compare_nocase(this: Id, _: Sel, other: Id) -> isize {
    string(this).to_lowercase().cmp(&string(other).to_lowercase()) as isize
}
extern "C" fn str_append_path(this: Id, _: Sel, other: Id) -> Id {
    let p = std::path::Path::new(&string(this)).join(string(other));
    autorelease(nsstring(&p.to_string_lossy()))
}
extern "C" fn str_last_path(this: Id, _: Sel) -> Id {
    let s = string(this);
    autorelease(nsstring(s.trim_end_matches('/').rsplit('/').next().unwrap_or("")))
}
extern "C" fn str_delete_last_path(this: Id, _: Sel) -> Id {
    let s = string(this);
    let parent = std::path::Path::new(&s).parent().map_or(String::new(), |p| p.to_string_lossy().into_owned());
    autorelease(nsstring(&parent))
}
extern "C" fn str_delete_extension(this: Id, _: Sel) -> Id {
    let s = string(this);
    let p = std::path::Path::new(&s);
    let out = match (p.extension(), p.file_name()) {
        (Some(e), Some(_)) => s[..s.len() - e.len() - 1].to_owned(),
        _ => s.clone(),
    };
    autorelease(nsstring(&out))
}
extern "C" fn str_path_extension(this: Id, _: Sel) -> Id {
    let s = string(this);
    autorelease(nsstring(std::path::Path::new(&s).extension().map_or("", |e| e.to_str().unwrap_or(""))))
}
#[repr(C)]
pub struct Range {
    pub location: usize,
    pub length: usize,
}
/// NSRange in UTF-16 units; NSNotFound (isize::MAX) when absent.
extern "C" fn str_range_of(this: Id, _: Sel, other: Id) -> Range {
    let (s, needle) = (string(this), string(other));
    match s.find(&needle) {
        Some(i) => Range { location: s[..i].encode_utf16().count(), length: needle.encode_utf16().count() },
        None => Range { location: isize::MAX as usize, length: 0 },
    }
}
extern "C" fn mstr_append(this: Id, _: Sel, other: Id) {
    let add = string(other);
    if let Some(st) = state::<Str>(this) {
        st.s.push_str(&add);
    }
}
extern "C" fn mstr_set(this: Id, _: Sel, other: Id) {
    let new = string(other);
    if let Some(st) = state::<Str>(this) {
        st.s = new;
    }
}

// ---- autorelease pools ----------------------------------------------------------------------

struct PoolToken(usize);
extern "C" fn pool_init(this: Id, _: Sel) -> Id {
    set_state(this, PoolToken(pool_push()));
    this
}
extern "C" fn pool_drain(this: Id, _: Sel) {
    if let Some(t) = state::<PoolToken>(this) {
        pool_pop(t.0);
    }
    dispose(this);
}
extern "C" fn pool_add(_cls: Id, _: Sel, obj: Id) {
    autorelease(obj);
}

// ---- Blocks ---------------------------------------------------------------------------------

const BLOCK_NEEDS_FREE: i32 = 1 << 24;
const BLOCK_HAS_COPY_DISPOSE: i32 = 1 << 25;
static STACK_BLOCK: AtomicUsize = AtomicUsize::new(0);
static MALLOC_BLOCK: AtomicUsize = AtomicUsize::new(0);

/// Block layout: { isa, flags:i32, reserved:i32, invoke, descriptor }; descriptor:
/// { reserved, size, [copy_helper, dispose_helper] }.
fn block_helper(block: Id, index: usize) -> Option<extern "C" fn(Id, Id)> {
    if read::<i32>(block + 8) & BLOCK_HAS_COPY_DISPOSE == 0 {
        return None;
    }
    let f = read::<usize>(read::<usize>(block + 24) + 16 + index * 8);
    (f != 0).then(|| unsafe { std::mem::transmute::<usize, extern "C" fn(Id, Id)>(f) })
}

/// A heap block whose invoke is a Rust function, with one word of captured data at +32
/// (read it with `block_data`). Returned with a retain count of one.
pub fn rust_block(invoke: usize, captured: usize) -> Id {
    #[repr(C)]
    struct Descriptor {
        reserved: usize,
        size: usize,
    }
    static DESCRIPTOR: Descriptor = Descriptor { reserved: 0, size: 40 };
    let b = alloc_raw(40);
    unsafe {
        *(b as *mut usize) = MALLOC_BLOCK.load(Relaxed);
        *((b + 8) as *mut i32) = BLOCK_NEEDS_FREE | 2;
        *((b + 16) as *mut usize) = invoke;
        *((b + 24) as *mut usize) = &DESCRIPTOR as *const Descriptor as usize;
        *((b + 32) as *mut usize) = captured;
    }
    b
}
pub fn block_data(block: Id) -> &'static mut usize {
    unsafe { &mut *((block + 32) as *mut usize) }
}
/// A block's invoke function, to call with the block as its first argument.
pub fn block_invoke(block: Id) -> usize {
    read::<usize>(block + 16)
}

pub extern "C" fn block_copy(block: Id) -> Id {
    if block == 0 {
        return 0;
    }
    if isa(block) as usize != STACK_BLOCK.load(Relaxed) {
        return retain(block); // global (static) or already on the heap
    }
    let size = read::<usize>(read::<usize>(block + 24) + 8);
    let copy = alloc_raw(size);
    unsafe {
        std::ptr::copy_nonoverlapping(block as *const u8, copy as *mut u8, size);
        *(copy as *mut usize) = MALLOC_BLOCK.load(Relaxed);
        *((copy + 8) as *mut i32) |= BLOCK_NEEDS_FREE | 2;
    }
    if let Some(helper) = block_helper(copy, 0) {
        helper(copy, block);
    }
    copy
}
pub extern "C" fn block_release(block: Id) {
    if block != 0 && isa(block) as usize == MALLOC_BLOCK.load(Relaxed) {
        release(block);
    }
}
extern "C" fn malloc_block_dealloc(this: Id, _: Sel) {
    if let Some(helper) = block_helper(this, 1) {
        let dispose_helper: extern "C" fn(Id) = unsafe { std::mem::transmute(helper) };
        dispose_helper(this);
    }
    dispose(this);
}
extern "C" fn block_copy_method(this: Id, _: Sel) -> Id {
    block_copy(this)
}

const FIELD_IS_OBJECT: i32 = 3;
const FIELD_IS_BLOCK: i32 = 7;
const FIELD_IS_BYREF: i32 = 8;
const FIELD_IS_WEAK: i32 = 16;
const BYREF_CALLER: i32 = 128;
const BYREF_HAS_COPY_DISPOSE: i32 = 1 << 25;
const REFCOUNT_MASK: i32 = 0xfffe;

/// __block variable: { isa, forwarding, flags:i32, size:i32, [keep, destroy], ... }.
fn byref_copy(src: Id) -> Id {
    let fwd = read::<usize>(src + 8);
    let flags = read::<i32>(fwd + 16);
    if flags & REFCOUNT_MASK != 0 {
        // Already on the heap: one more reference.
        unsafe { *((fwd + 16) as *mut i32) += 2 };
        return fwd;
    }
    let size = read::<i32>(src + 20) as usize;
    let copy = unsafe { libc::malloc(size) } as usize;
    unsafe {
        std::ptr::copy_nonoverlapping(src as *const u8, copy as *mut u8, size);
        *((copy + 8) as *mut usize) = copy;
        *((src + 8) as *mut usize) = copy;
        *((copy + 16) as *mut i32) = (flags & !REFCOUNT_MASK) | BLOCK_NEEDS_FREE | 4;
        if flags & BYREF_HAS_COPY_DISPOSE != 0 {
            let keep: extern "C" fn(Id, Id) = std::mem::transmute(read::<usize>(src + 24));
            keep(copy, src);
        }
    }
    copy
}
fn byref_release(byref: Id) {
    let b = read::<usize>(byref + 8);
    let flags = read::<i32>(b + 16);
    if flags & BLOCK_NEEDS_FREE == 0 {
        return;
    }
    let left = unsafe {
        *((b + 16) as *mut i32) -= 2;
        read::<i32>(b + 16) & REFCOUNT_MASK
    };
    if left == 0 {
        if flags & BYREF_HAS_COPY_DISPOSE != 0 {
            let destroy: extern "C" fn(Id) = unsafe { std::mem::transmute(read::<usize>(b + 32)) };
            destroy(b);
        }
        unsafe { libc::free(b as *mut c_void) };
    }
}
extern "C" fn block_object_assign(dst: *mut Id, obj: Id, flags: i32) {
    let v = if flags & BYREF_CALLER != 0 {
        obj
    } else if flags & FIELD_IS_BYREF != 0 {
        byref_copy(obj)
    } else if flags & FIELD_IS_BLOCK == FIELD_IS_BLOCK {
        block_copy(obj)
    } else if flags & FIELD_IS_WEAK != 0 {
        obj
    } else if flags & FIELD_IS_OBJECT != 0 {
        retain(obj)
    } else {
        obj
    };
    unsafe { *dst = v };
}
extern "C" fn block_object_dispose(obj: Id, flags: i32) {
    if flags & BYREF_CALLER != 0 || flags & FIELD_IS_WEAK != 0 && flags & FIELD_IS_BYREF == 0 {
        return;
    }
    if flags & FIELD_IS_BYREF != 0 {
        byref_release(obj);
    } else if flags & FIELD_IS_BLOCK == FIELD_IS_BLOCK {
        block_release(obj);
    } else if flags & FIELD_IS_OBJECT != 0 {
        release(obj);
    }
}

// ---- class setup ----------------------------------------------------------------------------

macro_rules! m {
    ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] };
}

/// Defines the Foundation base classes (once, on first use).
pub fn init() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let object = define_class(
            "NSObject",
            None,
            8,
            m! {
                "init" => obj_self, "self" => obj_self, "dealloc" => obj_dealloc, "retain" => obj_retain,
                "release" => obj_release, "autorelease" => obj_autorelease, "retainCount" => obj_retain_count,
                "class" => obj_class, "superclass" => obj_superclass, "isKindOfClass:" => obj_is_kind,
                "isMemberOfClass:" => obj_is_member, "respondsToSelector:" => obj_responds,
                "conformsToProtocol:" => obj_conforms, "hash" => obj_hash, "isEqual:" => obj_is_equal,
                "description" => obj_description, "debugDescription" => obj_description, "copy" => obj_copy,
                "mutableCopy" => obj_mutable_copy, "performSelector:" => obj_perform,
                "performSelector:withObject:" => obj_perform, "performSelector:withObject:withObject:" => obj_perform,
                "zone" => obj_zero, "isProxy" => obj_zero, "methodForSelector:" => obj_method_for,
            },
            m! {
                "alloc" => cls_alloc, "allocWithZone:" => cls_alloc, "new" => cls_new, "class" => obj_self,
                "superclass" => cls_superclass, "instancesRespondToSelector:" => cls_instances_respond,
                "isSubclassOfClass:" => cls_is_subclass, "conformsToProtocol:" => cls_conforms,
                "description" => cls_description, "initialize" => nothing, "load" => nothing,
            },
        );
        let string_methods = m! {
            "init" => str_init, "initWithUTF8String:" => str_init_utf8, "initWithString:" => str_init_string,
            "initWithCString:encoding:" => str_init_cstring, "UTF8String" => str_utf8,
            "initWithBytes:length:encoding:" => str_init_bytes, "initWithData:encoding:" => str_init_data,
            "dataUsingEncoding:" => str_data_encoding,
            "cStringUsingEncoding:" => str_cstring, "fileSystemRepresentation" => str_utf8, "length" => str_length,
            "characterAtIndex:" => str_char_at, "getCharacters:range:" => str_get_chars, "isEqualToString:" => str_equal, "isEqual:" => str_equal,
            "hash" => str_hash, "copyWithZone:" => str_copy, "mutableCopyWithZone:" => str_mutable_copy,
            "description" => obj_self, "hasPrefix:" => str_has_prefix, "hasSuffix:" => str_has_suffix,
            "containsString:" => str_contains, "stringByAppendingString:" => str_append,
            "lowercaseString" => str_lower, "uppercaseString" => str_upper, "intValue" => str_int,
            "integerValue" => str_int, "longLongValue" => str_int, "doubleValue" => str_double,
            "floatValue" => str_float, "boolValue" => str_bool, "compare:" => str_compare, "caseInsensitiveCompare:" => str_compare_nocase,
            "componentsSeparatedByString:" => str_components, "substringFromIndex:" => str_substring_from,
            "substringToIndex:" => str_substring_to, "substringWithRange:" => str_substring_range,
            "stringByReplacingOccurrencesOfString:withString:" => str_replacing,
            "stringByAppendingPathComponent:" => str_append_path, "lastPathComponent" => str_last_path,
            "stringByDeletingLastPathComponent" => str_delete_last_path, "pathExtension" => str_path_extension,
            "stringByDeletingPathExtension" => str_delete_extension, "stringByExpandingTildeInPath" => str_expand_tilde, "stringByStandardizingPath" => str_standard_path,
            "rangeOfString:" => str_range_of,
        };
        let string_class_methods = m! {
            "stringWithUTF8String:" => str_class_utf8, "stringWithString:" => str_class_string,
            "stringWithCharacters:length:" => str_class_chars, "string" => str_class_empty, "stringWithCString:encoding:" => str_class_cstring,
        };
        let string = define_class("NSString", Some(object), 8, string_methods, string_class_methods);
        define_class("NSMutableString", Some(string), 8, m! { "appendString:" => mstr_append, "setString:" => mstr_set }, &[]);
        let constant = define_class("__NSCFConstantString", Some(string), 32, &[], &[]);
        CONSTANT_STRING.store(constant as usize, Relaxed);

        define_class("NSAutoreleasePool", Some(object), 8, m! { "init" => pool_init, "drain" => pool_drain, "release" => pool_drain }, m! { "addObject:" => pool_add });

        let block = define_class("NSBlock", Some(object), 32, m! { "copy" => block_copy_method, "copyWithZone:" => block_copy_method }, &[]);
        define_class("__NSGlobalBlock__", Some(block), 32, &[], &[]);
        STACK_BLOCK.store(define_class("__NSStackBlock__", Some(block), 32, &[], &[]) as usize, Relaxed);
        MALLOC_BLOCK.store(define_class("__NSMallocBlock__", Some(block), 32, m! { "dealloc" => malloc_block_dealloc }, &[]) as usize, Relaxed);
        super::format::install();
        super::collections::install();
        super::system::install();
        super::web::install();
        crate::shims::dispatch::install();
        crate::appkit::install();
    });
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    init();
    let class = |n: &str| class_named(n).unwrap() as usize;
    let mut t = table! {
        "_objc_retainBlock" => block_copy,
        "__Block_copy" => block_copy,
        "__Block_release" => block_release,
        "__Block_object_assign" => block_object_assign,
        "__Block_object_dispose" => block_object_dispose,
    };
    t.extend([
        ("___CFConstantStringClassReference", class("__NSCFConstantString")),
        ("__NSConcreteGlobalBlock", class("__NSGlobalBlock__")),
        ("__NSConcreteStackBlock", class("__NSStackBlock__")),
        ("__NSConcreteMallocBlock", class("__NSMallocBlock__")),
    ]);
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messaging_strings_refcounts() {
        init();
        let ns = class_named("NSString").unwrap() as Id;
        let pool = pool_push();
        let s = msg1(ns, sel!("stringWithUTF8String:"), c"héllo".as_ptr() as usize);
        assert_eq!(string(s), "héllo");
        assert_eq!(msg0(s, sel!("length")), 5, "UTF-16 length");
        let upper = msg0(s, sel!("uppercaseString"));
        assert_eq!(string(upper), "HÉLLO");
        // Second send hits the cache; the result must match.
        assert_eq!(msg0(s, sel!("length")), 5);
        assert!(msg1(s, sel!("isKindOfClass:"), class_named("NSObject").unwrap() as usize) != 0);
        // super: NSString -description is self; NSObject's would be "<NSString: ...>".
        let sup = [s, ns];
        let f: extern "C" fn(*const [usize; 2], Sel) -> Id = unsafe { std::mem::transmute(msgsend::objc_msgSendSuper2 as *const ()) };
        assert!(string(f(&sup, sel!("description"))).starts_with("<NSString: "));

        // retain/release: one extra retain survives the pool.
        retain(s);
        pool_pop(pool);
        assert_eq!(retain_count(s), 1);
        release(s);

        // Weak reference zeroed on dealloc.
        let obj = msg0(msg0(class_named("NSObject").unwrap() as Id, sel!("alloc")), sel!("init"));
        let mut slot = 0usize;
        init_weak(&mut slot, obj);
        assert_eq!(slot, obj);
        release(obj);
        assert_eq!(slot, 0, "weak slot cleared");
    }
}
