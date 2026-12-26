//! Process-level Foundation: bundles and property lists, URLs, process info, files,
//! user defaults, threads, locks, notifications, errors, Apple events, plus the matching
//! CoreFoundation calls. The guest's home (~/Library/...) is $STARLIGHT_HOME, by default
//! $XDG_DATA_HOME/starlight/home.

use super::collections::{Num, array, dict, dictionary_from, number};
use super::foundation::{nsstring, string, utf8_ptr};
use super::*;

fn new_of(class: &str) -> Id {
    create_instance(class_named(class).unwrap())
}

pub fn home() -> String {
    std::env::var("STARLIGHT_HOME").unwrap_or_else(|_| {
        let base = std::env::var("XDG_DATA_HOME").unwrap_or_else(|_| format!("{}/.local/share", std::env::var("HOME").unwrap_or_default()));
        format!("{base}/starlight/home")
    })
}

// ---- property lists -------------------------------------------------------------------------

/// Parses an XML or binary property list into Foundation objects (retain count 1).
pub fn parse_plist(bytes: &[u8]) -> Option<Id> {
    if bytes.starts_with(b"bplist00") { binary_plist(bytes) } else { xml_plist(&String::from_utf8_lossy(bytes)) }
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

fn xml_plist(text: &str) -> Option<Id> {
    let start = text.find("<plist")?;
    let body = &text[text[start..].find('>')? + start + 1..];
    let mut pos = 0;
    xml_value(body, &mut pos)
}

/// The next tag at or after `pos`: (name, self-closing, end of tag).
fn next_tag(s: &str, pos: &mut usize) -> Option<(String, bool)> {
    loop {
        let open = s[*pos..].find('<')? + *pos;
        let close = s[open..].find('>')? + open;
        *pos = close + 1;
        let tag = &s[open + 1..close];
        if tag.starts_with('?') || tag.starts_with('!') {
            continue;
        }
        let self_closing = tag.ends_with('/');
        let name = tag.trim_end_matches('/').split_whitespace().next().unwrap_or("").to_owned();
        return Some((name, self_closing));
    }
}

fn xml_text(s: &str, pos: &mut usize, name: &str) -> String {
    let end = s[*pos..].find(&format!("</{name}>")).map_or(s.len(), |e| e + *pos);
    let t = unescape(&s[*pos..end]);
    *pos = (end + name.len() + 3).min(s.len());
    t
}

fn xml_value(s: &str, pos: &mut usize) -> Option<Id> {
    let (name, empty) = next_tag(s, pos)?;
    Some(match name.as_str() {
        "dict" => {
            let mut entries = Vec::new();
            if !empty {
                loop {
                    let save = *pos;
                    let (tag, _) = next_tag(s, pos)?;
                    if tag == "/dict" {
                        break;
                    }
                    if tag != "key" {
                        *pos = save;
                        return None;
                    }
                    let key = nsstring(&xml_text(s, pos, "key"));
                    let value = xml_value(s, pos)?;
                    entries.push((key, value));
                }
            }
            let d = dictionary_from(&entries, "NSDictionary");
            entries.into_iter().for_each(|(k, v)| {
                release(k);
                release(v);
            });
            d
        }
        "array" => {
            let mut v = Vec::new();
            if !empty {
                loop {
                    let save = *pos;
                    if next_tag(s, pos)?.0 == "/array" {
                        break;
                    }
                    *pos = save;
                    v.push(xml_value(s, pos)?);
                }
            }
            let a = array(v.clone());
            v.into_iter().for_each(|o| release(o));
            a
        }
        "string" if empty => nsstring(""),
        "string" => nsstring(&xml_text(s, pos, "string")),
        "integer" => number(Num::Int(xml_text(s, pos, "integer").trim().parse().unwrap_or(0))),
        "real" => number(Num::Float(xml_text(s, pos, "real").trim().parse().unwrap_or(0.0))),
        "true" => number(Num::Bool(true)),
        "false" => number(Num::Bool(false)),
        "data" => {
            let text: String = xml_text(s, pos, "data").chars().filter(|c| !c.is_whitespace()).collect();
            super::collections::data(base64(&text))
        }
        "date" => retain(super::collections::date(from_utc(&xml_text(s, pos, "date")))),
        _ => return None,
    })
}

/// "2026-12-25T10:20:30Z" in Unix seconds.
fn from_utc(text: &str) -> f64 {
    let n: Vec<i32> = text.split(|c: char| !c.is_ascii_digit()).filter_map(|p| p.parse().ok()).collect();
    let [year, month, day, hour, min, sec] = n[..] else { return 0.0 };
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        (tm.tm_year, tm.tm_mon, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec) = (year - 1900, month - 1, day, hour, min, sec);
        libc::timegm(&mut tm) as f64
    }
}
fn base64(s: &str) -> Vec<u8> {
    let val = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let bits: Vec<u8> = s.bytes().filter_map(val).collect();
    bits.chunks(4)
        .flat_map(|c| {
            let n = c.iter().fold(0u32, |acc, &v| acc << 6 | v as u32) << (6 * (4 - c.len()));
            let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
            bytes[..c.len().saturating_sub(1)].to_vec()
        })
        .collect()
}

fn binary_plist(b: &[u8]) -> Option<Id> {
    let t = b.get(b.len().checked_sub(32)?..)?;
    let (offset_size, ref_size) = (t[6] as usize, t[7] as usize);
    let be = |s: &[u8]| s.iter().fold(0u64, |acc, &x| acc << 8 | x as u64);
    let (count, top, table) = (be(&t[8..16]) as usize, be(&t[16..24]) as usize, be(&t[24..32]) as usize);
    let offset = |i: usize| -> Option<usize> { Some(be(b.get(table + i * offset_size..table + (i + 1) * offset_size)?) as usize) };
    fn object(b: &[u8], i: usize, count: usize, ref_size: usize, offset: &dyn Fn(usize) -> Option<usize>, depth: u32) -> Option<Id> {
        if i >= count || depth > 64 {
            return None;
        }
        let be = |s: &[u8]| s.iter().fold(0u64, |acc, &x| acc << 8 | x as u64);
        let at = offset(i)?;
        let marker = *b.get(at)?;
        let (kind, low) = (marker >> 4, (marker & 0xF) as usize);
        // A length nibble of 15 means an int object follows with the real length.
        let length = |at: usize| -> Option<(usize, usize)> {
            if low != 0xF {
                return Some((low, at + 1));
            }
            let int_marker = *b.get(at + 1)?;
            let n = 1usize << (int_marker & 0xF);
            Some((be(b.get(at + 2..at + 2 + n)?) as usize, at + 2 + n))
        };
        Some(match kind {
            0x0 => match marker {
                0x08 => number(Num::Bool(false)),
                0x09 => number(Num::Bool(true)),
                _ => return None,
            },
            0x1 => {
                let n = 1usize << low;
                let raw = be(b.get(at + 1..at + 1 + n)?);
                number(Num::Int(raw as i64)) // 1/2/4-byte ints are unsigned, 8-byte signed: both fit
            }
            0x2 => {
                let n = 1usize << low;
                let raw = be(b.get(at + 1..at + 1 + n)?);
                number(Num::Float(if n == 4 { f32::from_bits(raw as u32) as f64 } else { f64::from_bits(raw) }))
            }
            0x3 => number(Num::Float(f64::from_bits(be(b.get(at + 1..at + 9)?)))),
            0x4 => {
                let (n, start) = length(at)?;
                super::collections::data(b.get(start..start + n)?.to_vec())
            }
            0x5 => {
                let (n, start) = length(at)?;
                nsstring(&String::from_utf8_lossy(b.get(start..start + n)?))
            }
            0x6 => {
                let (n, start) = length(at)?;
                let units: Vec<u16> = b.get(start..start + n * 2)?.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
                nsstring(&String::from_utf16_lossy(&units))
            }
            // Keyed-archiver UID: represented as Foundation does, { "CF$UID" = n }.
            0x8 => {
                let uid = be(b.get(at + 1..at + 2 + low)?) as i64;
                let (k, v) = (nsstring("CF$UID"), number(Num::Int(uid)));
                let d = dictionary_from(&[(k, v)], "NSDictionary");
                release(k);
                release(v);
                d
            }
            0xA | 0xC => {
                let (n, start) = length(at)?;
                let mut v = Vec::new();
                for k in 0..n {
                    let r = be(b.get(start + k * ref_size..start + (k + 1) * ref_size)?) as usize;
                    v.push(object(b, r, count, ref_size, offset, depth + 1)?);
                }
                let a = array(v.clone());
                v.into_iter().for_each(|o| release(o));
                a
            }
            0xD => {
                let (n, start) = length(at)?;
                let mut entries = Vec::new();
                for k in 0..n {
                    let kr = be(b.get(start + k * ref_size..start + (k + 1) * ref_size)?) as usize;
                    let vr = be(b.get(start + (n + k) * ref_size..start + (n + k + 1) * ref_size)?) as usize;
                    entries.push((object(b, kr, count, ref_size, offset, depth + 1)?, object(b, vr, count, ref_size, offset, depth + 1)?));
                }
                let d = dictionary_from(&entries, "NSDictionary");
                entries.into_iter().for_each(|(k, v)| {
                    release(k);
                    release(v);
                });
                d
            }
            _ => return None,
        })
    }
    object(b, top, count, ref_size, &offset, 0)
}

