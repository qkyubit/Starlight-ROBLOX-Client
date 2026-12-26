//! Values and collections (NSNumber, NSData, NSDate, NSArray, NSDictionary, NSSet) and the
//! CoreFoundation functions over them. Toll-free bridged as on macOS: a CFArrayRef *is* an
//! NSArray*, a CFStringRef an NSString*, so CFRetain is objc_retain.

use super::foundation::{Str, nsstring, string, utf8_ptr};
use super::*;

pub fn equal(a: Id, b: Id) -> bool {
    a == b || (a != 0 && b != 0 && msg1(a, sel!("isEqual:"), b) & 0xFF != 0)
}

fn new_of(class: &str) -> Id {
    create_instance(class_named(class).unwrap())
}

// ---- NSNumber -------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
pub enum Num {
    Int(i64),
    Float(f64),
    Bool(bool),
}
impl Num {
    pub fn into_f64(self) -> f64 {
        self.f()
    }
    fn i(self) -> i64 {
        match self {
            Num::Int(v) => v,
            Num::Float(v) => v as i64,
            Num::Bool(v) => v as i64,
        }
    }
    fn f(self) -> f64 {
        match self {
            Num::Int(v) => v as f64,
            Num::Float(v) => v,
            Num::Bool(v) => v as i64 as f64,
        }
    }
}

pub fn number(n: Num) -> Id {
    let obj = new_of(if matches!(n, Num::Bool(_)) { "__NSCFBoolean" } else { "NSNumber" });
    set_state(obj, n);
    obj
}
pub fn num(obj: Id) -> Num {
    state::<Num>(obj).copied().unwrap_or(Num::Int(0))
}

macro_rules! number_ctor {
    ($($name:ident($t:ty) => $make:expr;)*) => {$(
        extern "C" fn $name(_cls: Id, _: Sel, v: $t) -> Id {
            #[allow(clippy::redundant_closure_call)]
            autorelease(number(($make)(v)))
        }
    )*};
}
number_ctor! {
    num_int(i32) => |v: i32| Num::Int(v as i64);
    num_uint(u32) => |v: u32| Num::Int(v as i64);
    num_long(i64) => Num::Int;
    num_ulong(u64) => |v: u64| Num::Int(v as i64);
    num_bool(bool) => Num::Bool;
    num_double(f64) => Num::Float;
    num_float(f32) => |v: f32| Num::Float(v as f64);
}
extern "C" fn num_init_long(this: Id, _: Sel, v: i64) -> Id {
    set_state(this, Num::Int(v));
    this
}
extern "C" fn num_init_double(this: Id, _: Sel, v: f64) -> Id {
    set_state(this, Num::Float(v));
    this
}
extern "C" fn num_init_bool(this: Id, _: Sel, v: bool) -> Id {
    set_state(this, Num::Bool(v));
    this
}
extern "C" fn num_i(this: Id, _: Sel) -> i64 {
    num(this).i()
}
extern "C" fn num_f64(this: Id, _: Sel) -> f64 {
    num(this).f()
}
extern "C" fn num_f32(this: Id, _: Sel) -> f32 {
    num(this).f() as f32
}
extern "C" fn num_bool_value(this: Id, _: Sel) -> bool {
    num(this).f() != 0.0
}
extern "C" fn num_string(this: Id, _: Sel) -> Id {
    let text = match num(this) {
        Num::Int(v) => v.to_string(),
        Num::Float(v) => v.to_string(),
        Num::Bool(v) => (v as i32).to_string(),
    };
    autorelease(nsstring(&text))
}
extern "C" fn num_equal(this: Id, _: Sel, other: Id) -> bool {
    other != 0 && state::<Num>(other).is_some() && num(this).f() == num(other).f()
}
extern "C" fn num_hash(this: Id, _: Sel) -> usize {
    num(this).i() as usize
}
extern "C" fn num_compare(this: Id, _: Sel, other: Id) -> isize {
    num(this).f().partial_cmp(&num(other).f()).map_or(0, |o| o as isize)
}
extern "C" fn num_objc_type(this: Id, _: Sel) -> *const c_char {
    match num(this) {
        Num::Int(_) => c"q".as_ptr(),
        Num::Float(_) => c"d".as_ptr(),
        Num::Bool(_) => c"c".as_ptr(),
    }
}

// ---- NSData / NSDate ------------------------------------------------------------------------

pub struct Bytes(pub Vec<u8>);

pub fn data(bytes: Vec<u8>) -> Id {
    let obj = new_of("NSData");
    set_state(obj, Bytes(bytes));
    obj
}
pub fn bytes_of(obj: Id) -> &'static [u8] {
    state::<Bytes>(obj).map_or(&[], |b| b.0.as_slice())
}
extern "C" fn data_with_bytes(_cls: Id, _: Sel, p: *const u8, n: usize) -> Id {
    let v = if p.is_null() { Vec::new() } else { unsafe { std::slice::from_raw_parts(p, n) }.to_vec() };
    autorelease(data(v))
}
extern "C" fn data_init_bytes(this: Id, _: Sel, p: *const u8, n: usize) -> Id {
    let v = if p.is_null() { Vec::new() } else { unsafe { std::slice::from_raw_parts(p, n) }.to_vec() };
    set_state(this, Bytes(v));
    this
}
extern "C" fn data_empty(_cls: Id, _: Sel) -> Id {
    autorelease(data(Vec::new()))
}
extern "C" fn data_with_file(_cls: Id, _: Sel, path: Id) -> Id {
    std::fs::read(string(path)).map_or(0, |v| autorelease(data(v)))
}
extern "C" fn data_bytes(this: Id, _: Sel) -> *const u8 {
    bytes_of(this).as_ptr()
}
extern "C" fn data_length(this: Id, _: Sel) -> usize {
    bytes_of(this).len()
}
extern "C" fn data_write(this: Id, _: Sel, path: Id, _atomically: bool) -> bool {
    std::fs::write(string(path), bytes_of(this)).is_ok()
}

