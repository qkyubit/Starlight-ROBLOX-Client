//! The Objective-C runtime's reflection functions, associated objects and @synchronized (Qt's cocoa plugin uses them).

use super::*;

/// What a `Method` points to: the class that has the method, and its selector.
struct Method {
    class: usize,
    sel: Sel,
}

extern "C" fn instance_method(cls: *mut Class, sel: Sel) -> *mut Method {
    let r = registry().read().unwrap();
    let mut c = cls;
    while !c.is_null() {
        if r.classes.get(&(c as usize)).is_some_and(|i| i.methods.contains_key(&sel)) {
            return Box::into_raw(Box::new(Method { class: c as usize, sel })); // asked for a handful of times: never freed
        }
        c = unsafe { (*c).superclass };
    }
    std::ptr::null_mut()
}
extern "C" fn implementation(m: *const Method) -> usize {
    if m.is_null() { 0 } else { unsafe { find_method((*m).class as *mut Class, (*m).sel) }.unwrap_or(0) }
}
extern "C" fn set_implementation(m: *const Method, imp: usize) -> usize {
    let old = implementation(m);
    if !m.is_null() {
        unsafe { add_methods((*m).class as *mut Class, [((*m).sel, imp)]) };
    }
    old
}
/// Types are not kept; callers only pass them on to class_addMethod.
extern "C" fn type_encoding(_m: *const Method) -> *const c_char {
    c"".as_ptr()
}
fn own(cls: *mut Class, sel: Sel) -> Option<usize> {
    registry().read().unwrap().classes.get(&(cls as usize)).and_then(|i| i.methods.get(&sel).copied())
}
extern "C" fn add_method(cls: *mut Class, sel: Sel, imp: usize, _types: *const c_char) -> bool {
    let new = own(cls, sel).is_none();
    if new {
        add_methods(cls, [(sel, imp)]);
    }
    new
}
extern "C" fn replace_method(cls: *mut Class, sel: Sel, imp: usize, _types: *const c_char) -> usize {
    let old = own(cls, sel).unwrap_or(0);
    add_methods(cls, [(sel, imp)]);
    old
}

// ---- associated objects ----

/// Per object, by key: the value and whether it is retained.
type Associated = HashMap<Id, HashMap<usize, (Id, bool)>>;
static ASSOCIATED: Mutex<Option<Associated>> = Mutex::new(None);

extern "C" fn associate(obj: Id, key: usize, value: Id, policy: usize) {
    let held = policy & 0xF != 0; // OBJC_ASSOCIATION_ASSIGN is 0
    let value = if policy & 0xF == 3 { msg0(value, sel!("copy")) } else if held { retain(value) } else { value };
    let mut all = ASSOCIATED.lock().unwrap();
    let of = all.get_or_insert_with(HashMap::new).entry(obj).or_default();
    let old = if value == 0 { of.remove(&key) } else { of.insert(key, (value, held)) };
    drop(all);
    if counted(obj) {
        unsafe { (*header(obj)).flags.fetch_or(HAS_ASSOCIATED, Release) };
    }
    if let Some((old, true)) = old {
        release(old);
    }
}
extern "C" fn associated(obj: Id, key: usize) -> Id {
    ASSOCIATED.lock().unwrap().as_ref().and_then(|a| a.get(&obj)?.get(&key)).map_or(0, |v| v.0)
}
/// The object goes: so do its associations.
pub fn clear_associated(obj: Id) {
    let of = ASSOCIATED.lock().unwrap().as_mut().and_then(|a| a.remove(&obj));
    of.into_iter().flatten().filter(|(_, v)| v.1).for_each(|(_, v)| release(v.0));
}

// ---- plain properties of framework classes: the selector names the property, the table above keeps the value ----

/// "setTitle:", "title" -> title; "setEnabled:", "isEnabled" -> enabled.
fn property(cmd: Sel) -> usize {
    let name = sel_name(cmd);
    let bare = name.strip_prefix("set").and_then(|n| n.strip_suffix(':')).or_else(|| name.strip_prefix("is")).unwrap_or(&name);
    sel(&format!("{}{}", bare[..1].to_lowercase(), &bare[1..]))
}
pub extern "C" fn get(this: Id, cmd: Sel) -> usize {
    associated(this, property(cmd))
}
pub extern "C" fn set(this: Id, cmd: Sel, value: usize) {
    associate(this, property(cmd), value, 0);
}
pub extern "C" fn set_object(this: Id, cmd: Sel, value: Id) {
    associate(this, property(cmd), value, 1);
}