// ---- NSBundle -------------------------------------------------------------------------------

struct Bundle {
    path: String,
    info: Id,
}

fn bundle_at(path: &str) -> Option<Id> {
    if !std::path::Path::new(path).is_dir() {
        return None;
    }
    let info = [format!("{path}/Contents/Info.plist"), format!("{path}/Resources/Info.plist"), format!("{path}/Info.plist")]
        .iter()
        .find_map(|p| std::fs::read(p).ok().and_then(|b| parse_plist(&b)))
        .unwrap_or_else(|| dictionary_from(&[], "NSDictionary"));
    let obj = new_of("NSBundle");
    set_state(obj, Bundle { path: path.to_owned(), info });
    Some(obj)
}

/// The .app holding the guest executable (…/X.app/Contents/MacOS/X).
pub fn main_bundle() -> Id {
    static MAIN: OnceLock<usize> = OnceLock::new();
    *MAIN.get_or_init(|| {
        let exe = crate::shims::executable_path().to_string_lossy().into_owned();
        let p = std::path::Path::new(&exe);
        let app = p.parent().filter(|d| d.ends_with("Contents/MacOS")).and_then(|d| d.parent()?.parent()).unwrap_or_else(|| p.parent().unwrap_or(p));
        bundle_at(&app.to_string_lossy()).unwrap_or(0)
    })
}

fn bundle(this: Id) -> Option<&'static mut Bundle> {
    state::<Bundle>(this)
}
fn bundle_path(this: Id) -> String {
    bundle(this).map_or(String::new(), |b| b.path.clone())
}
fn resource_dir(this: Id) -> String {
    let p = bundle_path(this);
    if std::path::Path::new(&format!("{p}/Contents")).is_dir() { format!("{p}/Contents/Resources") } else { p }
}
fn info_value(this: Id, key: &str) -> Id {
    let info = bundle(this).map_or(0, |b| b.info);
    let k = nsstring(key);
    let v = dict(info).and_then(|d| d.get(k)).unwrap_or(0);
    release(k);
    v
}
fn s(text: &str) -> Id {
    autorelease(nsstring(text))
}

extern "C" fn b_main(_cls: Id, _: Sel) -> Id {
    main_bundle()
}
extern "C" fn b_with_path(_cls: Id, _: Sel, path: Id) -> Id {
    bundle_at(&string(path)).map_or(0, |o| autorelease(o))
}
extern "C" fn b_with_identifier(_cls: Id, _: Sel, ident: Id) -> Id {
    let main = main_bundle();
    if string(info_value(main, "CFBundleIdentifier")) == string(ident) { main } else { 0 }
}
extern "C" fn b_path(this: Id, _: Sel) -> Id {
    s(&bundle_path(this))
}
extern "C" fn b_resource_path(this: Id, _: Sel) -> Id {
    s(&resource_dir(this))
}
extern "C" fn b_executable_path(this: Id, _: Sel) -> Id {
    let name = string(info_value(this, "CFBundleExecutable"));
    s(&format!("{}/Contents/MacOS/{name}", bundle_path(this)))
}
extern "C" fn b_executable_url(this: Id, cmd: Sel) -> Id {
    autorelease(file_url(&string(b_executable_path(this, cmd))))
}
extern "C" fn b_frameworks_path(this: Id, _: Sel) -> Id {
    s(&format!("{}/Contents/Frameworks", bundle_path(this)))
}
extern "C" fn b_plugins_path(this: Id, _: Sel) -> Id {
    s(&format!("{}/Contents/PlugIns", bundle_path(this)))
}
extern "C" fn b_url(this: Id, _: Sel) -> Id {
    autorelease(file_url(&bundle_path(this)))
}
extern "C" fn b_resource_url(this: Id, _: Sel) -> Id {
    autorelease(file_url(&resource_dir(this)))
}
extern "C" fn b_identifier(this: Id, _: Sel) -> Id {
    info_value(this, "CFBundleIdentifier")
}
extern "C" fn b_info(this: Id, _: Sel) -> Id {
    bundle(this).map_or(0, |b| b.info)
}
extern "C" fn b_info_key(this: Id, _: Sel, key: Id) -> Id {
    info_value(this, &string(key))
}
fn resource(this: Id, name: Id, ext: Id, dir: Id) -> Option<String> {
    let file = if ext == 0 || string(ext).is_empty() { string(name) } else { format!("{}.{}", string(name), string(ext)) };
    let base = resource_dir(this);
    let sub = if dir == 0 { String::new() } else { format!("/{}", string(dir)) };
    [format!("{base}{sub}/{file}"), format!("{base}{sub}/en.lproj/{file}"), format!("{base}{sub}/Base.lproj/{file}")]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())
}
extern "C" fn b_path_for_resource(this: Id, _: Sel, name: Id, ext: Id) -> Id {
    resource(this, name, ext, 0).map_or(0, |p| s(&p))
}
extern "C" fn b_path_for_resource_dir(this: Id, _: Sel, name: Id, ext: Id, dir: Id) -> Id {
    resource(this, name, ext, dir).map_or(0, |p| s(&p))
}
extern "C" fn b_url_for_resource(this: Id, _: Sel, name: Id, ext: Id) -> Id {
    resource(this, name, ext, 0).map_or(0, |p| autorelease(file_url(&p)))
}
/// Localized strings: the value (or the key) until .strings tables are read.
extern "C" fn b_localized(_this: Id, _: Sel, key: Id, value: Id, _table: Id) -> Id {
    if value != 0 && !string(value).is_empty() { value } else { key }
}
extern "C" fn b_localizations(_this: Id, _: Sel) -> Id {
    let en = nsstring("en");
    let a = autorelease(array(vec![en]));
    release(en);
    a
}
extern "C" fn b_yes(_this: Id, _: Sel) -> bool {
    true
}
extern "C" fn b_principal(this: Id, _: Sel) -> Id {
    class_named(&string(info_value(this, "NSPrincipalClass"))).map_or(0, |c| c as Id)
}

// ---- NSURL ----------------------------------------------------------------------------------

struct Url {
    text: String,
}

pub fn file_url(path: &str) -> Id {
    let obj = new_of("NSURL");
    set_state(obj, Url { text: format!("file://{path}") });
    obj
}
fn url_text(this: Id) -> String {
    state::<Url>(this).map_or(String::new(), |u| u.text.clone())
}
/// +[NSString stringWithContentsOfURL:encoding:error:] for file URLs (Roblox reads builtins.shaders this way).
extern "C" fn str_with_contents_of_url(_cls: Id, _: Sel, url: Id, _enc: usize, error: *mut Id) -> Id {
    match std::fs::read_to_string(url_path(url)) {
        Ok(text) => autorelease(nsstring(&text)),
        Err(_) => {
            if !error.is_null() {
                unsafe { *error = 0 };
            }
            0
        }
    }
}
fn url_path(this: Id) -> String {
    let t = url_text(this);
    let rest = t.split_once("://").map_or(t.as_str(), |(_, r)| r);
    let path = if t.starts_with("file://") { rest } else { rest.find('/').map_or("", |i| &rest[i..]) };
    path.split(['?', '#']).next().unwrap_or("").to_owned()
}
extern "C" fn url_resource_values(_this: Id, _: Sel, _keys: Id, _error: *mut Id) -> Id {
    autorelease(dict_empty())
}
extern "C" fn url_file(_cls: Id, _: Sel, path: Id) -> Id {
    autorelease(file_url(&string(path)))
}
extern "C" fn url_file_dir(cls: Id, s_: Sel, path: Id, _dir: bool) -> Id {
    url_file(cls, s_, path)
}
extern "C" fn url_string(_cls: Id, _: Sel, text: Id) -> Id {
    if text == 0 {
        return 0;
    }
    let obj = new_of("NSURL");
    set_state(obj, Url { text: string(text) });
    autorelease(obj)
}
extern "C" fn url_init_file(this: Id, _: Sel, path: Id) -> Id {
    set_state(this, Url { text: format!("file://{}", string(path)) });
    this
}
extern "C" fn url_path_m(this: Id, _: Sel) -> Id {
    s(&url_path(this))
}
extern "C" fn url_absolute(this: Id, _: Sel) -> Id {
    s(&url_text(this))
}
extern "C" fn url_is_file(this: Id, _: Sel) -> bool {
    url_text(this).starts_with("file://")
}
extern "C" fn url_append(this: Id, _: Sel, comp: Id) -> Id {
    let obj = new_of("NSURL");
    set_state(obj, Url { text: format!("{}/{}", url_text(this).trim_end_matches('/'), string(comp)) });
    autorelease(obj)
}
extern "C" fn url_last(this: Id, _: Sel) -> Id {
    s(url_path(this).trim_end_matches('/').rsplit('/').next().unwrap_or(""))
}
extern "C" fn url_fs_rep(this: Id, _: Sel) -> *const c_char {
    utf8_ptr(s(&url_path(this)))
}
extern "C" fn url_scheme(this: Id, _: Sel) -> Id {
    s(url_text(this).split_once(':').map_or("", |(a, _)| a))
}
extern "C" fn url_host(this: Id, _: Sel) -> Id {
    let t = url_text(this);
    let rest = t.split_once("://").map_or("", |(_, r)| r);
    s(rest.split(['/', '?', '#', ':']).next().unwrap_or(""))
}
extern "C" fn url_query(this: Id, _: Sel) -> Id {
    url_text(this).split_once('?').map_or(0, |(_, q)| s(q.split('#').next().unwrap_or("")))
}

