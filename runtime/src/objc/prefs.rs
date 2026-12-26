//! CFPreferences: a desktop program's saved settings, one property list per application in the guest's Library/Preferences.

use super::collections::{array, bytes_of, data, date_of, dict, dictionary_from, items, num, Num};
use super::foundation::string;
use super::system::{home, parse_plist};
use super::*;
use std::collections::HashMap;
use std::fmt::Write;
use std::sync::Mutex;

struct Store {
    values: Id,
    changed: bool,
}
static STORES: Mutex<Option<HashMap<String, Store>>> = Mutex::new(None);

fn file(app: &str) -> std::path::PathBuf {
    std::path::Path::new(&home()).join("Library/Preferences").join(format!("{}.plist", app.replace('/', "_")))
}
fn name(app: Id) -> String {
    match string(app).as_str() {
        "kCFPreferencesCurrentApplication" => string(msg0(msg0(class_named("NSBundle").unwrap() as Id, sel!("mainBundle")), sel!("bundleIdentifier"))),
        name => name.to_owned(),
    }
}
/// The settings of one application for the current user; there are none for "any user" (a Mac's administrator sets those).
fn with<T>(app: Id, user: Id, f: impl FnOnce(&mut Store) -> T) -> Option<T> {
    if app == 0 || (user != 0 && string(user) == "kCFPreferencesAnyUser") {
        return None;
    }
    let app = name(app);
    let mut stores = STORES.lock().unwrap();
    let store = stores.get_or_insert_default().entry(app).or_insert_with_key(|app| {
        let values = dictionary_from(&[], "NSMutableDictionary");
        if let Some(saved) = std::fs::read(file(app)).ok().and_then(|b| parse_plist(&b)) {
            dict(saved).iter().flat_map(|d| &d.entries).for_each(|&(k, v)| dict(values).unwrap().set(k, v));
            release(saved);
        }
        Store { values, changed: false }
    });
    Some(f(store))
}

extern "C" fn copy_value(key: Id, app: Id, user: Id, _host: Id) -> Id {
    with(app, user, |s| retain(dict(s.values).and_then(|d| d.get(key)).unwrap_or(0))).unwrap_or(0)
}
extern "C" fn copy_keys(app: Id, user: Id, _host: Id) -> Id {
    let keys = with(app, user, |s| dict(s.values).map_or(Vec::new(), |d| d.entries.iter().map(|e| e.0).collect())).unwrap_or_default();
    if keys.is_empty() { 0 } else { array(keys) }
}
fn put(s: &mut Store, key: Id, value: Id) {
    if value == 0 {
        msg1(s.values, sel!("removeObjectForKey:"), key);
    } else {
        dict(s.values).unwrap().set(key, value);
    }
    s.changed = true;
}
extern "C" fn set_value(key: Id, value: Id, app: Id, user: Id, _host: Id) {
    with(app, user, |s| put(s, key, value));
}
extern "C" fn set_multiple(values: Id, removed: Id, app: Id, user: Id, _host: Id) {
    with(app, user, |s| {
        dict(values).iter().flat_map(|d| &d.entries).for_each(|&(k, v)| put(s, k, v));
        if removed != 0 {
            items(removed).iter().for_each(|&k| put(s, k, 0));
        }
    });
}
/// Writes what changed, beside the old file first: a full disk must not cost the settings.
extern "C" fn synchronize(app: Id, user: Id, _host: Id) -> bool {
    with(app, user, |s| {
        if !s.changed {
            return true;
        }
        let to = file(&name(app));
        let new = to.with_extension("plist.new");
        let _ = std::fs::create_dir_all(to.parent().unwrap());
        let written = std::fs::write(&new, plist(s.values)).and_then(|()| std::fs::rename(&new, &to));
        if let Err(e) = &written {
            eprintln!("starlight-rt: {}: {e}", to.display());
        }
        s.changed = written.is_err();
        !s.changed
    })
    .unwrap_or(true)
}

// ---- property lists as XML ----