// ---- @synchronized ----

/// A recursive lock per object. ponytail: never freed, 40 bytes for each object ever synchronised on
fn monitor(obj: Id) -> *mut libc::pthread_mutex_t {
    static LOCKS: Mutex<Option<HashMap<Id, usize>>> = Mutex::new(None);
    *LOCKS.lock().unwrap().get_or_insert_with(HashMap::new).entry(obj).or_insert_with(|| unsafe {
        let lock: *mut libc::pthread_mutex_t = Box::into_raw(Box::new(libc::PTHREAD_MUTEX_INITIALIZER));
        let mut attr = std::mem::zeroed();
        libc::pthread_mutexattr_init(&mut attr);
        libc::pthread_mutexattr_settype(&mut attr, libc::PTHREAD_MUTEX_RECURSIVE);
        libc::pthread_mutex_init(lock, &attr);
        lock as usize
    }) as *mut _
}
extern "C" fn sync_enter(obj: Id) -> i32 {
    if obj == 0 { 0 } else { unsafe { libc::pthread_mutex_lock(monitor(obj)) } }
}
extern "C" fn sync_exit(obj: Id) -> i32 {
    if obj == 0 { 0 } else { unsafe { libc::pthread_mutex_unlock(monitor(obj)) } }
}

// ---- nonatomic setters ----

fn set_slot(obj: Id, offset: isize, value: Id) {
    let old = unsafe { std::mem::replace(&mut *((obj as isize + offset) as *mut Id), value) };
    release(old);
}
extern "C" fn set_nonatomic(obj: Id, _: Sel, value: Id, offset: isize) {
    set_slot(obj, offset, retain(value));
}
extern "C" fn set_nonatomic_copy(obj: Id, _: Sel, value: Id, offset: isize) {
    set_slot(obj, offset, msg0(value, sel!("copy")));
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    table! {
        "_class_getInstanceMethod" => instance_method, "_method_getImplementation" => implementation,
        "_method_setImplementation" => set_implementation, "_method_getTypeEncoding" => type_encoding,
        "_class_addMethod" => add_method, "_class_replaceMethod" => replace_method,
        "_objc_setAssociatedObject" => associate, "_objc_getAssociatedObject" => associated,
        "_objc_sync_enter" => sync_enter, "_objc_sync_exit" => sync_exit,
        "_objc_setProperty_nonatomic" => set_nonatomic, "_objc_setProperty_nonatomic_copy" => set_nonatomic_copy,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "C" fn one(_: Id, _: Sel) -> usize {
        1
    }
    extern "C" fn two(_: Id, _: Sel) -> usize {
        2
    }
    #[test]
    fn swizzling_and_associations() {
        crate::objc::symbols();
        let base = define_class("ReflectBase", class_named("NSObject"), 8, &[("n", one as *const () as usize)], &[]);
        let sub = define_class("ReflectSub", Some(base), 8, &[], &[]);
        let (o, n) = (create_instance(sub), sel("n"));
        assert_eq!(msg0(o, n), 1);
        // As Qt swizzles: the inherited method, replaced where it lives.
        let m = instance_method(sub, n);
        assert_eq!(set_implementation(m, two as *const () as usize), one as *const () as usize);
        assert_eq!(msg0(o, n), 2, "the cached method is forgotten");
        assert!(add_method(sub, n, one as *const () as usize, std::ptr::null()) && !add_method(sub, n, 0, std::ptr::null()));
        let v = create_instance(class_named("NSObject").unwrap());
        associate(o, 7, v, 1);
        assert_eq!((associated(o, 7), associated(o, 8)), (v, 0));
        assert_eq!(unsafe { (*header(v)).refs.load(Acquire) }, 1, "one more than its owner's");
        release(o);
        assert_eq!((associated(o, 7), unsafe { (*header(v)).refs.load(Acquire) }), (0, 0));
        set(v, sel("setEnabled:"), 1);
        assert_eq!((get(v, sel("isEnabled")), get(v, sel("enabled"))), (1, 1));
        sync_enter(v);
        sync_enter(v);
        assert_eq!((sync_exit(v), sync_exit(v)), (0, 0));
    }
}