/// Seconds since 1970.
pub struct Date(pub f64);
fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}
/// NSDate's reference date (2001-01-01) in Unix time.
const REFERENCE: f64 = 978_307_200.0;
/// Autoreleased, unlike `data`, `array` and the like: who hands ownership on (`…Create…`, the property list reader) retains it.
pub fn date(t: f64) -> Id {
    let obj = new_of("NSDate");
    set_state(obj, Date(t));
    autorelease(obj)
}
pub fn date_of(obj: Id) -> f64 {
    state::<Date>(obj).map_or(0.0, |d| d.0)
}
/// NSComparisonResult: -1 ascending, 0 same, 1 descending.
extern "C" fn date_compare(this: Id, _: Sel, other: Id) -> isize {
    date_of(this).total_cmp(&date_of(other)) as isize
}
extern "C" fn date_now(_cls: Id, _: Sel) -> Id {
    date(now())
}
extern "C" fn date_adding(this: Id, _: Sel, dt: f64) -> Id {
    date(date_of(this) + dt)
}
extern "C" fn date_since_1970(_cls: Id, _: Sel, t: f64) -> Id {
    date(t)
}
extern "C" fn date_since_now(_cls: Id, _: Sel, dt: f64) -> Id {
    date(now() + dt)
}
extern "C" fn date_future(_cls: Id, _: Sel) -> Id {
    date(REFERENCE + 63_113_904_000.0)
}
extern "C" fn date_past(_cls: Id, _: Sel) -> Id {
    date(REFERENCE - 63_114_076_800.0)
}
extern "C" fn date_1970(this: Id, _: Sel) -> f64 {
    date_of(this)
}
extern "C" fn date_interval_now(this: Id, _: Sel) -> f64 {
    date_of(this) - now()
}
extern "C" fn date_interval_ref(this: Id, _: Sel) -> f64 {
    date_of(this) - REFERENCE
}
extern "C" fn date_class_interval_ref(_cls: Id, _: Sel) -> f64 {
    now() - REFERENCE
}

// ---- NSArray / NSSet ------------------------------------------------------------------------

/// Array and set contents; `objects` is false for CF arrays made with NULL callbacks.
pub struct List {
    pub items: Vec<Id>,
    objects: bool,
    mutations: u64,
}

pub fn array_from(items: Vec<Id>, class: &str) -> Id {
    for &i in &items {
        retain(i);
    }
    let obj = new_of(class);
    set_state(obj, List { items, objects: true, mutations: 0 });
    obj
}
/// The comparator returns NSComparisonResult: -1, 0 or 1 (as an NSInteger).
extern "C" fn arr_sorted_by(this: Id, _: Sel, cmp: Sel) -> Id {
    let mut v = items(this).clone();
    v.sort_by(|&a, &b| (msg1(a, cmp, b) as isize).cmp(&0));
    autorelease(array(v))
}
pub fn array(items: Vec<Id>) -> Id {
    array_from(items, "NSArray")
}
pub fn items(obj: Id) -> &'static mut Vec<Id> {
    static mut EMPTY: Vec<Id> = Vec::new();
    match state::<List>(obj) {
        Some(l) => &mut l.items,
        #[allow(static_mut_refs)]
        None => unsafe { &mut EMPTY },
    }
}
extern "C" fn list_dealloc(this: Id, _: Sel) {
    if let Some(l) = state::<List>(this)
        && l.objects
    {
        l.items.drain(..).for_each(|o| release(o));
    }
    dispose(this);
}
fn class_list(cls: Id, v: Vec<Id>) -> Id {
    let name = class_name(cls as *mut Class);
    autorelease(array_from(v, &name))
}
extern "C" fn arr_empty(cls: Id, _: Sel) -> Id {
    class_list(cls, Vec::new())
}
extern "C" fn arr_with_object(cls: Id, _: Sel, o: Id) -> Id {
    class_list(cls, vec![o])
}
extern "C" fn arr_with_objects_count(cls: Id, _: Sel, p: *const Id, n: usize) -> Id {
    class_list(cls, unsafe { std::slice::from_raw_parts(p, n) }.to_vec())
}
extern "C" fn arr_with_array(cls: Id, _: Sel, other: Id) -> Id {
    class_list(cls, items(other).clone())
}
extern "C" fn arr_init(this: Id, _: Sel) -> Id {
    set_state(this, List { items: Vec::new(), objects: true, mutations: 0 });
    this
}
extern "C" fn arr_init_capacity(this: Id, s: Sel, _n: usize) -> Id {
    arr_init(this, s)
}
extern "C" fn arr_init_objects_count(this: Id, _: Sel, p: *const Id, n: usize) -> Id {
    let v = unsafe { std::slice::from_raw_parts(p, n) }.to_vec();
    v.iter().for_each(|&i| {
        retain(i);
    });
    set_state(this, List { items: v, objects: true, mutations: 0 });
    this
}
extern "C" fn arr_init_array(this: Id, s: Sel, other: Id) -> Id {
    let v = items(other).clone();
    arr_init_objects_count(this, s, v.as_ptr(), v.len())
}
extern "C" fn arr_capacity(cls: Id, _: Sel, _n: usize) -> Id {
    class_list(cls, Vec::new())
}
extern "C" fn arr_count(this: Id, _: Sel) -> usize {
    items(this).len()
}
extern "C" fn arr_at(this: Id, _: Sel, i: usize) -> Id {
    match items(this).get(i) {
        Some(&o) => o,
        None => {
            eprintln!("starlight-rt: -[NSArray objectAtIndex:]: index {i} beyond bounds");
            std::process::abort()
        }
    }
}
extern "C" fn arr_first(this: Id, _: Sel) -> Id {
    items(this).first().copied().unwrap_or(0)
}
extern "C" fn arr_last(this: Id, _: Sel) -> Id {
    items(this).last().copied().unwrap_or(0)
}
extern "C" fn arr_contains(this: Id, _: Sel, o: Id) -> bool {
    items(this).iter().any(|&i| equal(i, o))
}
extern "C" fn arr_index_of(this: Id, _: Sel, o: Id) -> usize {
    items(this).iter().position(|&i| equal(i, o)).unwrap_or(isize::MAX as usize)
}
extern "C" fn arr_all_objects(this: Id, _: Sel) -> Id {
    autorelease(array(items(this).clone()))
}
extern "C" fn arr_joined(this: Id, _: Sel, sep: Id) -> Id {
    let parts: Vec<String> = items(this).iter().map(|&o| string(msg0(o, sel!("description")))).collect();
    autorelease(nsstring(&parts.join(&string(sep))))
}
extern "C" fn arr_copy(this: Id, _: Sel, _z: usize) -> Id {
    array(items(this).clone())
}
extern "C" fn arr_mutable_copy(this: Id, _: Sel, _z: usize) -> Id {
    array_from(items(this).clone(), "NSMutableArray")
}
extern "C" fn arr_description(this: Id, _: Sel) -> Id {
    let parts: Vec<String> = items(this).iter().map(|&o| format!("    {}", string(msg0(o, sel!("description"))))).collect();
    autorelease(nsstring(&format!("(\n{}\n)", parts.join(",\n"))))
}
/// NSFastEnumerationState { state, itemsPtr, mutationsPtr, extra[5] }: hand out the whole
/// buffer in one batch.
extern "C" fn arr_enumerate(this: Id, _: Sel, st: *mut [usize; 8], _buf: *mut Id, _len: usize) -> usize {
    let Some(l) = state::<List>(this) else { return 0 };
    unsafe {
        if (*st)[0] != 0 {
            return 0;
        }
        (*st)[0] = 1;
        (*st)[1] = l.items.as_ptr() as usize;
        (*st)[2] = &raw mut l.mutations as usize;
    }
    l.items.len()
}
fn mutate(this: Id, f: impl FnOnce(&mut Vec<Id>)) {
    if let Some(l) = state::<List>(this) {
        l.mutations += 1;
        f(&mut l.items);
    }
}
extern "C" fn marr_add(this: Id, _: Sel, o: Id) {
    mutate(this, |v| v.push(retain(o)));
}
extern "C" fn marr_insert(this: Id, _: Sel, o: Id, i: usize) {
    mutate(this, |v| v.insert(i.min(v.len()), retain(o)));
}
extern "C" fn marr_remove_at(this: Id, _: Sel, i: usize) {
    mutate(this, |v| {
        if i < v.len() {
            release(v.remove(i));
        }
    });
}
extern "C" fn marr_remove_object(this: Id, _: Sel, o: Id) {
    mutate(this, |v| {
        let (gone, keep): (Vec<Id>, Vec<Id>) = v.drain(..).partition(|&i| equal(i, o));
        *v = keep;
        gone.into_iter().for_each(|o| release(o));
    });
}
extern "C" fn marr_remove_all(this: Id, _: Sel) {
    mutate(this, |v| v.drain(..).for_each(|o| release(o)));
}
extern "C" fn marr_remove_last(this: Id, _: Sel) {
    mutate(this, |v| {
        if let Some(o) = v.pop() {
            release(o);
        }
    });
}
extern "C" fn marr_replace(this: Id, _: Sel, i: usize, o: Id) {
    mutate(this, |v| {
        if i < v.len() {
            release(std::mem::replace(&mut v[i], retain(o)));
        } else if i == v.len() {
            v.push(retain(o));
        }
    });
}
extern "C" fn marr_set_at(this: Id, s: Sel, o: Id, i: usize) {
    marr_replace(this, s, i, o)
}
extern "C" fn marr_add_array(this: Id, _: Sel, other: Id) {
    let add = items(other).clone();
    mutate(this, |v| v.extend(add.into_iter().map(|o| retain(o))));
}
extern "C" fn set_add(this: Id, s: Sel, o: Id) {
    if !arr_contains(this, s, o) {
        marr_add(this, s, o);
    }
}

