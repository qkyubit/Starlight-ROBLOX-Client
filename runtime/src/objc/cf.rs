//! CoreFoundation that Qt asks for (Roblox Studio): bundles, URLs, the locale and its formats, string access.
//! Toll-free bridging makes most of it a message to the NS object.

use super::collections::{bytes_of, date, date_of, dict, equal, items, num, Num};
use super::foundation::{nsstring, string};
use super::system::file_url;
use super::*;

extern "C" fn bundle_url(b: Id) -> Id {
    retain(msg0(b, sel!("bundleURL")))
}
extern "C" fn bundle_executable(b: Id) -> Id {
    file_url(&string(msg0(b, sel!("executablePath"))))
}
/// Qt looks for its plugins here first; Roblox keeps them in Contents/Plugins and says so in qt.conf.
extern "C" fn bundle_plugins(b: Id) -> Id {
    file_url(&string(msg0(b, sel!("builtInPlugInsPath"))))
}
extern "C" fn bundle_resource(b: Id, name: Id, kind: Id, folder: Id) -> Id {
    let path = {
        let f: extern "C" fn(Id, Sel, Id, Id, Id) -> Id = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
        f(b, sel!("pathForResource:ofType:inDirectory:"), name, kind, folder)
    };
    if path == 0 { 0 } else { file_url(&string(path)) }
}
extern "C" fn bundle_all() -> Id {
    static ALL: OnceLock<Id> = OnceLock::new();
    *ALL.get_or_init(|| super::collections::array(vec![retain(super::system::main_bundle())]))
}
/// Only the program's own bundle is known by its name.
extern "C" fn bundle_named(name: Id) -> Id {
    let main = super::system::main_bundle();
    let own = msg0(main, sel!("bundleIdentifier"));
    if own != 0 && name != 0 && string(own) == string(name) { main } else { 0 }
}
extern "C" fn bundle_info(b: Id, key: Id) -> Id {
    msg1(b, sel!("objectForInfoDictionaryKey:"), key)
}
extern "C" fn url_create(_a: usize, path: Id, _style: isize, _dir: bool) -> Id {
    file_url(&string(path))
}
/// CFURLCopyResourcePropertyForKey: no property is known (false).
extern "C" fn url_property(_url: Id, _key: Id, value: *mut Id, _error: *mut Id) -> bool {
    unsafe { *value = 0 };
    false
}
extern "C" fn url_absolute(url: Id) -> Id {
    retain(url) // ours always are
}
extern "C" fn url_path(url: Id, _style: isize) -> Id {
    retain(msg0(url, sel!("path")))
}

// ---- strings ----

extern "C" fn string_characters(s: Id, loc: isize, len: isize, out: *mut u16) {
    for (i, u) in string(s).encode_utf16().skip(loc.max(0) as usize).take(len.max(0) as usize).enumerate() {
        unsafe { *out.add(i) = u };
    }
}
extern "C" fn string_character(s: Id, i: isize) -> u16 {
    string(s).encode_utf16().nth(i.max(0) as usize).unwrap_or(0)
}

extern "C" fn string_file_system(_a: usize, path: *const c_char) -> Id {
    nsstring(&unsafe { CStr::from_ptr(path) }.to_string_lossy())
}
/// NULL: the caller copies the characters itself, as Apple asks callers to be ready for.
extern "C" fn string_characters_ptr(_s: Id) -> *const u16 {
    std::ptr::null()
}

// ---- locale: US English, like the rest of the runtime ----

extern "C" fn locale() -> Id {
    msg0(class_named("NSLocale").unwrap() as Id, sel!("currentLocale"))
}
extern "C" fn locale_copy() -> Id {
    retain(locale())
}
extern "C" fn locale_identifier(_l: Id) -> Id {
    static ID: std::sync::OnceLock<Id> = std::sync::OnceLock::new();
    *ID.get_or_init(|| nsstring("en_US"))
}
extern "C" fn locale_value(l: Id, key: Id) -> Id {
    static DOT: std::sync::OnceLock<[Id; 4]> = std::sync::OnceLock::new();
    let [dot, comma, dollar, usd] = *DOT.get_or_init(|| [".", ",", "$", "USD"].map(nsstring));
    match string(key).as_str() {
        "kCFLocaleDecimalSeparatorKey" | "kCFLocaleDecimalSeparator" => dot,
        "kCFLocaleGroupingSeparatorKey" | "kCFLocaleGroupingSeparator" => comma,
        "kCFLocaleCurrencySymbolKey" | "kCFLocaleCurrencySymbol" => dollar,
        "kCFLocaleCurrencyCodeKey" | "kCFLocaleCurrencyCode" => usd,
        _ => msg1(l, sel!("objectForKey:"), key),
    }
}