extern "C" fn url_standard(this: Id, _: Sel) -> Id {
    if !url_is_file(this, 0) {
        return this;
    }
    autorelease(file_url(&string(msg0(url_path_m(this, 0), sel!("stringByStandardizingPath")))))
}

/// NSURLComponents, put together by a program (Roblox Studio builds its cookie address with it).
extern "C" fn components_url(this: Id, _: Sel) -> Id {
    use super::reflect::get;
    let part = |name: &str, before: &str, after: &str| match get(this, sel(name)) {
        0 => String::new(),
        text => format!("{before}{}{after}", string(text)),
    };
    let port = match get(this, sel("port")) { 0 => String::new(), n => format!(":{}", super::collections::num(n).into_f64()) };
    let query = part("query", "?", "") + &part("percentEncodedQuery", "?", "");
    s_url(&format!("{}{}{port}{}{query}{}", part("scheme", "", ":"), part("host", "//", ""), part("path", "", ""), part("fragment", "#", "")))
}
fn s_url(text: &str) -> Id {
    url_string(0, 0, s(text))
}
extern "C" fn components_string(this: Id, cmd: Sel) -> Id {
    url_absolute(components_url(this, cmd), cmd)
}
extern "C" fn components_of(cls: Id, _: Sel, url: Id, _resolve: bool) -> Id {
    use super::reflect::set_object;
    let this = autorelease(msg0(cls, sel!("new")));
    for (name, value) in [("scheme", url_scheme(url, 0)), ("host", url_host(url, 0)), ("path", url_path_m(url, 0)), ("query", url_query(url, 0))] {
        if value != 0 {
            set_object(this, sel(&format!("set{}{}:", name[..1].to_uppercase(), &name[1..])), value);
        }
    }
    this
}
/// The query as NSURLQueryItems: name and value, both decoded. Studio reads its web pages' messages from them.
extern "C" fn components_items(this: Id, _: Sel) -> Id {
    use super::reflect::{get, set_object};
    let query = get(this, sel("query"));
    if query == 0 {
        return 0;
    }
    let decoded = |text: &str| msg0(s(text), sel!("stringByRemovingPercentEncoding"));
    let items = string(query).split('&').map(|part| {
        let (name, value) = part.split_once('=').map_or((part, 0), |(name, value)| (name, decoded(value)));
        let item = msg0(class_named("NSURLQueryItem").unwrap() as Id, sel!("new"));
        set_object(item, sel("setName:"), decoded(name));
        set_object(item, sel("setValue:"), value);
        item
    }).collect();
    autorelease(super::collections::array(items))
}
extern "C" fn components_of_string(cls: Id, cmd: Sel, text: Id) -> Id {
    components_of(cls, cmd, s_url(&string(text)), false)
}

// ---- NSProcessInfo --------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OsVersion {
    major: isize,
    minor: isize,
    patch: isize,
}
const OS: OsVersion = OsVersion { major: 15, minor: 0, patch: 0 };

pub fn singleton(slot: &'static AtomicUsize, class: &str) -> Id {
    let v = slot.load(Acquire);
    if v != 0 {
        return v;
    }
    let obj = new_of(class);
    unsafe { (*header(obj)).refs.store(isize::MAX / 2, Relaxed) };
    match slot.compare_exchange(0, obj, AcqRel, Acquire) {
        Ok(_) => obj,
        Err(existing) => existing,
    }
}
static PROCESS_INFO: AtomicUsize = AtomicUsize::new(0);
extern "C" fn pi_shared(_cls: Id, _: Sel) -> Id {
    singleton(&PROCESS_INFO, "NSProcessInfo")
}
/// The guest's argv: our own arguments minus starlight-rt's `--url URL` (delivered as an event).
pub fn guest_args() -> Vec<String> {
    let mut out = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        if a == "--url" {
            it.next();
        } else {
            out.push(a);
        }
    }
    out
}
/// NSArgumentDomain: `-key value` pairs from the command line, as Foundation reads them.
fn argument_domain(args: &[String]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut i = 1; // argv[0] is the executable
    while i + 1 < args.len() {
        let a = &args[i];
        if a.len() > 1 && a.starts_with('-') && !a.starts_with("--") {
            out.push((a[1..].to_owned(), args[i + 1].clone()));
            i += 2;
        } else {
            i += 1;
        }
    }
    out
}
fn argument_dictionary() -> Id {
    let entries: Vec<(Id, Id)> = argument_domain(&guest_args()).iter().map(|(k, v)| (nsstring(k), nsstring(v))).collect();
    let d = dictionary_from(&entries, "NSDictionary");
    entries.into_iter().for_each(|(k, v)| {
        release(k);
        release(v);
    });
    d
}
extern "C" fn pi_arguments(_this: Id, _: Sel) -> Id {
    let args: Vec<Id> = guest_args().iter().map(|a| nsstring(a)).collect();
    let a = autorelease(array(args.clone()));
    args.into_iter().for_each(|o| release(o));
    a
}
extern "C" fn pi_environment(_this: Id, _: Sel) -> Id {
    let entries: Vec<(Id, Id)> = std::env::vars().map(|(k, v)| (nsstring(&k), nsstring(&v))).collect();
    let d = autorelease(dictionary_from(&entries, "NSDictionary"));
    entries.into_iter().for_each(|(k, v)| {
        release(k);
        release(v);
    });
    d
}
extern "C" fn pi_pid(_this: Id, _: Sel) -> i32 {
    std::process::id() as i32
}
extern "C" fn pi_os_version(_this: Id, _: Sel) -> OsVersion {
    OS
}
extern "C" fn pi_os_version_string(_this: Id, _: Sel) -> Id {
    s("Version 15.0 (Build 24A335)")
}
extern "C" fn pi_at_least(_this: Id, _: Sel, v: OsVersion) -> bool {
    (OS.major, OS.minor, OS.patch) >= (v.major, v.minor, v.patch)
}
extern "C" fn pi_memory(_this: Id, _: Sel) -> u64 {
    crate::shims::mach::physical_memory()
}
extern "C" fn pi_cpus(_this: Id, _: Sel) -> usize {
    crate::shims::posix::ncpu() as usize
}
extern "C" fn pi_zero(_this: Id, _: Sel) -> isize {
    0
}
extern "C" fn pi_uptime(_this: Id, _: Sel) -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9
}
extern "C" fn pi_unique(_this: Id, _: Sel) -> Id {
    s(&uuid_string(&random_uuid()))
}
extern "C" fn pi_name(_this: Id, _: Sel) -> Id {
    s(crate::shims::executable_path().to_string_lossy().rsplit('/').next().unwrap_or(""))
}
extern "C" fn pi_host(_this: Id, _: Sel) -> Id {
    let mut buf = [0u8; 256];
    unsafe { libc::gethostname(buf.as_mut_ptr().cast(), 255) };
    s(&String::from_utf8_lossy(&buf[..buf.iter().position(|&b| b == 0).unwrap_or(0)]))
}
extern "C" fn pi_begin_activity(_this: Id, _: Sel, _options: u64, _reason: Id) -> Id {
    autorelease(new_of("NSObject"))
}
extern "C" fn pi_end_activity(_this: Id, _: Sel, _token: Id) {}

// ---- NSFileManager --------------------------------------------------------------------------