// ---- NSDictionary ---------------------------------------------------------------------------

/// Dictionary contents, in insertion order; keys are compared with -isEqual: unless the CF
/// dictionary was made with NULL key callbacks (raw pointers).
pub struct Dict {
    pub entries: Vec<(Id, Id)>,
    objects: bool,
    keys: Vec<Id>,
    mutations: u64,
}
impl Dict {
    fn find(&self, key: Id) -> Option<usize> {
        self.entries.iter().position(|&(k, _)| if self.objects { equal(k, key) } else { k == key })
    }
    pub fn get(&self, key: Id) -> Option<Id> {
        self.find(key).map(|i| self.entries[i].1)
    }
    pub fn set(&mut self, key: Id, value: Id) {
        self.mutations += 1;
        let (key, value) = if self.objects { (msg0(key, sel!("copy")), retain(value)) } else { (key, value) };
        match self.find(key) {
            Some(i) => {
                let (k, v) = std::mem::replace(&mut self.entries[i], (key, value));
                if self.objects {
                    release(k);
                    release(v);
                }
            }
            None => self.entries.push((key, value)),
        }
    }
    fn remove(&mut self, key: Id) {
        self.mutations += 1;
        if let Some(i) = self.find(key) {
            let (k, v) = self.entries.remove(i);
            if self.objects {
                release(k);
                release(v);
            }
        }
    }
}