// ---- dates ----

const REFERENCE: f64 = 978_307_200.0;

extern "C" fn absolute_now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64()) - REFERENCE
}
extern "C" fn date_create(_a: usize, at: f64) -> Id {
    retain(date(at + REFERENCE))
}
extern "C" fn date_absolute(d: Id) -> f64 {
    date_of(d) - REFERENCE
}
/// The zone's name is all that Qt wants of it, so the name stands for the zone.
extern "C" fn time_zone() -> Id {
    let zone = std::fs::read_link("/etc/localtime").ok().and_then(|p| p.to_str()?.split_once("zoneinfo/").map(|(_, z)| z.to_owned()));
    nsstring(&std::env::var("TZ").ok().filter(|z| z.contains('/')).or(zone).unwrap_or("UTC".into()))
}
extern "C" fn time_zone_name(zone: Id) -> Id {
    zone
}
extern "C" fn calendar() -> Id {
    create_instance(class_named("NSObject").unwrap())
}
extern "C" fn first_weekday(_c: Id) -> isize {
    1
}
/// A date formatter: its pattern as Apple writes it, and as strftime does. Styles: 0 none, 1 short to 4 full.
struct DateFormat(Id, String);
extern "C" fn date_formatter(_a: usize, _locale: Id, date: isize, time: isize) -> Id {
    let day = match date { 0 => ("", ""), 1 => ("M/d/yy", "%-m/%-d/%y"), 2 => ("MMM d, y", "%b %-d, %Y"), 3 => ("MMMM d, y", "%B %-d, %Y"), _ => ("EEEE, MMMM d, y", "%A, %B %-d, %Y") };
    let clock = match time { 0 => ("", ""), 1 => ("h:mm a", "%-I:%M %p"), 2 => ("h:mm:ss a", "%-I:%M:%S %p"), _ => ("h:mm:ss a z", "%-I:%M:%S %p %Z") };
    let both = |a: &str, b: &str| if a.is_empty() || b.is_empty() { format!("{a}{b}") } else { format!("{a}, {b}") };
    let obj = create_instance(class_named("NSObject").unwrap());
    set_state(obj, DateFormat(nsstring(&both(day.0, clock.0)), both(day.1, clock.1)));
    obj
}
extern "C" fn date_pattern(f: Id) -> Id {
    state::<DateFormat>(f).map_or(0, |f| f.0)
}
extern "C" fn date_text(_a: usize, f: Id, d: Id) -> Id {
    let Some(f) = state::<DateFormat>(f) else { return 0 };
    let (t, pattern) = (date_of(d) as libc::time_t, std::ffi::CString::new(f.1.as_str()).unwrap());
    let mut out = [0u8; 128];
    let n = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        libc::strftime(out.as_mut_ptr().cast(), out.len(), pattern.as_ptr(), &tm)
    };
    nsstring(&String::from_utf8_lossy(&out[..n]))
}
/// CFDateFormatterCopyProperty, bookmarks and the like: nothing there, which their callers expect.
extern "C" fn nothing() -> usize {
    0
}

// ---- types, data, arrays ----