static FILE_MANAGER: AtomicUsize = AtomicUsize::new(0);
extern "C" fn fm_default(_cls: Id, _: Sel) -> Id {
    singleton(&FILE_MANAGER, "NSFileManager")
}
extern "C" fn fm_exists(_this: Id, _: Sel, path: Id) -> bool {
    std::path::Path::new(&string(path)).exists()
}
extern "C" fn fm_exists_dir(_this: Id, _: Sel, path: Id, is_dir: *mut bool) -> bool {
    let p = string(path);
    let p = std::path::Path::new(&p);
    if !is_dir.is_null() {
        unsafe { *is_dir = p.is_dir() };
    }
    p.exists()
}
extern "C" fn fm_create_dir(_this: Id, _: Sel, path: Id, intermediate: bool, _attrs: Id, _err: *mut Id) -> bool {
    let p = string(path);
    if intermediate { std::fs::create_dir_all(&p).is_ok() } else { std::fs::create_dir(&p).is_ok() }
}
extern "C" fn fm_remove(_this: Id, _: Sel, path: Id, _err: *mut Id) -> bool {
    let p = string(path);
    std::fs::remove_dir_all(&p).or_else(|_| std::fs::remove_file(&p)).is_ok()
}
/// The desktop's trash (freedesktop.org's rules): the file goes to `files`, a note about where it was to `info`.
extern "C" fn fm_trash(_this: Id, _: Sel, url: Id, result: *mut Id, error: *mut Id) -> bool {
    let path = std::path::PathBuf::from(string(msg0(url, sel!("path"))));
    match trash(&path) {
        Ok(new) => {
            if !result.is_null() {
                unsafe { *result = autorelease(file_url(&new.display().to_string())) };
            }
            true
        }
        Err(e) => {
            eprintln!("starlight-rt: trash {}: {e}", path.display());
            if !error.is_null() {
                unsafe { *error = 0 };
            }
            false
        }
    }
}
fn trash(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    use std::io::{Error, ErrorKind::*, Write};
    let path = std::path::absolute(path)?;
    path.symlink_metadata()?;
    let data = std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()).map(std::path::PathBuf::from)
        .or_else(|| std::env::home_dir().map(|h| h.join(".local/share"))).ok_or(Error::from(NotFound))?;
    let bin = data.join("Trash");
    std::fs::create_dir_all(bin.join("files"))?;
    std::fs::create_dir_all(bin.join("info"))?;
    let name = path.file_name().ok_or(Error::from(InvalidInput))?.to_string_lossy().into_owned();
    let mut now: libc::time_t = 0;
    let mut stamp = [0u8; 32];
    let n = unsafe {
        libc::time(&mut now);
        let mut t = std::mem::zeroed();
        libc::localtime_r(&now, &mut t);
        libc::strftime(stamp.as_mut_ptr().cast(), stamp.len(), c"%Y-%m-%dT%H:%M:%S".as_ptr(), &t)
    };
    let place: String = path.display().to_string().bytes().map(|b| if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    for i in 1.. {
        let free = if i == 1 { name.clone() } else { format!("{name}.{i}") };
        // The note is made first and only if new: whoever makes it owns the name.
        let note = bin.join("info").join(format!("{free}.trashinfo"));
        let mut file = match std::fs::File::create_new(&note) {
            Err(e) if e.kind() == AlreadyExists => continue,
            other => other?,
        };
        write!(file, "[Trash Info]\nPath={place}\nDeletionDate={}\n", String::from_utf8_lossy(&stamp[..n]))?;
        let to = bin.join("files").join(&free);
        // (Another disk's files stay where they are: a trash there is the desktop's business.)
        return std::fs::rename(&path, &to).map(|_| to).inspect_err(|_| { let _ = std::fs::remove_file(&note); });
    }
    unreachable!()
}
extern "C" fn fm_contents(_this: Id, _: Sel, path: Id, _err: *mut Id) -> Id {
    let Ok(rd) = std::fs::read_dir(string(path)) else { return 0 };
    let names: Vec<Id> = rd.flatten().map(|e| nsstring(&e.file_name().to_string_lossy())).collect();
    let a = autorelease(array(names.clone()));
    names.into_iter().for_each(|o| release(o));
    a
}
extern "C" fn fm_copy(_this: Id, _: Sel, from: Id, to: Id, _err: *mut Id) -> bool {
    std::fs::copy(string(from), string(to)).is_ok()
}
extern "C" fn fm_move(_this: Id, _: Sel, from: Id, to: Id, _err: *mut Id) -> bool {
    std::fs::rename(string(from), string(to)).is_ok()
}
extern "C" fn fm_executable(_this: Id, _: Sel, path: Id) -> bool {
    let c = CString::new(string(path)).unwrap_or_default();
    unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 }
}
extern "C" fn fm_writable(_this: Id, _: Sel, path: Id) -> bool {
    let c = CString::new(string(path)).unwrap_or_default();
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}
extern "C" fn fm_cwd(_this: Id, _: Sel) -> Id {
    s(&std::env::current_dir().map_or(String::new(), |p| p.display().to_string()))
}

/// NSSearchPathDirectory -> a path under the guest home.
fn search_path(directory: usize) -> Option<String> {
    let h = home();
    Some(match directory {
        5 => format!("{h}/Library"),
        // Studio works in the user's own documents (the launcher names the folder), the player never leaves its home.
        9 => std::env::var("STARLIGHT_DOCUMENTS").unwrap_or_else(|_| format!("{h}/Documents")),
        12 => format!("{h}/Desktop"),
        13 => format!("{h}/Library/Caches"),
        14 => format!("{h}/Library/Application Support"),
        15 => format!("{h}/Downloads"),
        _ => return None,
    })
}
/// URLForDirectory:inDomain:appropriateForURL:create:error: (99, NSItemReplacementDirectory, is a
/// fresh temporary directory).
extern "C" fn fm_url_for(_this: Id, _: Sel, directory: usize, _domain: usize, _for: Id, create: bool, error: *mut Id) -> Id {
    let path = if directory == 99 {
        let base = format!("{}/tmp/starlight-XXXXXX\0", home());
        let _ = std::fs::create_dir_all(format!("{}/tmp", home()));
        let mut b = base.into_bytes();
        let p = unsafe { libc::mkdtemp(b.as_mut_ptr().cast()) };
        if p.is_null() { None } else { Some(String::from_utf8_lossy(&b[..b.len() - 1]).into_owned()) }
    } else {
        search_path(directory)
    };
    let Some(path) = path else {
        if !error.is_null() {
            unsafe { *error = 0 };
        }
        return 0;
    };
    if create {
        let _ = std::fs::create_dir_all(&path);
    }
    autorelease(file_url(&path))
}
extern "C" fn fm_create_dir_url(_this: Id, _: Sel, url: Id, intermediate: bool, _attrs: Id, error: *mut Id) -> bool {
    let path = string(msg0(url, sel!("path")));
    let ok = if intermediate { std::fs::create_dir_all(&path).is_ok() } else { std::fs::create_dir(&path).is_ok() || std::path::Path::new(&path).is_dir() };
    if !ok && !error.is_null() {
        unsafe { *error = 0 };
    }
    ok
}
extern "C" fn fm_urls_for(_this: Id, _: Sel, directory: usize, _domain: usize) -> Id {
    let urls: Vec<Id> = search_path(directory).into_iter().map(|p| file_url(&p)).collect();
    let a = autorelease(array(urls.clone()));
    urls.into_iter().for_each(|o| release(o));
    a
}
/// Like macOS (a per-user directory with a trailing slash): $TMPDIR, else /tmp/.
extern "C" fn ns_temporary_directory() -> Id {
    let mut dir = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
    if !dir.ends_with('/') {
        dir.push('/');
    }
    autorelease(nsstring(&dir))
}

extern "C" fn ns_search_path(directory: usize, _domain: usize, _expand: bool) -> Id {
    let paths: Vec<Id> = search_path(directory).into_iter().map(|p| nsstring(&p)).collect();
    let a = autorelease(array(paths.clone()));
    paths.into_iter().for_each(|o| release(o));
    a
}

// ---- NSUserDefaults (in memory for now) -----------------------------------------------------