pub fn dictionary_from(entries: &[(Id, Id)], class: &str) -> Id {
    let obj = new_of(class);
    let mut d = Dict { entries: Vec::new(), objects: true, keys: Vec::new(), mutations: 0 };
    for &(k, v) in entries {
        d.set(k, v);
    }
    set_state(obj, d);
    obj
}
pub fn dict(obj: Id) -> Option<&'static mut Dict> {
    state::<Dict>(obj)
}
extern "C" fn dict_dealloc(this: Id, _: Sel) {
    if let Some(d) = dict(this)
        && d.objects
    {
        for (k, v) in d.entries.drain(..) {
            release(k);
            release(v);
        }
    }
    dispose(this);
}
fn class_dict(cls: Id, entries: &[(Id, Id)]) -> Id {
    let name = class_name(cls as *mut Class);
    autorelease(dictionary_from(entries, &name))
}
extern "C" fn dict_empty(cls: Id, _: Sel) -> Id {
    class_dict(cls, &[])
}
extern "C" fn dict_with_objects_keys(cls: Id, _: Sel, values: *const Id, keys: *const Id, n: usize) -> Id {
    let entries: Vec<(Id, Id)> = (0..n).map(|i| unsafe { (*keys.add(i), *values.add(i)) }).collect();
    class_dict(cls, &entries)
}
extern "C" fn dict_with_object_key(cls: Id, _: Sel, value: Id, key: Id) -> Id {
    class_dict(cls, &[(key, value)])
}
extern "C" fn dict_with_dict(cls: Id, _: Sel, other: Id) -> Id {
    let entries = dict(other).map_or(Vec::new(), |d| d.entries.clone());
    class_dict(cls, &entries)
}
extern "C" fn dict_with_file(cls: Id, _: Sel, path: Id) -> Id {
    match std::fs::read(string(path)).ok().and_then(|b| super::system::parse_plist(&b)) {
        Some(d) if dict(d).is_some() => {
            let entries = dict(d).unwrap().entries.clone();
            let r = class_dict(cls, &entries);
            release(d);
            r
        }
        _ => 0,
    }
}
extern "C" fn dict_init(this: Id, _: Sel) -> Id {
    set_state(this, Dict { entries: Vec::new(), objects: true, keys: Vec::new(), mutations: 0 });
    this
}
extern "C" fn dict_init_capacity(this: Id, s: Sel, _n: usize) -> Id {
    dict_init(this, s)
}
extern "C" fn dict_init_dict(this: Id, s: Sel, other: Id) -> Id {
    dict_init(this, s);
    for (k, v) in dict(other).map_or(Vec::new(), |d| d.entries.clone()) {
        dict(this).unwrap().set(k, v);
    }
    this
}
extern "C" fn dict_init_objects_keys(this: Id, s: Sel, values: *const Id, keys: *const Id, n: usize) -> Id {
    dict_init(this, s);
    for i in 0..n {
        unsafe { dict(this).unwrap().set(*keys.add(i), *values.add(i)) };
    }
    this
}
extern "C" fn dict_count(this: Id, _: Sel) -> usize {
    dict(this).map_or(0, |d| d.entries.len())
}
extern "C" fn dict_get(this: Id, _: Sel, key: Id) -> Id {
    dict(this).and_then(|d| d.get(key)).unwrap_or(0)
}
extern "C" fn dict_value_for_key(this: Id, _: Sel, key: Id) -> Id {
    dict(this).and_then(|d| d.get(key)).unwrap_or(0)
}
extern "C" fn dict_keys(this: Id, _: Sel) -> Id {
    autorelease(array(dict(this).map_or(Vec::new(), |d| d.entries.iter().map(|e| e.0).collect())))
}
extern "C" fn dict_values(this: Id, _: Sel) -> Id {
    autorelease(array(dict(this).map_or(Vec::new(), |d| d.entries.iter().map(|e| e.1).collect())))
}
extern "C" fn dict_copy(this: Id, _: Sel, _z: usize) -> Id {
    dictionary_from(&dict(this).map_or(Vec::new(), |d| d.entries.clone()), "NSDictionary")
}
extern "C" fn dict_mutable_copy(this: Id, _: Sel, _z: usize) -> Id {
    dictionary_from(&dict(this).map_or(Vec::new(), |d| d.entries.clone()), "NSMutableDictionary")
}
extern "C" fn dict_enumerate(this: Id, _: Sel, st: *mut [usize; 8], _buf: *mut Id, _len: usize) -> usize {
    let Some(d) = dict(this) else { return 0 };
    unsafe {
        if (*st)[0] != 0 {
            return 0;
        }
        d.keys = d.entries.iter().map(|e| e.0).collect();
        (*st)[0] = 1;
        (*st)[1] = d.keys.as_ptr() as usize;
        (*st)[2] = &raw mut d.mutations as usize;
    }
    d.keys.len()
}
variadic!(arr_with_objects, "2", "rdx", v_arr_with_objects);
/// Ends with nil.
extern "C" fn v_arr_with_objects(_cls: Id, _: Sel, args: *mut super::format::VaList) -> Id {
    let all: Vec<Id> = std::iter::from_fn(|| Some(unsafe { (*args).gp() } as Id).filter(|&o| o != 0)).collect();
    all.iter().for_each(|&o| { retain(o); });
    autorelease(array(all))
}
variadic!(dict_with_objects_and_keys, "2", "rdx", v_dict_with_objects_and_keys);
/// Object, key, object, key… and nil.
extern "C" fn v_dict_with_objects_and_keys(cls: Id, _: Sel, args: *mut super::format::VaList) -> Id {
    let next = || Some(unsafe { (*args).gp() } as Id).filter(|&o| o != 0);
    let entries: Vec<(Id, Id)> = std::iter::from_fn(|| next().and_then(|value| Some((next()?, value)))).collect();
    class_dict(cls, &entries)
}
/// NSEnumerationReverse is 2.
extern "C" fn arr_index_passing(this: Id, _: Sel, options: usize, block: Id) -> usize {
    let test: extern "C" fn(Id, Id, usize, *mut bool) -> bool = unsafe { std::mem::transmute(*((block + 16) as *const usize)) };
    let all = items(this).clone();
    let (mut stop, n) = (false, all.len());
    for i in 0..n {
        let i = if options & 2 != 0 { n - 1 - i } else { i };
        if test(block, all[i], i, &mut stop) {
            return i;
        }
        if stop {
            break;
        }
    }
    isize::MAX as usize // NSNotFound
}
/// -enumerateKeysAndObjectsUsingBlock: ^(id key, id obj, BOOL *stop).
extern "C" fn dict_enumerate_block(this: Id, _: Sel, block: Id) {
    let invoke: extern "C" fn(Id, Id, Id, *mut bool) = unsafe { std::mem::transmute(read::<usize>(block + 16)) };
    for (k, v) in dict(this).map_or(Vec::new(), |d| d.entries.clone()) {
        let mut stop = false;
        invoke(block, k, v, &mut stop);
        if stop {
            break;
        }
    }
}
extern "C" fn dict_description(this: Id, _: Sel) -> Id {
    let parts: Vec<String> = dict(this).map_or(Vec::new(), |d| {
        d.entries.iter().map(|&(k, v)| format!("    {} = {};", string(msg0(k, sel!("description"))), string(msg0(v, sel!("description"))))).collect()
    });
    autorelease(nsstring(&format!("{{\n{}\n}}", parts.join("\n"))))
}
extern "C" fn mdict_set(this: Id, _: Sel, value: Id, key: Id) {
    if let Some(d) = dict(this) {
        if value == 0 { d.remove(key) } else { d.set(key, value) }
    }
}
extern "C" fn mdict_remove(this: Id, _: Sel, key: Id) {
    if let Some(d) = dict(this) {
        d.remove(key)
    }
}
extern "C" fn mdict_remove_all(this: Id, _: Sel) {
    if let Some(d) = dict(this) {
        for (k, _) in d.entries.clone() {
            d.remove(k);
        }
    }
}
extern "C" fn mdict_add_entries(this: Id, _: Sel, other: Id) {
    for (k, v) in dict(other).map_or(Vec::new(), |d| d.entries.clone()) {
        dict(this).unwrap().set(k, v);
    }
}

// ---- CoreFoundation over the classes above -------------------------------------------------