extern "C" fn number_is_float(n: Id) -> bool {
    matches!(num(n), Num::Float(_))
}
extern "C" fn number_kind(n: Id) -> isize {
    match num(n) { Num::Int(_) => 4, Num::Float(_) => 6, Num::Bool(_) => 7 }
}
extern "C" fn data_length(d: Id) -> isize {
    bytes_of(d).len() as isize
}
extern "C" fn data_bytes(d: Id, from: isize, len: isize, out: *mut u8) {
    let bytes = &bytes_of(d)[from as usize..(from + len) as usize];
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len()) };
}
extern "C" fn data_mutable(_a: usize, _capacity: isize) -> Id {
    msg0(class_named("NSMutableData").unwrap_or(class_named("NSData").unwrap()) as Id, sel!("new"))
}
extern "C" fn array_mutable(_a: usize, _capacity: isize, _callbacks: usize) -> Id {
    super::collections::array_from(Vec::new(), "NSMutableArray")
}
extern "C" fn array_append(a: Id, value: Id) {
    msg1(a, sel!("addObject:"), value);
}
extern "C" fn array_append_all(a: Id, from: Id, at: isize, len: isize) {
    items(from).iter().skip(at as usize).take(len as usize).for_each(|&o| array_append(a, o));
}
extern "C" fn array_value(a: Id, i: isize) -> Id {
    items(a).get(i as usize).copied().unwrap_or(0)
}
extern "C" fn array_contains(a: Id, at: isize, len: isize, value: Id) -> bool {
    items(a).iter().skip(at as usize).take(len as usize).any(|&o| equal(o, value))
}
extern "C" fn dict_contains(d: Id, key: Id) -> bool {
    dict(d).is_some_and(|d| d.get(key).is_some())
}
extern "C" fn dict_add(d: Id, key: Id, value: Id) {
    if let Some(d) = dict(d).filter(|d| d.get(key).is_none()) {
        d.set(key, value);
    }
}
extern "C" fn boolean(n: Id) -> bool {
    num(n).into_f64() != 0.0
}
extern "C" fn dict_all(d: Id, keys: *mut Id, values: *mut Id) {
    for (i, &(k, v)) in dict(d).iter().flat_map(|d| &d.entries).enumerate() {
        unsafe {
            if !keys.is_null() {
                *keys.add(i) = k;
            }
            if !values.is_null() {
                *values.add(i) = v;
            }
        }
    }
}
extern "C" fn uuid_from_bytes(_a: usize, low: u64, high: u64) -> Id {
    super::system::uuid_object((u128::from(high) << 64 | u128::from(low)).to_le_bytes())
}
extern "C" fn uuid_to_bytes(u: Id) -> u128 {
    u128::from_le_bytes(super::system::uuid_bytes(u))
}
extern "C" fn string_compare(a: Id, b: Id, options: u32) -> isize {
    let fold = |s: Id| if options & 1 != 0 { string(s).to_lowercase() } else { string(s) };
    fold(a).cmp(&fold(b)) as isize
}
extern "C" fn string_has_prefix(s: Id, prefix: Id) -> bool {
    string(s).starts_with(&string(prefix))
}
extern "C" fn string_has_suffix(s: Id, suffix: Id) -> bool {
    string(s).ends_with(&string(suffix))
}
extern "C" fn url_with_string(_a: usize, text: Id, _base: Id) -> Id {
    retain(msg1(class_named("NSURL").unwrap() as Id, sel!("URLWithString:"), text))
}
extern "C" fn url_text(url: Id) -> Id {
    msg0(url, sel!("absoluteString"))
}
extern "C" fn url_from_bytes(_a: usize, path: *const u8, len: isize, _dir: bool) -> Id {
    file_url(&String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(path, len as usize) }))
}
extern "C" fn url_parent(_a: usize, url: Id) -> Id {
    let path = string(msg0(url, sel!("path")));
    file_url(path.trim_end_matches('/').rsplit_once('/').map_or("/", |(dir, _)| if dir.is_empty() { "/" } else { dir }))
}
/// Mounted disks: none are named (kCFURLEnumeratorEnd).
extern "C" fn volumes_next(_e: Id, _url: *mut Id, _error: *mut Id) -> isize {
    2
}
macro_rules! type_ids {
    ($($name:ident = $class:literal),*) => { $(extern "C" fn $name() -> usize { super::collections::type_id($class) })* };
}
type_ids!(array_type = "NSArray", dict_type = "NSDictionary", data_type = "NSData", date_type = "NSDate", set_type = "NSSet", url_type = "NSURL",
    uuid_type = "NSUUID", boolean_type = "__NSCFBoolean", bag_type = "CFBag");