pub fn plist(value: Id) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n");
    element(value, &mut out);
    out + "</plist>\n"
}
fn escaped(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}
fn element(value: Id, out: &mut String) {
    let is = |name: &str| {
        let mut c = isa(value);
        while !c.is_null() && class_name(c) != name {
            c = unsafe { (*c).superclass };
        }
        !c.is_null()
    };
    if let Some(d) = dict(value) {
        *out += "<dict>\n";
        for &(k, v) in &d.entries {
            let _ = writeln!(out, "<key>{}</key>", escaped(&string(k)));
            element(v, out);
        }
        *out += "</dict>\n";
    } else if is("NSArray") {
        *out += "<array>\n";
        items(value).iter().for_each(|&v| element(v, out));
        *out += "</array>\n";
    } else {
        let _ = if is("NSData") {
            writeln!(out, "<data>{}</data>", base64(bytes_of(value)))
        } else if is("NSDate") {
            writeln!(out, "<date>{}</date>", utc(date_of(value)))
        } else if is("NSNumber") {
            match num(value) {
                Num::Int(i) => writeln!(out, "<integer>{i}</integer>"),
                Num::Float(f) => writeln!(out, "<real>{f:?}</real>"),
                Num::Bool(b) => writeln!(out, "<{b}/>"),
            }
        } else {
            writeln!(out, "<string>{}</string>", escaped(&string(value)))
        };
    }
}
fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { DIGITS[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}
fn utc(unix: f64) -> String {
    let t = unix as libc::time_t;
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::gmtime_r(&t, &mut tm);
        format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
    }
}
extern "C" fn plist_data(_a: usize, value: Id, _format: isize, _options: usize, _error: *mut Id) -> Id {
    data(plist(value).into_bytes())
}
extern "C" fn plist_value(_a: usize, bytes: Id, _options: usize, _format: *mut isize, _error: *mut Id) -> Id {
    parse_plist(bytes_of(bytes)).unwrap_or(0)
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    vec![
        ("_CFPreferencesCopyValue", copy_value as *const () as usize),
        ("_CFPreferencesCopyKeyList", copy_keys as *const () as usize),
        ("_CFPreferencesSetValue", set_value as *const () as usize),
        ("_CFPreferencesSetMultiple", set_multiple as *const () as usize),
        ("_CFPreferencesSynchronize", synchronize as *const () as usize),
        ("_CFPropertyListCreateData", plist_data as *const () as usize),
        ("_CFPropertyListCreateWithData", plist_value as *const () as usize),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::objc::collections::number;
    use crate::objc::foundation::nsstring;

    #[test]
    fn a_saved_date_outlives_its_reading() {
        crate::objc::symbols();
        let pool = pool_push();
        let read = parse_plist(b"<plist version=\"1.0\"><dict><key>a</key><date>2026-12-26T12:00:00Z</date></dict></plist>").unwrap();
        let date = dict(read).unwrap().entries[0].1;
        assert_eq!(retain_count(date), 2); // the dictionary's, and the pool's until it is emptied
        pool_pop(pool);
        assert_eq!((retain_count(date), date_of(date)), (1, 1_798_286_400.0));
    }
    #[test]
    fn plists_come_back() {
        crate::objc::foundation::init();
        let list = array(vec![nsstring("a & <b>"), number(Num::Bool(true)), number(Num::Float(1.0)), super::super::collections::date(1_798_194_030.0), data(b"hello wide world".to_vec())]);
        let d = dictionary_from(&[(nsstring("list"), list), (nsstring("n"), number(Num::Int(-7)))], "NSDictionary");
        let text = plist(d);
        let back = parse_plist(text.as_bytes()).unwrap();
        assert_eq!(plist(back), text);
        let list = dict(back).unwrap().get(nsstring("list")).unwrap();
        assert_eq!(string(items(list)[0]), "a & <b>");
        assert_eq!(bytes_of(items(list)[4]), b"hello wide world");
    }
}