static CF_TYPE_ARRAY_CALLBACKS: crate::shims::Data<64> = crate::shims::Data([0; 64]);
static CF_TYPE_DICT_KEY_CALLBACKS: crate::shims::Data<64> = crate::shims::Data([0; 64]);
static CF_TYPE_DICT_VALUE_CALLBACKS: crate::shims::Data<64> = crate::shims::Data([0; 64]);
static CF_ALLOCATOR_DEFAULT: usize = 0;
static CF_ALLOCATOR_NULL_OBJ: crate::shims::Data<16> = crate::shims::Data([0; 16]);
static CF_ALLOCATOR_NULL: AtomicUsize = AtomicUsize::new(0);
static CF_TRUE: AtomicUsize = AtomicUsize::new(0);
static CF_FALSE: AtomicUsize = AtomicUsize::new(0);

extern "C" fn cf_retain(o: Id) -> Id {
    retain(o)
}
extern "C" fn cf_release(o: Id) {
    release(o)
}
extern "C" fn cf_equal(a: Id, b: Id) -> bool {
    a == b || a != 0 && b != 0 && msg1(a, sel!("isEqual:"), b) & 0xff != 0
}
extern "C" fn cf_hash(o: Id) -> usize {
    msg0(o, sel!("hash"))
}

/// Type IDs: the numbers only need to be stable and distinct.
const TYPE_IDS: &[(&str, usize)] = &[
    ("__NSCFBoolean", 21),
    ("NSNumber", 22),
    ("NSString", 7),
    ("NSArray", 19),
    ("NSDictionary", 18),
    ("NSData", 20),
    ("NSSet", 17),
    ("NSDate", 42),
    ("NSURL", 29),
    ("NSBundle", 31),
    ("NSUUID", 33),
];
pub fn type_id(class: &str) -> usize {
    TYPE_IDS.iter().find(|(n, _)| *n == class).map_or(99, |t| t.1)
}
extern "C" fn cf_get_type_id(o: Id) -> usize {
    let mut c = isa(o);
    while !c.is_null() {
        let name = class_name(c);
        let name = if name == "__NSCFConstantString" || name == "NSMutableString" { "NSString".to_owned() } else { name };
        if let Some(&(_, id)) = TYPE_IDS.iter().find(|(n, _)| *n == name) {
            return id;
        }
        c = unsafe { (*c).superclass };
    }
    1
}
extern "C" fn cf_string_type_id() -> usize {
    7
}
extern "C" fn cf_number_type_id() -> usize {
    22
}

extern "C" fn cf_array_create(_a: usize, values: *const Id, n: isize, callbacks: usize) -> Id {
    let v = if n > 0 { unsafe { std::slice::from_raw_parts(values, n as usize) }.to_vec() } else { Vec::new() };
    let objects = callbacks != 0;
    let obj = new_of("NSArray");
    if objects {
        v.iter().for_each(|&i| {
            retain(i);
        });
    }
    set_state(obj, List { items: v, objects, mutations: 0 });
    obj
}
extern "C" fn cf_array_count(a: Id) -> isize {
    items(a).len() as isize
}
extern "C" fn cf_array_apply(a: Id, loc: isize, len: isize, f: extern "C" fn(Id, usize), ctx: usize) {
    for &o in items(a).iter().skip(loc as usize).take(len as usize) {
        f(o, ctx);
    }
}

extern "C" fn cf_dict_create(_a: usize, keys: *const Id, values: *const Id, n: isize, key_cb: usize, _value_cb: usize) -> Id {
    let obj = new_of("NSDictionary");
    let mut d = Dict { entries: Vec::new(), objects: key_cb != 0, keys: Vec::new(), mutations: 0 };
    for i in 0..n.max(0) as usize {
        unsafe { d.set(*keys.add(i), *values.add(i)) };
    }
    set_state(obj, d);
    obj
}
extern "C" fn cf_dict_create_mutable(_a: usize, _cap: isize, key_cb: usize, _value_cb: usize) -> Id {
    let obj = new_of("NSMutableDictionary");
    set_state(obj, Dict { entries: Vec::new(), objects: key_cb != 0, keys: Vec::new(), mutations: 0 });
    obj
}
extern "C" fn cf_dict_count(d: Id) -> isize {
    dict(d).map_or(0, |d| d.entries.len() as isize)
}
extern "C" fn cf_dict_get(d: Id, key: Id) -> Id {
    dict(d).and_then(|d| d.get(key)).unwrap_or(0)
}
extern "C" fn cf_dict_get_if_present(d: Id, key: Id, out: *mut Id) -> bool {
    match dict(d).and_then(|d| d.get(key)) {
        Some(v) => {
            if !out.is_null() {
                unsafe { *out = v };
            }
            true
        }
        None => false,
    }
}
extern "C" fn cf_dict_set(d: Id, key: Id, value: Id) {
    if let Some(d) = dict(d) {
        d.set(key, value)
    }
}

/// CFNumberType: SInt8 1, SInt16 2, SInt32 3, SInt64 4, Float32 5, Float64 6, char 7,
/// short 8, int 9, long 10, long long 11, float 12, double 13, CFIndex 14, NSInteger 15, CGFloat 16.
extern "C" fn cf_number_create(_a: usize, kind: isize, p: *const c_void) -> Id {
    let n = unsafe {
        match kind {
            1 | 7 => Num::Int(*(p as *const i8) as i64),
            2 | 8 => Num::Int(*(p as *const i16) as i64),
            3 | 9 => Num::Int(*(p as *const i32) as i64),
            5 | 12 => Num::Float(*(p as *const f32) as f64),
            6 | 13 | 16 => Num::Float(*(p as *const f64)),
            _ => Num::Int(*(p as *const i64)),
        }
    };
    number(n)
}
extern "C" fn cf_number_get(o: Id, kind: isize, p: *mut c_void) -> bool {
    let n = num(o);
    unsafe {
        match kind {
            1 | 7 => *(p as *mut i8) = n.i() as i8,
            2 | 8 => *(p as *mut i16) = n.i() as i16,
            3 | 9 => *(p as *mut i32) = n.i() as i32,
            5 | 12 => *(p as *mut f32) = n.f() as f32,
            6 | 13 | 16 => *(p as *mut f64) = n.f(),
            _ => *(p as *mut i64) = n.i(),
        }
    }
    true
}

extern "C" fn cf_data_create(_a: usize, bytes: *const u8, len: isize) -> Id {
    data(if len > 0 { unsafe { std::slice::from_raw_parts(bytes, len as usize) }.to_vec() } else { Vec::new() })
}
extern "C" fn cf_data_copy(_a: usize, d: Id) -> Id {
    data(bytes_of(d).to_vec())
}
extern "C" fn cf_data_ptr(d: Id) -> *const u8 {
    bytes_of(d).as_ptr()
}
extern "C" fn cf_set_count(s: Id) -> isize {
    items(s).len() as isize
}
extern "C" fn cf_set_values(s: Id, out: *mut Id) {
    for (i, &o) in items(s).iter().enumerate() {
        unsafe { *out.add(i) = o };
    }
}