static DEFAULTS: AtomicUsize = AtomicUsize::new(0);
struct Defaults {
    values: Id,
    registered: Id,
}
fn defaults() -> &'static mut Defaults {
    let obj = singleton(&DEFAULTS, "NSUserDefaults");
    if state::<Defaults>(obj).is_none() {
        set_state(obj, Defaults { values: dictionary_from(&[], "NSMutableDictionary"), registered: dictionary_from(&[], "NSMutableDictionary") });
    }
    state::<Defaults>(obj).unwrap()
}
fn default_get(key: Id) -> Id {
    static ARGUMENTS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let arguments = *ARGUMENTS.get_or_init(argument_dictionary);
    if let Some(v) = dict(arguments).and_then(|a| a.get(key)) {
        return v; // NSArgumentDomain outranks every other domain
    }
    let d = defaults();
    dict(d.values).and_then(|v| v.get(key)).or_else(|| dict(d.registered).and_then(|r| r.get(key))).unwrap_or(0)
}
extern "C" fn ud_standard(_cls: Id, _: Sel) -> Id {
    defaults();
    DEFAULTS.load(Acquire)
}
extern "C" fn ud_object(_this: Id, _: Sel, key: Id) -> Id {
    default_get(key)
}
extern "C" fn ud_bool(_this: Id, _: Sel, key: Id) -> bool {
    let v = default_get(key);
    v != 0 && msg0(v, sel!("boolValue")) & 0xFF != 0
}
extern "C" fn ud_integer(_this: Id, _: Sel, key: Id) -> isize {
    let v = default_get(key);
    if v == 0 { 0 } else { msg0(v, sel!("integerValue")) as isize }
}
extern "C" fn ud_double(_this: Id, _: Sel, key: Id) -> f64 {
    let v = default_get(key);
    if v == 0 { 0.0 } else { super::collections::num(v).into_f64() }
}
extern "C" fn ud_set(_this: Id, _: Sel, value: Id, key: Id) {
    if let Some(d) = dict(defaults().values) {
        d.set(key, value);
    }
}
extern "C" fn ud_set_bool(this: Id, s_: Sel, v: bool, key: Id) {
    let n = number(Num::Bool(v));
    ud_set(this, s_, n, key);
    release(n);
}
extern "C" fn ud_set_integer(this: Id, s_: Sel, v: isize, key: Id) {
    let n = number(Num::Int(v as i64));
    ud_set(this, s_, n, key);
    release(n);
}
extern "C" fn ud_volatile_domain(_this: Id, _: Sel, name: Id) -> Id {
    autorelease(if name != 0 && string(name) == "NSArgumentDomain" { argument_dictionary() } else { dict_empty() })
}
fn dict_empty() -> Id {
    super::collections::dictionary_from(&[], "NSDictionary")
}
extern "C" fn ud_remove(_this: Id, _: Sel, key: Id) {
    msg1(defaults().values, sel!("removeObjectForKey:"), key);
}
extern "C" fn ud_register(_this: Id, _: Sel, entries: Id) {
    msg1(defaults().registered, sel!("addEntriesFromDictionary:"), entries);
}
/// Suites share the standard store.
extern "C" fn ud_init_suite(this: Id, _: Sel, _name: Id) -> Id {
    release(this);
    defaults();
    retain(DEFAULTS.load(Acquire))
}
extern "C" fn ud_sync(_this: Id, _: Sel) -> bool {
    true
}

// ---- NSThread, NSLock -----------------------------------------------------------------------

static MAIN_TID: AtomicUsize = AtomicUsize::new(0);
pub fn set_main_thread() {
    MAIN_TID.store(unsafe { libc::gettid() } as usize, Release);
}
pub fn is_main_thread() -> bool {
    MAIN_TID.load(Acquire) == unsafe { libc::gettid() } as usize
}
thread_local! {
    static CURRENT_THREAD: std::cell::Cell<Id> = const { std::cell::Cell::new(0) };
}
static MAIN_THREAD: AtomicUsize = AtomicUsize::new(0);
extern "C" fn th_is_main(_this: Id, _: Sel) -> bool {
    is_main_thread()
}
extern "C" fn th_current(_cls: Id, _: Sel) -> Id {
    if is_main_thread() {
        return singleton(&MAIN_THREAD, "NSThread");
    }
    CURRENT_THREAD.with(|c| {
        if c.get() == 0 {
            c.set(new_of("NSThread"));
        }
        c.get()
    })
}
extern "C" fn th_main(_cls: Id, _: Sel) -> Id {
    singleton(&MAIN_THREAD, "NSThread")
}
extern "C" fn th_sleep(_cls: Id, _: Sel, secs: f64) {
    std::thread::sleep(std::time::Duration::from_secs_f64(secs.max(0.0)));
}
extern "C" fn th_name(_this: Id, _: Sel) -> Id {
    s("")
}
extern "C" fn th_set_name(_this: Id, _: Sel, _name: Id) {}
extern "C" fn th_priority(_this: Id, _: Sel) -> f64 {
    0.5
}
extern "C" fn th_set_priority(_this: Id, _: Sel, _p: f64) -> bool {
    true
}
/// detachNewThreadSelector:toTarget:withObject: on a guest thread.
extern "C" fn th_detach(_cls: Id, _: Sel, selector: Sel, target: Id, arg: Id) {
    retain(target);
    retain(arg);
    let job = Box::into_raw(Box::new((selector, target, arg)));
    extern "C" fn run(job: usize) -> usize {
        let (selector, target, arg) = *unsafe { Box::from_raw(job as *mut (Sel, Id, Id)) };
        let pool = pool_push();
        msg1(target, selector, arg);
        pool_pop(pool);
        release(target);
        release(arg);
        0
    }
    crate::shims::pthread::spawn(run, job as usize);
}

struct Lock(Box<std::cell::UnsafeCell<libc::pthread_mutex_t>>);
fn lock_of(this: Id) -> *mut libc::pthread_mutex_t {
    if state::<Lock>(this).is_none() {
        set_state(this, Lock(Box::new(std::cell::UnsafeCell::new(libc::PTHREAD_MUTEX_INITIALIZER))));
    }
    state::<Lock>(this).unwrap().0.get()
}
extern "C" fn lock_init(this: Id, _: Sel) -> Id {
    lock_of(this);
    this
}
extern "C" fn lock_lock(this: Id, _: Sel) {
    unsafe { libc::pthread_mutex_lock(lock_of(this)) };
}
extern "C" fn lock_unlock(this: Id, _: Sel) {
    unsafe { libc::pthread_mutex_unlock(lock_of(this)) };
}
extern "C" fn lock_try(this: Id, _: Sel) -> bool {
    unsafe { libc::pthread_mutex_trylock(lock_of(this)) == 0 }
}

// ---- notifications --------------------------------------------------------------------------

struct Observer {
    target: Id,
    selector: Sel,
    block: Id,
    name: Option<String>,
    object: Id,
}
static OBSERVERS: Mutex<Vec<Observer>> = Mutex::new(Vec::new());
static NOTIFICATION_CENTER: AtomicUsize = AtomicUsize::new(0);
struct Note {
    name: Id,
    object: Id,
    info: Id,
}
fn notification(name: Id, object: Id, info: Id) -> Id {
    let n = new_of("NSNotification");
    set_state(n, Note { name: retain(name), object, info: retain(info) });
    autorelease(n)
}
extern "C" fn nc_default(_cls: Id, _: Sel) -> Id {
    singleton(&NOTIFICATION_CENTER, "NSNotificationCenter")
}
extern "C" fn nc_add(_this: Id, _: Sel, target: Id, selector: Sel, name: Id, object: Id) {
    let name = (name != 0).then(|| string(name));
    OBSERVERS.lock().unwrap().push(Observer { target, selector, block: 0, name, object });
}
extern "C" fn nc_add_block(_this: Id, _: Sel, name: Id, object: Id, _queue: Id, block: Id) -> Id {
    let token = new_of("NSObject");
    let name = (name != 0).then(|| string(name));
    OBSERVERS.lock().unwrap().push(Observer { target: token, selector: 0, block: super::foundation::block_copy(block), name, object });
    autorelease(token)
}
extern "C" fn nc_remove(_this: Id, _: Sel, target: Id) {
    OBSERVERS.lock().unwrap().retain(|o| o.target != target);
}
extern "C" fn nc_remove_named(_this: Id, _: Sel, target: Id, name: Id, _object: Id) {
    let name = (name != 0).then(|| string(name));
    OBSERVERS.lock().unwrap().retain(|o| !(o.target == target && (name.is_none() || o.name == name)));
}
fn post(note: Id) {
    let n = state::<Note>(note).map_or((String::new(), 0), |n| (string(n.name), n.object));
    let matching: Vec<(Id, Sel, Id)> = OBSERVERS
        .lock()
        .unwrap()
        .iter()
        .filter(|o| o.name.as_ref().is_none_or(|x| *x == n.0) && (o.object == 0 || o.object == n.1))
        .map(|o| (o.target, o.selector, o.block))
        .collect();
    for (target, selector, block) in matching {
        if block != 0 {
            let invoke: extern "C" fn(Id, Id) = unsafe { std::mem::transmute(read::<usize>(block + 16)) };
            invoke(block, note);
        } else {
            msg1(target, selector, note);
        }
    }
}
extern "C" fn nc_post(_this: Id, _: Sel, name: Id, object: Id) {
    post(notification(name, object, 0));
}
extern "C" fn nc_post_info(_this: Id, _: Sel, name: Id, object: Id, info: Id) {
    post(notification(name, object, info));
}
extern "C" fn nc_post_info_immediately(this: Id, s: Sel, name: Id, object: Id, info: Id, _flag: usize) {
    nc_post_info(this, s, name, object, info)
}
extern "C" fn nc_post_note(_this: Id, _: Sel, note: Id) {
    post(note);
}
extern "C" fn note_name(this: Id, _: Sel) -> Id {
    state::<Note>(this).map_or(0, |n| n.name)
}
extern "C" fn note_object(this: Id, _: Sel) -> Id {
    state::<Note>(this).map_or(0, |n| n.object)
}
extern "C" fn note_info(this: Id, _: Sel) -> Id {
    state::<Note>(this).map_or(0, |n| n.info)
}
extern "C" fn note_with(_cls: Id, _: Sel, name: Id, object: Id, info: Id) -> Id {
    notification(name, object, info)
}