/// A number formatter only ever gets asked for plain decimal text here.
extern "C" fn number_formatter(_a: usize, _locale: Id, _style: isize) -> Id {
    create_instance(class_named("NSObject").unwrap())
}
extern "C" fn number_text(_a: usize, _f: Id, _kind: isize, value: *const std::ffi::c_void) -> Id {
    // ponytail: kCFNumberIntType and SInt32 as Qt passes them; the other kinds when something asks
    nsstring(&unsafe { *(value as *const i32) }.to_string())
}
extern "C" fn number_text_of(_a: usize, _f: Id, n: Id) -> Id {
    nsstring(&string(msg0(n, sel!("stringValue"))))
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

// Unicode Utilities' collator: how Qt sorts names. Options: 1 << 3 ignores case, 1 << 17 reads digits as numbers.
extern "C" fn collator_create(_locale: usize, _variant: u32, options: u32, out: *mut usize) -> i32 {
    unsafe { *out = Box::into_raw(Box::new(options)) as usize };
    0
}
extern "C" fn collator_dispose(collator: *mut usize) -> i32 {
    unsafe {
        if *collator != 0 {
            drop(Box::from_raw(*collator as *mut u32));
            *collator = 0;
        }
    }
    0
}
extern "C" fn collator_compare(collator: *const u32, a: *const u16, a_len: usize, b: *const u16, b_len: usize, same: *mut bool, order: *mut i32) -> i32 {
    let text = |p: *const u16, n: usize| if n == 0 { String::new() } else { String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n) }) };
    let o = compare_names(&text(a, a_len), &text(b, b_len), if collator.is_null() { 0 } else { unsafe { *collator } });
    unsafe {
        if !same.is_null() {
            *same = o.is_eq();
        }
        if !order.is_null() {
            *order = o as i32;
        }
    }
    0
}
/// As people sort names: letters before their case, and "Part9" before "Part10" if asked for.
fn compare_names(a: &str, b: &str, options: u32) -> std::cmp::Ordering {
    /// The text in lower case, with runs of digits as (length, digits) so that they compare as numbers, before all letters.
    fn key(text: &str, numbers: bool) -> Vec<(usize, String)> {
        let mut out: Vec<(usize, String)> = Vec::new();
        for c in text.chars().flat_map(char::to_lowercase) {
            match out.last_mut() {
                Some((n, run)) if numbers && c.is_ascii_digit() && *n != usize::MAX => {
                    if run == "0" { run.clear() } else { *n += 1 }
                    run.push(c);
                }
                _ => out.push((if numbers && c.is_ascii_digit() { 1 } else { usize::MAX }, c.into())),
            }
        }
        out
    }
    let numbers = options & (1 << 17) != 0;
    let o = key(a, numbers).cmp(&key(b, numbers));
    if options & (1 << 3) != 0 { o } else { o.then_with(|| b.cmp(a)) }
}
extern "C" fn locale_ref(_name: *const u8, out: *mut usize) -> i32 {
    unsafe { *out = 1 };
    0
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    table! {
        "_UCCreateCollator" => collator_create, "_UCDisposeCollator" => collator_dispose, "_UCCompareText" => collator_compare,
        "_LocaleRefFromLocaleString" => locale_ref,
        "_CFBundleCopyBundleURL" => bundle_url, "_CFBundleCopyResourceURL" => bundle_resource, "_CFBundleGetAllBundles" => bundle_all,
        "_CFBundleGetBundleWithIdentifier" => bundle_named, "_CFBundleCopyExecutableURL" => bundle_executable,
        "_CFBundleCopyBuiltInPlugInsURL" => bundle_plugins, "_CFBundleGetValueForInfoDictionaryKey" => bundle_info,
        "_CFURLCreateWithFileSystemPath" => url_create, "_CFURLCopyAbsoluteURL" => url_absolute, "_CFURLCopyResourcePropertyForKey" => url_property,
        "_CFStringCreateWithFileSystemRepresentation" => string_file_system, "_CFStringGetCharactersPtr" => string_characters_ptr,
        "_CFURLCopyFileSystemPath" => url_path,
        "_CFStringGetCharacters" => string_characters, "_CFStringGetCharacterAtIndex" => string_character,
        "_CFLocaleCopyCurrent" => locale_copy, "_CFLocaleGetIdentifier" => locale_identifier, "_CFLocaleGetValue" => locale_value,
        "_CFNumberFormatterCreate" => number_formatter, "_CFNumberFormatterCreateStringWithValue" => number_text,
        "_CFNumberFormatterCreateStringWithNumber" => number_text_of, "_CFNumberFormatterSetProperty" => nothing,
        "_CFAbsoluteTimeGetCurrent" => absolute_now, "_CFDateCreate" => date_create, "_CFDateGetAbsoluteTime" => date_absolute,
        "_CFTimeZoneCopyDefault" => time_zone, "_CFTimeZoneCopySystem" => time_zone, "_CFTimeZoneGetName" => time_zone_name,
        "_CFCalendarCopyCurrent" => calendar, "_CFCalendarGetFirstWeekday" => first_weekday,
        "_CFDateFormatterCreate" => date_formatter, "_CFDateFormatterGetFormat" => date_pattern,
        "_CFDateFormatterCreateStringWithDate" => date_text, "_CFDateFormatterCopyProperty" => nothing,
        "_CFNumberIsFloatType" => number_is_float, "_CFNumberGetType" => number_kind,
        "_CFDataGetLength" => data_length, "_CFDataGetBytes" => data_bytes, "_CFDataCreateMutable" => data_mutable,
        "_CFArrayCreateMutable" => array_mutable, "_CFArrayAppendValue" => array_append, "_CFArrayAppendArray" => array_append_all,
        "_CFArrayGetValueAtIndex" => array_value, "_CFArrayContainsValue" => array_contains,
        "_CFDictionaryContainsKey" => dict_contains, "_CFDictionaryAddValue" => dict_add, "_CFBooleanGetValue" => boolean, "_CFDictionaryGetKeysAndValues" => dict_all,
        "_CFUUIDCreateFromUUIDBytes" => uuid_from_bytes, "_CFUUIDGetUUIDBytes" => uuid_to_bytes,
        "_CFStringCompare" => string_compare, "_CFStringHasPrefix" => string_has_prefix, "_CFStringHasSuffix" => string_has_suffix,
        "_CFURLCreateWithString" => url_with_string, "_CFURLGetString" => url_text, "_CFURLCreateFromFileSystemRepresentation" => url_from_bytes,
        "_CFURLCreateCopyDeletingLastPathComponent" => url_parent, "_CFURLCreateBookmarkDataFromFile" => nothing,
        "_CFURLEnumeratorCreateForMountedVolumes" => calendar, "_CFURLEnumeratorGetNextURL" => volumes_next,
        "_CFURLCreateByResolvingBookmarkData" => nothing, "_CFURLCopyResourcePropertiesForKeys" => nothing,
        "_CFArrayGetTypeID" => array_type, "_CFDictionaryGetTypeID" => dict_type, "_CFDataGetTypeID" => data_type, "_CFDateGetTypeID" => date_type,
        "_CFSetGetTypeID" => set_type, "_CFURLGetTypeID" => url_type, "_CFUUIDGetTypeID" => uuid_type, "_CFBooleanGetTypeID" => boolean_type,
        "_CFBagGetTypeID" => bag_type,
    }
}

#[cfg(test)]
mod tests {
    use super::compare_names;
    use std::cmp::Ordering::*;

    #[test]
    fn names_sort_as_people_do() {
        assert_eq!(compare_names("Part10", "part9", 1 << 17), Greater);
        assert_eq!(compare_names("Part10", "part9", 0), Less);
        assert_eq!(compare_names("Part007", "Part7", 1 << 17 | 1 << 3), Equal);
        assert_eq!((compare_names("Ab", "aB", 1 << 3), compare_names("a", "A", 0)), (Equal, Less));
        assert_eq!((compare_names("a", "B", 0), compare_names("1", "a", 1 << 17)), (Less, Less));
    }
}