// ---- CFString -------------------------------------------------------------------------------

/// CFStringEncoding: MacRoman 0, ISOLatin1 0x201, WindowsLatin1 0x500, ASCII 0x600,
/// UTF16 0x100, UTF16BE 0x10000100, UTF16LE 0x14000100, UTF8 0x08000100.
fn decode(bytes: &[u8], encoding: u32) -> String {
    match encoding {
        0x100 | 0x1400_0100 => String::from_utf16_lossy(&bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>()),
        0x1000_0100 => String::from_utf16_lossy(&bytes.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect::<Vec<_>>()),
        0 | 0x201 | 0x500 => bytes.iter().map(|&b| b as char).collect(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}
fn encode(s: &str, encoding: u32) -> Vec<u8> {
    match encoding {
        0x100 | 0x1400_0100 => s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect(),
        0x1000_0100 => s.encode_utf16().flat_map(|u| u.to_be_bytes()).collect(),
        0 | 0x201 | 0x500 | 0x600 => s.chars().map(|c| if (c as u32) < 256 { c as u8 } else { b'?' }).collect(),
        _ => s.as_bytes().to_vec(),
    }
}
extern "C" fn cf_str_with_cstring(_a: usize, p: *const c_char, enc: u32) -> Id {
    if p.is_null() {
        return 0;
    }
    nsstring(&decode(unsafe { CStr::from_ptr(p) }.to_bytes(), enc))
}
extern "C" fn cf_str_with_bytes(_a: usize, p: *const u8, n: isize, enc: u32, _external: bool) -> Id {
    nsstring(&decode(unsafe { std::slice::from_raw_parts(p, n.max(0) as usize) }, enc))
}
extern "C" fn cf_str_with_chars(_a: usize, p: *const u16, n: isize) -> Id {
    nsstring(&String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n.max(0) as usize) }))
}
extern "C" fn cf_str_mutable_copy(_a: usize, _max: isize, s: Id) -> Id {
    let obj = new_of("NSMutableString");
    set_state(obj, Str::new(string(s)));
    obj
}
extern "C" fn cf_str_length(s: Id) -> isize {
    string(s).encode_utf16().count() as isize
}
extern "C" fn cf_str_get_cstring(s: Id, buf: *mut u8, size: isize, enc: u32) -> bool {
    let bytes = encode(&string(s), enc);
    if bytes.len() as isize + 1 > size {
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, bytes.len());
        *buf.add(bytes.len()) = 0;
    }
    true
}
extern "C" fn cf_str_get_cstring_ptr(s: Id, enc: u32) -> *const c_char {
    if enc == 0x0800_0100 || enc == 0x600 { utf8_ptr(s) } else { std::ptr::null() }
}
#[allow(clippy::too_many_arguments)]
extern "C" fn cf_str_get_bytes(s: Id, loc: isize, len: isize, enc: u32, _loss: u8, _external: bool, buf: *mut u8, max: isize, used: *mut isize) -> isize {
    let units: Vec<u16> = string(s).encode_utf16().skip(loc as usize).take(len as usize).collect();
    let bytes = encode(&String::from_utf16_lossy(&units), enc);
    let n = if buf.is_null() { bytes.len() } else { bytes.len().min(max.max(0) as usize) };
    if !buf.is_null() {
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, n) };
    }
    if !used.is_null() {
        unsafe { *used = n as isize };
    }
    units.len() as isize
}
extern "C" fn cf_str_max_size(len: isize, enc: u32) -> isize {
    match enc {
        0x0800_0100 => len * 3,
        0x100 | 0x1000_0100 | 0x1400_0100 => len * 2,
        _ => len,
    }
}
extern "C" fn cf_str_system_encoding() -> u32 {
    0
}
extern "C" fn cf_str_uppercase(s: Id, _locale: Id) {
    if let Some(st) = state::<Str>(s) {
        st.s = st.s.to_uppercase();
    }
}
/// Options: kCFCompareCaseInsensitive 1, kCFCompareBackwards 4, kCFCompareAnchored 8.
extern "C" fn cf_str_find(s: Id, find: Id, loc: isize, len: isize, options: u32, out: *mut [isize; 2]) -> bool {
    let fold = |t: String| if options & 1 != 0 { t.to_lowercase() } else { t };
    let units: Vec<u16> = string(s).encode_utf16().collect();
    let hay = fold(String::from_utf16_lossy(&units[loc.max(0) as usize..((loc + len) as usize).min(units.len())]));
    let needle = fold(string(find));
    let at = if options & 8 != 0 {
        if options & 4 != 0 { hay.ends_with(&needle).then(|| hay.len() - needle.len()) } else { hay.starts_with(&needle).then_some(0) }
    } else if options & 4 != 0 {
        hay.rfind(&needle)
    } else {
        hay.find(&needle)
    };
    match at {
        Some(i) => {
            if !out.is_null() {
                unsafe { *out = [loc + hay[..i].encode_utf16().count() as isize, needle.encode_utf16().count() as isize] };
            }
            true
        }
        None => false,
    }
}

// ---- setup ----------------------------------------------------------------------------------

macro_rules! m {
    ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] };
}