// ---- NSError --------------------------------------------------------------------------------

struct Error {
    domain: Id,
    code: isize,
    info: Id,
}
extern "C" fn err_with(_cls: Id, _: Sel, domain: Id, code: isize, info: Id) -> Id {
    let e = new_of("NSError");
    set_state(e, Error { domain: retain(domain), code, info: retain(info) });
    autorelease(e)
}
extern "C" fn err_init(this: Id, _: Sel, domain: Id, code: isize, info: Id) -> Id {
    set_state(this, Error { domain: retain(domain), code, info: retain(info) });
    this
}
extern "C" fn err_domain(this: Id, _: Sel) -> Id {
    state::<Error>(this).map_or(0, |e| e.domain)
}
extern "C" fn err_code(this: Id, _: Sel) -> isize {
    state::<Error>(this).map_or(0, |e| e.code)
}
extern "C" fn err_info(this: Id, _: Sel) -> Id {
    state::<Error>(this).map_or(0, |e| e.info)
}
extern "C" fn err_description(this: Id, _: Sel) -> Id {
    let Some(e) = state::<Error>(this) else { return 0 };
    let key = LOCALIZED_DESCRIPTION_KEY.load(Relaxed);
    dict(e.info).and_then(|d| d.get(key)).unwrap_or_else(|| s(&format!("The operation couldn't be completed. ({} error {}.)", string(e.domain), e.code)))
}

// ---- Apple events (roblox-player: URLs arrive as kAEGetURL) --------------------------------

static APPLE_EVENTS: AtomicUsize = AtomicUsize::new(0);
/// (event class, event id) -> (handler, selector).
pub static EVENT_HANDLERS: Mutex<Vec<(u32, u32, Id, Sel)>> = Mutex::new(Vec::new());
extern "C" fn ae_shared(_cls: Id, _: Sel) -> Id {
    singleton(&APPLE_EVENTS, "NSAppleEventManager")
}
extern "C" fn ae_current(_this: Id, _: Sel) -> Id {
    0
}
extern "C" fn ae_set_handler(_this: Id, _: Sel, handler: Id, selector: Sel, class: u32, id: u32) {
    let mut h = EVENT_HANDLERS.lock().unwrap();
    h.retain(|e| !(e.0 == class && e.1 == id));
    h.push((class, id, handler, selector));
}
extern "C" fn ae_remove_handler(_this: Id, _: Sel, class: u32, id: u32) {
    EVENT_HANDLERS.lock().unwrap().retain(|e| !(e.0 == class && e.1 == id));
}

/// NSTask. The player gets none (its menu-bar app and crash handler are not needed); Studio starts its dialogs and the
/// servers and clients of local tests this way. Updates are the launcher's: Studio's installer is refused.
#[derive(Default)]
struct Task {
    path: String,
    args: Vec<String>,
    pid: i32,
    /// The wait status once it ended.
    ended: std::sync::Arc<(Mutex<Option<i32>>, std::sync::Condvar)>,
}
fn task(this: Id) -> &'static mut Task {
    if state::<Task>(this).is_none() {
        set_state(this, Task::default());
    }
    state::<Task>(this).unwrap()
}
extern "C" fn task_set_url(this: Id, _: Sel, url: Id) {
    task(this).path = string(msg0(url, sel!("path")));
}
extern "C" fn task_set_path(this: Id, _: Sel, path: Id) {
    task(this).path = string(path);
}
extern "C" fn task_set_args(this: Id, _: Sel, args: Id) {
    task(this).args = super::collections::items(args).iter().map(|&a| string(a)).collect();
}
fn launch(t: &mut Task) -> bool {
    let started = if !crate::appkit::desktop() || t.path.contains("RobloxStudioInstaller") {
        Err("not needed here".into())
    } else {
        crate::shims::process::start(&t.path, &t.args)
    };
    match started {
        Ok(pid) => {
            t.pid = pid;
            let ended = t.ended.clone();
            std::thread::spawn(move || {
                let mut status = 0;
                while unsafe { libc::waitpid(pid, &mut status, 0) } < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {}
                *ended.0.lock().unwrap() = Some(status);
                ended.1.notify_all();
            });
            true
        }
        Err(e) => {
            eprintln!("starlight-rt: not launching task {} {:?}: {e}", t.path, t.args);
            false
        }
    }
}
extern "C" fn task_launch(cls: Id, _: Sel, path: Id, args: Id) -> Id {
    let new = crate::objc::autorelease(msg0(msg0(cls, sel!("alloc")), sel!("init")));
    task_set_path(new, 0 as Sel, path);
    task_set_args(new, 0 as Sel, args);
    if launch(task(new)) { new } else { 0 }
}
extern "C" fn task_launch_error(this: Id, _: Sel, error: *mut Id) -> bool {
    if !error.is_null() {
        unsafe { *error = 0 };
    }
    launch(task(this))
}
extern "C" fn task_launch_plain(this: Id, _: Sel) {
    launch(task(this));
}
extern "C" fn task_running(this: Id, _: Sel) -> bool {
    let t = task(this);
    t.pid != 0 && t.ended.0.lock().unwrap().is_none()
}
extern "C" fn task_pid(this: Id, _: Sel) -> i32 {
    task(this).pid
}
extern "C" fn task_wait(this: Id, _: Sel) {
    let t = task(this);
    if t.pid != 0 {
        let ended = t.ended.0.lock().unwrap();
        drop(t.ended.1.wait_while(ended, |e| e.is_none()).unwrap());
    }
}
/// Its exit code, or the signal that ended it.
extern "C" fn task_status(this: Id, _: Sel) -> i32 {
    let status = task(this).ended.0.lock().unwrap().unwrap_or(0);
    if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { libc::WTERMSIG(status) }
}
extern "C" fn task_terminate(this: Id, s: Sel) {
    if task_running(this, s) {
        unsafe { libc::kill(task(this).pid, libc::SIGTERM) };
    }
}
extern "C" fn task_ignore1(_this: Id, _: Sel, _a: usize) {}
extern "C" fn distributed_center(_cls: Id, _: Sel) -> Id {
    static CENTER: AtomicUsize = AtomicUsize::new(0);
    singleton(&CENTER, "NSDistributedNotificationCenter")
}

// ---- small CoreFoundation pieces ------------------------------------------------------------

fn random_uuid() -> [u8; 16] {
    let mut b = [0u8; 16];
    unsafe { libc::getrandom(b.as_mut_ptr().cast(), 16, 0) };
    b[6] = (b[6] & 0x0F) | 0x40;
    b[8] = (b[8] & 0x3F) | 0x80;
    b
}
fn uuid_string(b: &[u8; 16]) -> String {
    let h: Vec<String> = b.iter().map(|x| format!("{x:02X}")).collect();
    format!("{}-{}-{}-{}-{}", h[0..4].concat(), h[4..6].concat(), h[6..8].concat(), h[8..10].concat(), h[10..16].concat())
}
struct Uuid([u8; 16]);
pub fn uuid_bytes(u: Id) -> [u8; 16] {
    state::<Uuid>(u).map_or([0; 16], |u| u.0)
}
pub fn uuid_object(b: [u8; 16]) -> Id {
    let o = new_of("NSUUID");
    set_state(o, Uuid(b));
    o
}
extern "C" fn cf_uuid_create(_a: usize) -> Id {
    uuid_object(random_uuid())
}
extern "C" fn cf_uuid_string(_a: usize, u: Id) -> Id {
    nsstring(&uuid_string(&uuid_bytes(u)))
}
#[allow(clippy::too_many_arguments)]
extern "C" fn cf_uuid_constant(
    _a: usize, b0: u8, b1: u8, b2: u8, b3: u8, b4: u8, b5: u8, b6: u8, b7: u8, b8: u8, b9: u8, b10: u8, b11: u8, b12: u8, b13: u8, b14: u8, b15: u8,
) -> Id {
    static CONSTANTS: Mutex<Vec<([u8; 16], usize)>> = Mutex::new(Vec::new());
    let b = [b0, b1, b2, b3, b4, b5, b6, b7, b8, b9, b10, b11, b12, b13, b14, b15];
    let mut c = CONSTANTS.lock().unwrap();
    if let Some(&(_, o)) = c.iter().find(|(k, _)| *k == b) {
        return o;
    }
    let o = uuid_object(b);
    c.push((b, o));
    o
}
extern "C" fn cf_bundle_main() -> Id {
    main_bundle()
}
extern "C" fn cf_bundle_identifier(b: Id) -> Id {
    info_value(b, "CFBundleIdentifier")
}
extern "C" fn cf_bundle_resources_url(b: Id) -> Id {
    file_url(&resource_dir(b))
}
extern "C" fn cf_url_fs_rep(u: Id, _resolve: bool, buf: *mut u8, max: isize) -> bool {
    let p = url_path(u);
    if p.len() as isize + 1 > max {
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(p.as_ptr(), buf, p.len());
        *buf.add(p.len()) = 0;
    }
    true
}
static LOCALE: AtomicUsize = AtomicUsize::new(0);
extern "C" fn cf_locale_system() -> Id {
    singleton(&LOCALE, "NSLocale")
}
extern "C" fn locale_current(_cls: Id, _: Sel) -> Id {
    cf_locale_system()
}
extern "C" fn locale_identifier(_this: Id, _: Sel) -> Id {
    s("en_US")
}
extern "C" fn locale_object(_this: Id, _: Sel, key: Id) -> Id {
    match string(key).as_str() {
        "kCFLocaleCountryCodeKey" => s("US"),
        "kCFLocaleLanguageCodeKey" => s("en"),
        _ => s("en_US"),
    }
}
extern "C" fn locale_preferred(_cls: Id, _: Sel) -> Id {
    let l = nsstring("en-US");
    let a = autorelease(array(vec![l]));
    release(l);
    a
}
static DISTRIBUTED_CENTER: AtomicUsize = AtomicUsize::new(0);
extern "C" fn cf_distributed_center() -> Id {
    singleton(&DISTRIBUTED_CENTER, "NSObject")
}
extern "C" fn cf_ignore() {}
extern "C" fn cf_prefs_copy(key: Id, _app: Id) -> Id {
    retain(default_get(key))
}
extern "C" fn cf_prefs_bool(key: Id, _app: Id, valid: *mut bool) -> bool {
    let v = default_get(key);
    if !valid.is_null() {
        unsafe { *valid = v != 0 };
    }
    v != 0 && msg0(v, sel!("boolValue")) & 0xFF != 0
}
#[allow(clippy::too_many_arguments)]
extern "C" fn cf_user_notification(_t: f64, _flags: usize, _icon: Id, _sound: Id, _loc: Id, header: Id, message: Id, _b1: Id, _b2: Id, _b3: Id, response: *mut usize) -> i32 {
    eprintln!("starlight-rt: alert: {}: {}", string(header), string(message));
    if !response.is_null() {
        unsafe { *response = 0 };
    }
    0
}
extern "C" fn ns_selector_from_string(name: Id) -> Sel {
    if name == 0 { 0 } else { sel(&string(name)) }
}
#[repr(C)]
pub struct Point {
    x: f64,
    y: f64,
}
#[repr(C)]
pub struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}
extern "C" fn ns_point_in_rect(p: Point, r: Rect) -> bool {
    p.x >= r.x && p.y >= r.y && p.x < r.x + r.w && p.y < r.y + r.h
}

static LOCALIZED_DESCRIPTION_KEY: AtomicUsize = AtomicUsize::new(0);
static THERMAL_NOTIFICATION: AtomicUsize = AtomicUsize::new(0);
static RUN_LOOP_DEFAULT_MODE: AtomicUsize = AtomicUsize::new(0);
static LOCALE_COUNTRY_CODE: AtomicUsize = AtomicUsize::new(0);

// ---- setup ----------------------------------------------------------------------------------

macro_rules! m {
    ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] };
}

extern "C" fn fm_string_from_fs(_this: Id, _: Sel, bytes: *const u8, len: usize) -> Id {
    if bytes.is_null() {
        return 0;
    }
    let b = unsafe { std::slice::from_raw_parts(bytes, len) };
    autorelease(nsstring(&String::from_utf8_lossy(b)))
}