pub fn install() {
    let object = class_named("NSObject");
    let number = define_class(
        "NSNumber",
        object,
        8,
        m! {
            "initWithLongLong:" => num_init_long, "initWithInteger:" => num_init_long, "initWithInt:" => num_init_long,
            "initWithDouble:" => num_init_double, "initWithBool:" => num_init_bool,
            "intValue" => num_i, "integerValue" => num_i, "longValue" => num_i, "longLongValue" => num_i,
            "unsignedIntValue" => num_i, "unsignedIntegerValue" => num_i, "unsignedLongLongValue" => num_i,
            "shortValue" => num_i, "charValue" => num_i, "unsignedCharValue" => num_i,
            "doubleValue" => num_f64, "floatValue" => num_f32, "boolValue" => num_bool_value,
            "stringValue" => num_string, "description" => num_string, "isEqual:" => num_equal,
            "isEqualToNumber:" => num_equal, "hash" => num_hash, "compare:" => num_compare,
            "objCType" => num_objc_type, "copyWithZone:" => obj_retain_sel,
        },
        m! {
            "numberWithInt:" => num_int, "numberWithInteger:" => num_long, "numberWithLong:" => num_long,
            "numberWithLongLong:" => num_long, "numberWithUnsignedInt:" => num_uint,
            "numberWithUnsignedInteger:" => num_ulong, "numberWithUnsignedLong:" => num_ulong,
            "numberWithUnsignedLongLong:" => num_ulong, "numberWithBool:" => num_bool,
            "numberWithDouble:" => num_double, "numberWithFloat:" => num_float,
            "numberWithShort:" => num_int, "numberWithChar:" => num_int, "numberWithUnsignedChar:" => num_uint,
        },
    );
    define_class("__NSCFBoolean", Some(number), 8, &[], &[]);
    // Both live forever: programs release them without owning them (Qt's settings do).
    for (constant, value) in [(&CF_TRUE, true), (&CF_FALSE, false)] {
        let b = super::collections::number(Num::Bool(value));
        unsafe { (*header(b)).refs.store(isize::MAX / 2, Relaxed) };
        constant.store(b, Relaxed);
    }
    CF_ALLOCATOR_NULL.store(&CF_ALLOCATOR_NULL_OBJ as *const _ as usize, Relaxed);

    define_class(
        "NSData",
        object,
        8,
        m! { "initWithBytes:length:" => data_init_bytes, "bytes" => data_bytes, "length" => data_length,
             "writeToFile:atomically:" => data_write, "copyWithZone:" => obj_retain_sel },
        m! { "dataWithBytes:length:" => data_with_bytes, "data" => data_empty, "dataWithContentsOfFile:" => data_with_file },
    );
    define_class(
        "NSDate",
        object,
        8,
        m! { "timeIntervalSince1970" => date_1970, "timeIntervalSinceNow" => date_interval_now, "compare:" => date_compare, "dateByAddingTimeInterval:" => date_adding,
             "timeIntervalSinceReferenceDate" => date_interval_ref, "copyWithZone:" => obj_retain_sel },
        m! { "date" => date_now, "now" => date_now, "dateWithTimeIntervalSinceNow:" => date_since_now, "dateWithTimeIntervalSince1970:" => date_since_1970,
             "distantFuture" => date_future, "distantPast" => date_past,
             "timeIntervalSinceReferenceDate" => date_class_interval_ref },
    );

    let list_methods = m! {
        "init" => arr_init, "initWithCapacity:" => arr_init_capacity, "initWithObjects:count:" => arr_init_objects_count,
        "initWithArray:" => arr_init_array, "dealloc" => list_dealloc, "count" => arr_count,
        "sortedArrayUsingSelector:" => arr_sorted_by, "objectAtIndex:" => arr_at, "objectAtIndexedSubscript:" => arr_at, "firstObject" => arr_first,
        "lastObject" => arr_last, "anyObject" => arr_first, "containsObject:" => arr_contains,
        "indexOfObject:" => arr_index_of, "indexOfObjectWithOptions:passingTest:" => arr_index_passing, "allObjects" => arr_all_objects, "array" => arr_all_objects,
        "componentsJoinedByString:" => arr_joined, "copyWithZone:" => arr_copy,
        "mutableCopyWithZone:" => arr_mutable_copy, "description" => arr_description,
        "countByEnumeratingWithState:objects:count:" => arr_enumerate,
    };
    let list_class_methods = m! {
        "array" => arr_empty, "set" => arr_empty, "orderedSet" => arr_empty, "arrayWithObject:" => arr_with_object,
        "setWithObject:" => arr_with_object, "arrayWithObjects:count:" => arr_with_objects_count, "arrayWithObjects:" => arr_with_objects,
        "setWithObjects:count:" => arr_with_objects_count, "arrayWithArray:" => arr_with_array,
        "setWithArray:" => arr_with_array, "arrayWithCapacity:" => arr_capacity, "setWithCapacity:" => arr_capacity,
    };
    let mutable_list = m! {
        "addObject:" => marr_add, "insertObject:atIndex:" => marr_insert, "removeObjectAtIndex:" => marr_remove_at,
        "removeObject:" => marr_remove_object, "removeAllObjects" => marr_remove_all,
        "removeLastObject" => marr_remove_last, "replaceObjectAtIndex:withObject:" => marr_replace,
        "setObject:atIndexedSubscript:" => marr_set_at, "addObjectsFromArray:" => marr_add_array,
    };
    let array = define_class("NSArray", object, 8, list_methods, list_class_methods);
    define_class("NSMutableArray", Some(array), 8, mutable_list, &[]);
    let set = define_class("NSSet", object, 8, list_methods, list_class_methods);
    let mset = define_class("NSMutableSet", Some(set), 8, mutable_list, &[]);
    add_methods(mset, [(sel("addObject:"), set_add as *const () as usize)]);
    let oset = define_class("NSOrderedSet", object, 8, list_methods, list_class_methods);
    let moset = define_class("NSMutableOrderedSet", Some(oset), 8, mutable_list, &[]);
    add_methods(moset, [(sel("addObject:"), set_add as *const () as usize)]);

    let dict = define_class(
        "NSDictionary",
        object,
        8,
        m! {
            "init" => dict_init, "initWithCapacity:" => dict_init_capacity, "initWithDictionary:" => dict_init_dict,
            "initWithObjects:forKeys:count:" => dict_init_objects_keys, "dealloc" => dict_dealloc,
            "count" => dict_count, "objectForKey:" => dict_get, "objectForKeyedSubscript:" => dict_get,
            "valueForKey:" => dict_value_for_key, "allKeys" => dict_keys, "allValues" => dict_values,
            "copyWithZone:" => dict_copy, "mutableCopyWithZone:" => dict_mutable_copy,
            "countByEnumeratingWithState:objects:count:" => dict_enumerate,
            "enumerateKeysAndObjectsUsingBlock:" => dict_enumerate_block, "description" => dict_description,
        },
        m! {
            "dictionary" => dict_empty, "dictionaryWithObjects:forKeys:count:" => dict_with_objects_keys,
            "dictionaryWithObjectsAndKeys:" => dict_with_objects_and_keys, "dictionaryWithObject:forKey:" => dict_with_object_key, "dictionaryWithDictionary:" => dict_with_dict,
            "dictionaryWithContentsOfFile:" => dict_with_file, "dictionaryWithCapacity:" => arr_capacity_dict,
        },
    );
    define_class(
        "NSMutableDictionary",
        Some(dict),
        8,
        m! {
            "setObject:forKey:" => mdict_set, "setObject:forKeyedSubscript:" => mdict_set, "setValue:forKey:" => mdict_set,
            "removeObjectForKey:" => mdict_remove, "removeAllObjects" => mdict_remove_all,
            "addEntriesFromDictionary:" => mdict_add_entries,
        },
        &[],
    );
}