pub fn install() {
    if let Some(s) = class_named("NSString") {
        add_methods(unsafe { (*s).isa }, [(sel("stringWithContentsOfURL:encoding:error:"), str_with_contents_of_url as *const () as usize)]);
    }
    let object = class_named("NSObject");
    define_class(
        "NSBundle",
        object,
        8,
        m! {
            "bundlePath" => b_path, "resourcePath" => b_resource_path, "executablePath" => b_executable_path, "executableURL" => b_executable_url,
            "privateFrameworksPath" => b_frameworks_path, "builtInPlugInsPath" => b_plugins_path,
            "bundleURL" => b_url, "resourceURL" => b_resource_url, "bundleIdentifier" => b_identifier,
            "infoDictionary" => b_info, "objectForInfoDictionaryKey:" => b_info_key,
            "pathForResource:ofType:" => b_path_for_resource, "pathForResource:ofType:inDirectory:" => b_path_for_resource_dir,
            "URLForResource:withExtension:" => b_url_for_resource, "localizedStringForKey:value:table:" => b_localized,
            "preferredLocalizations" => b_localizations, "load" => b_yes, "isLoaded" => b_yes,
            "principalClass" => b_principal,
        },
        m! { "mainBundle" => b_main, "bundleWithPath:" => b_with_path, "bundleWithIdentifier:" => b_with_identifier },
    );
    define_class(
        "NSURL",
        object,
        8,
        m! {
            "resourceValuesForKeys:error:" => url_resource_values, "initFileURLWithPath:" => url_init_file, "path" => url_path_m, "absoluteString" => url_absolute,
            "description" => url_absolute, "isFileURL" => url_is_file, "URLByAppendingPathComponent:" => url_append, "URLByStandardizingPath" => url_standard,
            "lastPathComponent" => url_last, "fileSystemRepresentation" => url_fs_rep, "scheme" => url_scheme,
            "host" => url_host, "query" => url_query,
        },
        m! { "fileURLWithPath:" => url_file, "fileURLWithPath:isDirectory:" => url_file_dir,
             "fileURLWithPath:relativeToURL:" => url_file_dir, "URLWithString:" => url_string },
    );
    define_class(
        "NSProcessInfo",
        object,
        8,
        m! {
            "arguments" => pi_arguments, "environment" => pi_environment, "processIdentifier" => pi_pid,
            "operatingSystemVersion" => pi_os_version, "operatingSystemVersionString" => pi_os_version_string,
            "isOperatingSystemAtLeastVersion:" => pi_at_least, "physicalMemory" => pi_memory,
            "processorCount" => pi_cpus, "activeProcessorCount" => pi_cpus, "thermalState" => pi_zero,
            "isLowPowerModeEnabled" => pi_zero, "systemUptime" => pi_uptime, "globallyUniqueString" => pi_unique,
            "processName" => pi_name, "hostName" => pi_host, "beginActivityWithOptions:reason:" => pi_begin_activity,
            "endActivity:" => pi_end_activity,
        },
        m! { "processInfo" => pi_shared },
    );
    define_class(
        "NSFileManager",
        object,
        8,
        m! { "trashItemAtURL:resultingItemURL:error:" => fm_trash,
            "stringWithFileSystemRepresentation:length:" => fm_string_from_fs, "fileExistsAtPath:" => fm_exists, "fileExistsAtPath:isDirectory:" => fm_exists_dir,
            "createDirectoryAtPath:withIntermediateDirectories:attributes:error:" => fm_create_dir,
            "removeItemAtPath:error:" => fm_remove, "contentsOfDirectoryAtPath:error:" => fm_contents,
            "copyItemAtPath:toPath:error:" => fm_copy, "moveItemAtPath:toPath:error:" => fm_move,
            "isWritableFileAtPath:" => fm_writable, "isExecutableFileAtPath:" => fm_executable, "currentDirectoryPath" => fm_cwd,
            "URLsForDirectory:inDomains:" => fm_urls_for, "URLForDirectory:inDomain:appropriateForURL:create:error:" => fm_url_for,
            "createDirectoryAtURL:withIntermediateDirectories:attributes:error:" => fm_create_dir_url,
        },
        m! { "defaultManager" => fm_default },
    );
    define_class(
        "NSUserDefaults",
        object,
        8,
        m! {
            "objectForKey:" => ud_object, "stringForKey:" => ud_object, "arrayForKey:" => ud_object,
            "dictionaryForKey:" => ud_object, "dataForKey:" => ud_object, "boolForKey:" => ud_bool,
            "integerForKey:" => ud_integer, "doubleForKey:" => ud_double, "setObject:forKey:" => ud_set,
            "setValue:forKey:" => ud_set, "setBool:forKey:" => ud_set_bool, "setInteger:forKey:" => ud_set_integer,
            "removeObjectForKey:" => ud_remove, "registerDefaults:" => ud_register, "synchronize" => ud_sync,
            "initWithSuiteName:" => ud_init_suite, "volatileDomainForName:" => ud_volatile_domain,
        },
        m! { "standardUserDefaults" => ud_standard },
    );
    define_class(
        "NSThread",
        object,
        8,
        m! { "isMainThread" => th_is_main, "name" => th_name, "setName:" => th_set_name,
             "threadPriority" => th_priority, "setThreadPriority:" => th_set_priority },
        m! { "isMainThread" => th_is_main, "currentThread" => th_current, "mainThread" => th_main,
             "sleepForTimeInterval:" => th_sleep, "detachNewThreadSelector:toTarget:withObject:" => th_detach,
             "threadPriority" => th_priority, "setThreadPriority:" => th_set_priority },
    );
    define_class("NSLock", object, 8, m! { "init" => lock_init, "lock" => lock_lock, "unlock" => lock_unlock, "tryLock" => lock_try }, &[]);
    define_class("NSRecursiveLock", object, 8, m! { "init" => lock_init, "lock" => lock_lock, "unlock" => lock_unlock, "tryLock" => lock_try }, &[]);
    define_class(
        "NSNotificationCenter",
        object,
        8,
        m! {
            "addObserver:selector:name:object:" => nc_add, "addObserverForName:object:queue:usingBlock:" => nc_add_block,
            "removeObserver:" => nc_remove, "removeObserver:name:object:" => nc_remove_named,
            "postNotificationName:object:" => nc_post, "postNotificationName:object:userInfo:" => nc_post_info,
            "postNotification:" => nc_post_note,
        },
        m! { "defaultCenter" => nc_default },
    );
    // Distributed notifications stay in-process (no other process listens).
    define_class("NSDistributedNotificationCenter", class_named("NSNotificationCenter"), 8,
        m! { "postNotificationName:object:userInfo:deliverImmediately:" => nc_post_info_immediately,
             "postNotificationName:object:userInfo:options:" => nc_post_info_immediately },
        m! { "defaultCenter" => distributed_center });
    define_class(
        "NSNotification",
        object,
        8,
        m! { "name" => note_name, "object" => note_object, "userInfo" => note_info },
        m! { "notificationWithName:object:userInfo:" => note_with },
    );
    define_class(
        "NSError",
        object,
        8,
        m! { "initWithDomain:code:userInfo:" => err_init, "domain" => err_domain, "code" => err_code,
             "userInfo" => err_info, "localizedDescription" => err_description, "description" => err_description },
        m! { "errorWithDomain:code:userInfo:" => err_with },
    );
    define_class(
        "NSAppleEventManager",
        object,
        8,
        m! { "setEventHandler:andSelector:forEventClass:andEventID:" => ae_set_handler, "currentAppleEvent" => ae_current,
             "removeEventHandlerForEventClass:andEventID:" => ae_remove_handler },
        m! { "sharedAppleEventManager" => ae_shared },
    );
    define_class("NSUUID", object, 8, &[], &[]);
    define_class(
        "NSTask",
        object,
        8,
        m! { "setExecutableURL:" => task_set_url, "setLaunchPath:" => task_set_path, "setArguments:" => task_set_args,
             "setEnvironment:" => task_ignore1, "setCurrentDirectoryURL:" => task_ignore1, "setStandardOutput:" => task_ignore1,
             "setStandardError:" => task_ignore1, "setStandardInput:" => task_ignore1, "setTerminationHandler:" => task_ignore1,
             "launchAndReturnError:" => task_launch_error, "launch" => task_launch_plain, "isRunning" => task_running,
             "processIdentifier" => task_pid, "waitUntilExit" => task_wait, "terminationStatus" => task_status, "terminate" => task_terminate },
        m! { "launchedTaskWithLaunchPath:arguments:" => task_launch },
    );
    {
        use super::reflect::{get, set_object};
        define_class(
            "NSURLComponents",
            object,
            8,
            m! { "URL" => components_url, "string" => components_string, "queryItems" => components_items, "scheme" => get, "host" => get, "path" => get, "query" => get, "fragment" => get,
                 "port" => get, "percentEncodedQuery" => get, "setScheme:" => set_object, "setHost:" => set_object, "setPath:" => set_object,
                 "setQuery:" => set_object, "setFragment:" => set_object, "setPort:" => set_object, "setPercentEncodedQuery:" => set_object },
            m! { "componentsWithURL:resolvingAgainstBaseURL:" => components_of, "componentsWithString:" => components_of_string },
        );
        define_class("NSURLQueryItem", object, 8, m! { "name" => get, "value" => get, "setName:" => set_object, "setValue:" => set_object }, &[]);
    }
    define_class(
        "NSLocale",
        object,
        8,
        m! { "localeIdentifier" => locale_identifier, "objectForKey:" => locale_object },
        m! { "currentLocale" => locale_current, "systemLocale" => locale_current, "autoupdatingCurrentLocale" => locale_current,
             "preferredLanguages" => locale_preferred },
    );

    let constant = |slot: &AtomicUsize, text: &str| {
        let s = nsstring(text);
        unsafe { (*header(s)).refs.store(isize::MAX / 2, Relaxed) };
        slot.store(s, Release);
    };
    constant(&LOCALIZED_DESCRIPTION_KEY, "NSLocalizedDescription");
    constant(&THERMAL_NOTIFICATION, "NSProcessInfoThermalStateDidChangeNotification");
    constant(&RUN_LOOP_DEFAULT_MODE, "kCFRunLoopDefaultMode");
    constant(&LOCALE_COUNTRY_CODE, "kCFLocaleCountryCodeKey");
    set_main_thread();
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    super::foundation::init();
    let mut t = table! {
        "_CFBundleGetMainBundle" => cf_bundle_main, "_CFBundleGetIdentifier" => cf_bundle_identifier,
        "_CFBundleCopyResourcesDirectoryURL" => cf_bundle_resources_url,
        "_CFURLGetFileSystemRepresentation" => cf_url_fs_rep,
        "_CFUUIDCreate" => cf_uuid_create, "_CFUUIDCreateString" => cf_uuid_string,
        "_CFUUIDGetConstantUUIDWithBytes" => cf_uuid_constant, "_CFLocaleGetSystem" => cf_locale_system,
        "_CFNotificationCenterGetDistributedCenter" => cf_distributed_center,
        "_CFNotificationCenterAddObserver" => cf_ignore, "_CFNotificationCenterRemoveEveryObserver" => cf_ignore,
        "_CFPreferencesCopyAppValue" => cf_prefs_copy, "_CFPreferencesGetAppBooleanValue" => cf_prefs_bool,
        "_CFUserNotificationDisplayAlert" => cf_user_notification,
        "_NSSearchPathForDirectoriesInDomains" => ns_search_path, "_NSTemporaryDirectory" => ns_temporary_directory, "_NSSelectorFromString" => ns_selector_from_string,
        "_NSPointInRect" => ns_point_in_rect,
    };
    t.extend([
        ("_NSLocalizedDescriptionKey", LOCALIZED_DESCRIPTION_KEY.as_ptr() as usize),
        ("_NSProcessInfoThermalStateDidChangeNotification", THERMAL_NOTIFICATION.as_ptr() as usize),
        ("_kCFRunLoopDefaultMode", RUN_LOOP_DEFAULT_MODE.as_ptr() as usize),
        ("_NSLocaleCountryCode", LOCALE_COUNTRY_CODE.as_ptr() as usize),
    ]);
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argument_domain_pairs() {
        let args: Vec<String> = ["RobloxPlayer", "-protocolString", "roblox-player:1+launchmode:play", "--other", "-flag", "1", "-dangling"].map(String::from).to_vec();
        assert_eq!(
            super::argument_domain(&args),
            vec![("protocolString".to_owned(), "roblox-player:1+launchmode:play".to_owned()), ("flag".to_owned(), "1".to_owned())]
        );
    }

    #[test]
    fn plists() {
        super::super::foundation::init();
        let xml = br#"<?xml version="1.0"?><plist version="1.0"><dict><key>Name</key><string>A &amp; B</string>
            <key>N</key><integer>7</integer><key>On</key><true/><key>L</key><array><string>x</string><real>1.5</real></array></dict></plist>"#;
        let d = parse_plist(xml).unwrap();
        let k = nsstring("Name");
        assert_eq!(string(dict(d).unwrap().get(k).unwrap()), "A & B");
        let l = dict(d).unwrap().get(nsstring("L")).unwrap();
        assert_eq!(super::super::collections::items(l).len(), 2);

        // bplist00: { "a" = 1 } built by hand: objects dict, "a", int 1.
        let mut b = b"bplist00".to_vec();
        let offsets = [b.len(), b.len() + 3, b.len() + 5];
        b.extend([0xD1, 1, 2]); // dict, 1 entry: key ref 1, value ref 2
        b.extend([0x51, b'a']); // ascii "a"
        b.extend([0x10, 1]); // int 1
        let table = b.len();
        b.extend(offsets.iter().map(|&o| o as u8));
        b.extend([0, 0, 0, 0, 0, 0, 1, 1]);
        b.extend(3u64.to_be_bytes());
        b.extend(0u64.to_be_bytes());
        b.extend((table as u64).to_be_bytes());
        let d = parse_plist(&b).unwrap();
        let v = dict(d).unwrap().get(nsstring("a")).unwrap();
        assert_eq!(msg0(v, sel!("integerValue")), 1);
    }
}