extern "C" fn arr_capacity_dict(cls: Id, _: Sel, _n: usize) -> Id {
    class_dict(cls, &[])
}
extern "C" fn obj_retain_sel(this: Id, _: Sel, _z: usize) -> Id {
    retain(this)
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    super::foundation::init();
    let mut t = table! {
        "_CFRetain" => cf_retain, "_CFRelease" => cf_release, "_CFHash" => cf_hash, "_CFEqual" => cf_equal,
        "_CFGetTypeID" => cf_get_type_id, "_CFStringGetTypeID" => cf_string_type_id,
        "_CFNumberGetTypeID" => cf_number_type_id,
        "_CFArrayCreate" => cf_array_create, "_CFArrayGetCount" => cf_array_count,
        "_CFArrayApplyFunction" => cf_array_apply,
        "_CFDictionaryCreate" => cf_dict_create, "_CFDictionaryCreateMutable" => cf_dict_create_mutable,
        "_CFDictionaryGetCount" => cf_dict_count, "_CFDictionaryGetValue" => cf_dict_get,
        "_CFDictionaryGetValueIfPresent" => cf_dict_get_if_present, "_CFDictionarySetValue" => cf_dict_set,
        "_CFNumberCreate" => cf_number_create, "_CFNumberGetValue" => cf_number_get,
        "_CFDataCreate" => cf_data_create, "_CFDataCreateCopy" => cf_data_copy, "_CFDataGetBytePtr" => cf_data_ptr,
        "_CFSetGetCount" => cf_set_count, "_CFSetGetValues" => cf_set_values,
        "_CFStringCreateWithCString" => cf_str_with_cstring, "_CFStringCreateWithBytes" => cf_str_with_bytes,
        "_CFStringCreateWithCharacters" => cf_str_with_chars, "_CFStringCreateWithCharactersNoCopy" => cf_str_with_chars, "_CFStringCreateWithCStringNoCopy" => cf_str_with_cstring, "_CFStringCreateMutableCopy" => cf_str_mutable_copy,
        "_CFStringGetLength" => cf_str_length, "_CFStringGetCString" => cf_str_get_cstring,
        "_CFStringGetCStringPtr" => cf_str_get_cstring_ptr, "_CFStringGetBytes" => cf_str_get_bytes,
        "_CFStringGetMaximumSizeForEncoding" => cf_str_max_size,
        "_CFStringGetSystemEncoding" => cf_str_system_encoding, "_CFStringUppercase" => cf_str_uppercase,
        "_CFStringFindWithOptions" => cf_str_find,
    };
    t.extend([
        ("_kCFTypeArrayCallBacks", &CF_TYPE_ARRAY_CALLBACKS as *const _ as usize),
        ("_kCFTypeDictionaryKeyCallBacks", &CF_TYPE_DICT_KEY_CALLBACKS as *const _ as usize),
        ("_kCFTypeDictionaryValueCallBacks", &CF_TYPE_DICT_VALUE_CALLBACKS as *const _ as usize),
        ("_kCFAllocatorDefault", &CF_ALLOCATOR_DEFAULT as *const usize as usize),
        ("_kCFAllocatorNull", CF_ALLOCATOR_NULL.as_ptr() as usize),
        ("_kCFBooleanTrue", CF_TRUE.as_ptr() as usize),
        ("_kCFBooleanFalse", CF_FALSE.as_ptr() as usize),
    ]);
    // __NSArray0__ / __NSDictionary0__ are the empty singletons themselves (the symbol is the object).
    let forever = |o: Id| {
        unsafe { (*header(o)).refs.store(isize::MAX / 2, Relaxed) };
        o
    };
    t.push(("___NSArray0__", forever(array(Vec::new()))));
    t.push(("___NSDictionary0__", forever(dictionary_from(&[], "NSDictionary"))));
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collections_and_cf() {
        super::super::foundation::init();
        let pool = pool_push();
        let k = nsstring("key");
        let k2 = nsstring("key"); // equal contents, different object
        let v = number(Num::Int(42));
        let d = cf_dict_create_mutable(0, 0, 1, 1);
        cf_dict_set(d, k, v);
        assert_eq!(cf_dict_get(d, k2), v, "string keys compare by contents");
        assert_eq!(msg1(d, sel!("objectForKey:"), k2), v);
        let make: extern "C" fn(Id, Sel, Id, Id, Id, Id, usize) -> Id = unsafe { std::mem::transmute(super::super::msgsend::objc_msgSend as *const ()) };
        let two = make(class_named("NSDictionary").unwrap() as Id, sel!("dictionaryWithObjectsAndKeys:"), v, k, k, v, 0);
        assert_eq!((msg1(two, sel!("objectForKey:"), k2), msg1(two, sel!("objectForKey:"), v)), (v, k));
        let mut out = 0i32;
        cf_number_get(v, 3, (&raw mut out).cast());
        assert_eq!(out, 42);

        let arr = msg0(class_named("NSMutableArray").unwrap() as Id, sel!("array"));
        msg1(arr, sel!("addObject:"), k);
        msg1(arr, sel!("addObject:"), v);
        assert_eq!(cf_array_count(arr), 2);
        // Fast enumeration hands out the backing buffer.
        let mut st = [0usize; 8];
        let f: extern "C" fn(Id, Sel, *mut [usize; 8], *mut Id, usize) -> usize = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
        assert_eq!(f(arr, sel!("countByEnumeratingWithState:objects:count:"), &mut st, std::ptr::null_mut(), 0), 2);
        assert_eq!(unsafe { *(st[1] as *const Id) }, k);

        let s = cf_str_with_bytes(0, "hé".as_ptr(), 3, 0x0800_0100, false);
        assert_eq!(cf_str_length(s), 2);
        let mut buf = [0u8; 8];
        assert!(cf_str_get_cstring(s, buf.as_mut_ptr(), 8, 0x0800_0100));
        assert_eq!(&buf[..4], "hé\0".as_bytes());
        assert_eq!(cf_get_type_id(s), 7);
        assert_eq!(cf_get_type_id(CF_TRUE.load(Relaxed)), 21);
        assert!([&CF_TRUE, &CF_FALSE].iter().all(|b| unsafe { (*header(b.load(Relaxed))).refs.load(Relaxed) } > isize::MAX / 4));
        pool_pop(pool);
    }
}
