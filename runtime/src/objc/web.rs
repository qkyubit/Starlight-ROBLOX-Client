//! What the login screen touches outside Foundation proper: NSHTTPCookie and its storage
//! (cookies the native side shares with the engine), NSPredicate (only the one format Roblox
//! uses), and empty answers for running applications, capture devices and WebKit preferences.

use super::collections::{array, dict, items};
use super::foundation::{string, string_constant};
use super::*;
use std::sync::Mutex;

macro_rules! m {
    ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] };
}

fn new_of(class: &str) -> Id {
    create_instance(class_named(class).unwrap())
}

// ---- NSHTTPCookie ---------------------------------------------------------------------------

/// The cookie's properties dictionary (retained), keyed by the NSHTTPCookie* constants.
struct Cookie(Id);
impl Drop for Cookie {
    fn drop(&mut self) {
        release(self.0);
    }
}

fn prop(cookie: Id, key: &str) -> Id {
    state::<Cookie>(cookie).and_then(|c| dict(c.0)).and_then(|d| d.get(super::foundation::nsstring(key))).unwrap_or(0)
}
extern "C" fn cookie_with_properties(_cls: Id, _: Sel, props: Id) -> Id {
    let Some(d) = dict(props) else { return 0 };
    // An address may stand in for the domain (Studio's login keys come that way).
    let key = super::foundation::nsstring;
    let origin = d.get(key("OriginURL")).filter(|_| d.get(key("Domain")).is_none());
    let props = origin.map_or(props, |url| {
        let url = if responds(isa(url), sel!("host")) { url } else { msg1(class_named("NSURL").unwrap() as Id, sel!("URLWithString:"), url) };
        let all = msg1(class_named("NSMutableDictionary").unwrap() as Id, sel!("dictionaryWithDictionary:"), props);
        crate::appkit::msg_n(all, sel!("setObject:forKey:"), &[msg0(url, sel!("host")), key("Domain")]);
        all
    });
    let c = new_of("NSHTTPCookie");
    set_state(c, Cookie(retain(props)));
    autorelease(c)
}
extern "C" fn cookie_name(this: Id, _: Sel) -> Id {
    prop(this, "Name")
}
extern "C" fn cookie_value(this: Id, _: Sel) -> Id {
    prop(this, "Value")
}
extern "C" fn cookie_domain(this: Id, _: Sel) -> Id {
    prop(this, "Domain")
}
extern "C" fn cookie_path(this: Id, _: Sel) -> Id {
    prop(this, "Path")
}
extern "C" fn cookie_expires(this: Id, _: Sel) -> Id {
    prop(this, "Expires")
}
extern "C" fn cookie_properties(this: Id, _: Sel) -> Id {
    state::<Cookie>(this).map_or(0, |c| c.0)
}
extern "C" fn cookie_secure(this: Id, _: Sel) -> bool {
    let v = prop(this, "Secure");
    v != 0 && !matches!(string(v).to_ascii_lowercase().as_str(), "" | "false" | "0" | "no")
}
extern "C" fn cookie_session_only(this: Id, _: Sel) -> bool {
    prop(this, "Expires") == 0
}

// ---- NSHTTPCookieStorage --------------------------------------------------------------------

// The jar persists cookies that carry an expiry (as macOS does) in the guest home, so a login
// survives a restart. Session cookies stay in memory.
static JAR: Mutex<Vec<Id>> = Mutex::new(Vec::new());

fn same_cookie(a: Id, b: Id) -> bool {
    ["Name", "Domain", "Path"].iter().all(|k| string(prop(a, k)) == string(prop(b, k)))
}
/// RFC 6265 domain match: exact host, or a subdomain of the cookie's domain.
fn domain_matches(host: &str, domain: &str) -> bool {
    let (host, domain) = (host.to_ascii_lowercase(), domain.trim_start_matches('.').to_ascii_lowercase());
    !domain.is_empty() && (host == domain || host.ends_with(&format!(".{domain}")))
}
fn path_matches(request: &str, cookie: &str) -> bool {
    let request = if request.is_empty() { "/" } else { request };
    request == cookie || (request.starts_with(cookie) && (cookie.ends_with('/') || request[cookie.len()..].starts_with('/')))
}
fn expires(cookie: Id) -> Option<f64> {
    let d = prop(cookie, "Expires");
    (d != 0).then(|| super::collections::date_of(d))
}
pub fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// A cookie's fields (`expires` in Unix time; None for a session cookie).
#[derive(Debug, PartialEq)]
pub struct Parsed {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub expires: Option<f64>,
    pub secure: bool,
}

/// Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}
/// "Wed, 21 Oct 2015 07:28:00 GMT" (also with dashes or a two-digit year) as Unix time.
fn parse_http_date(s: &str) -> Option<f64> {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let (mut day, mut month, mut year, mut time) = (None, None, None, None);
    for tok in s.split([' ', ',', '-']).filter(|t| !t.is_empty()) {
        let lower = tok.to_ascii_lowercase();
        if let Some(m) = MONTHS.iter().position(|m| lower.starts_with(m)) {
            month = Some(m as i64 + 1);
        } else if tok.contains(':') {
            let hms: Vec<i64> = tok.split(':').filter_map(|p| p.parse().ok()).collect();
            if hms.len() == 3 {
                time = Some(hms[0] * 3600 + hms[1] * 60 + hms[2]);
            }
        } else if let Ok(n) = tok.parse::<i64>() {
            if day.is_none() && tok.len() <= 2 && month.is_none() {
                day = Some(n);
            } else {
                year = Some(if n < 70 { n + 2000 } else if n < 100 { n + 1900 } else { n });
            }
        }
    }
    Some((days_from_civil(year?, month?, day?) * 86_400 + time?) as f64)
}

/// Splits a folded header ("a=1; Expires=Wed, 21 Oct 2015 ..., b=2") at the commas that
/// start a new cookie, not the ones inside a date.
fn split_cookies(header: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, _) in header.match_indices(',') {
        let next = &header[i + 1..];
        let head = next.split(';').next().unwrap_or("");
        if head.contains('=') && !next.trim_start().starts_with(|c: char| c.is_ascii_digit()) {
            out.push(&header[start..i]);
            start = i + 1;
        }
    }
    out.push(&header[start..]);
    out.into_iter().map(str::trim).filter(|c| !c.is_empty()).collect()
}
fn parse_set_cookie(header: &str, host: &str, at: f64) -> Vec<Parsed> {
    split_cookies(header)
        .into_iter()
        .filter_map(|line| {
            let mut parts = line.split(';');
            let (name, value) = parts.next()?.split_once('=')?;
            let mut c = Parsed { name: name.trim().into(), value: value.trim().into(), domain: host.into(), path: "/".into(), expires: None, secure: false };
            let mut max_age = None;
            for attr in parts {
                let (k, v) = attr.split_once('=').map_or((attr.trim(), ""), |(k, v)| (k.trim(), v.trim()));
                match k.to_ascii_lowercase().as_str() {
                    "domain" if !v.is_empty() => c.domain = format!(".{}", v.trim_start_matches('.')),
                    "path" if v.starts_with('/') => c.path = v.into(),
                    "expires" => c.expires = parse_http_date(v),
                    "max-age" => max_age = v.parse::<f64>().ok().map(|n| at + n),
                    "secure" => c.secure = true,
                    _ => {}
                }
            }
            c.expires = max_age.or(c.expires);
            (!c.name.is_empty()).then_some(c)
        })
        .collect()
}
/// The fields of an NSHTTPCookie.
pub fn cookie_parts(cookie: Id) -> Parsed {
    let [name, value, domain, path] = ["Name", "Value", "Domain", "Path"].map(|k| string(prop(cookie, k)));
    Parsed { name, value, domain, path, expires: expires(cookie), secure: cookie_secure(cookie, sel("isSecure")) }
}
/// A new NSHTTPCookie (owned by the caller).
pub fn make_cookie(p: &Parsed) -> Id {
    let ns = super::foundation::nsstring;
    let mut entries = vec![
        (ns("Name"), ns(&p.name)),
        (ns("Value"), ns(&p.value)),
        (ns("Domain"), ns(&p.domain)),
        (ns("Path"), ns(&p.path)),
    ];
    if let Some(t) = p.expires {
        entries.push((ns("Expires"), retain(super::collections::date(t))));
    }
    if p.secure {
        entries.push((ns("Secure"), ns("TRUE")));
    }
    let props = super::collections::dictionary_from(&entries, "NSDictionary");
    entries.iter().for_each(|&(k, v)| {
        release(k);
        release(v);
    });
    let c = new_of("NSHTTPCookie");
    set_state(c, Cookie(props));
    c
}

/// The home whose login this game uses: another profile's when the launcher says so ($STARLIGHT_LOGIN), else its own.
fn login_file(rel: &str) -> std::path::PathBuf {
    let home = std::env::var_os("STARLIGHT_LOGIN").unwrap_or_else(|| super::system::home().into());
    std::path::Path::new(&home).join(rel)
}
static LOGIN_KEY: std::sync::OnceLock<crate::vault::Key> = std::sync::OnceLock::new();
/// The key of a login with a password comes through a pipe from the launcher ($STARLIGHT_LOGIN_KEY_FD), read once at start.
pub fn take_login_key() {
    use std::io::Read;
    use std::os::fd::FromRawFd;
    let Some(fd) = std::env::var("STARLIGHT_LOGIN_KEY_FD").ok().and_then(|v| v.parse().ok()) else { return };
    let mut key = [0; 32];
    match unsafe { std::fs::File::from_raw_fd(fd) }.read_exact(&mut key) {
        Ok(()) => drop(LOGIN_KEY.set(key)),
        Err(e) => eprintln!("starlight-rt: login key: {e}"),
    }
}
/// A login file's content, decrypted if it has to be. Without its key, or when it is damaged: as if there were no login.
fn read_login(path: &std::path::Path, what: &str) -> Option<Vec<u8>> {
    let data = std::fs::read(path).ok()?;
    if !crate::vault::is_sealed(&data) {
        return Some(data);
    }
    let clear = LOGIN_KEY.get().and_then(|k| crate::vault::open(k, what, &data).unwrap_or_else(|e| {
        eprintln!("starlight-rt: login: {e}");
        None
    }));
    if clear.is_none() {
        eprintln!("starlight-rt: {}: locked, and no key fits", path.display());
    }
    clear
}
/// Writes a login file (mode 0600), encrypted when the login has a password. A locked file is never replaced without its key.
fn write_login(path: &std::path::Path, what: &str, data: &[u8]) {
    let sealed = match LOGIN_KEY.get() {
        Some(k) => crate::vault::seal(k, what, data).map(Some),
        None if std::fs::read(path).is_ok_and(|d| crate::vault::is_sealed(&d)) => Err("locked, and there is no key".to_owned()),
        None => Ok(None),
    };
    let written = sealed.and_then(|s| crate::vault::write_private(path, s.as_deref().unwrap_or(data)).map_err(|e| e.to_string()));
    if let Err(e) = written {
        eprintln!("starlight-rt: {} not saved: {e}", path.display());
    }
}

fn jar_path() -> std::path::PathBuf {
    login_file("Library/Cookies/starlight-cookies.tsv")
}
/// The cookie file as this game last read or wrote it.
static SEEN: Mutex<Option<(u64, std::time::SystemTime)>> = Mutex::new(None);
fn jar_stamp() -> Option<(u64, std::time::SystemTime)> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(jar_path()).ok()?;
    Some((m.ino(), m.modified().ok()?))
}
/// The jar, with what is in the file by now. Another game or Studio may share the login and renew it at any time, which
/// makes our copy of its keys worthless. Cookies without an expiry date are never in the file and stay.
fn jar() -> std::sync::MutexGuard<'static, Vec<Id>> {
    let mut jar = JAR.lock().unwrap();
    let mut seen = SEEN.lock().unwrap();
    let stamp = jar_stamp();
    if stamp.is_none() || *seen == stamp {
        return jar;
    }
    *seen = stamp;
    let Some(text) = read_login(&jar_path(), "cookies").and_then(|d| String::from_utf8(d).ok()) else { return jar };
    let (old, own) = jar.drain(..).partition::<Vec<Id>, _>(|&c| expires(c).is_some());
    *jar = own;
    old.into_iter().for_each(|o| release(o));
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if let [name, value, domain, path, expires, secure] = f[..] {
            let p = Parsed { name: name.into(), value: value.into(), domain: domain.into(), path: path.into(), expires: expires.parse().ok(), secure: secure == "1" };
            if p.expires.is_some_and(|t| t > now()) {
                jar.push(make_cookie(&p));
            }
        }
    }
    jar
}
/// Rewrites the file (mode 0600: it holds login tokens): every unexpired persistent cookie.
// ponytail: no lock between reading and writing; two games saving within the same few microseconds lose one change.
fn save_jar(jar: &[Id]) {
    let mut text = String::new();
    for &c in jar {
        let Some(t) = expires(c).filter(|&t| t > now()) else { continue };
        let fields = ["Name", "Value", "Domain", "Path"].map(|k| string(prop(c, k)));
        if fields.iter().any(|f| f.contains(['\t', '\n'])) {
            continue;
        }
        text += &format!("{}\t{}\t{}\t{}\t{t}\t{}\n", fields[0], fields[1], fields[2], fields[3], cookie_secure(c, sel("isSecure")) as u8);
    }
    write_login(&jar_path(), "cookies", text.as_bytes());
    *SEEN.lock().unwrap() = jar_stamp();
}

extern "C" fn storage_shared(_cls: Id, _: Sel) -> Id {
    static SHARED: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *SHARED.get_or_init(|| {
        let s = new_of("NSHTTPCookieStorage");
        unsafe { (*header(s)).refs.store(isize::MAX / 2, Relaxed) };
        s
    })
}
extern "C" fn storage_cookies(_this: Id, _: Sel) -> Id {
    autorelease(array(jar().clone()))
}
extern "C" fn storage_cookies_for_url(_this: Id, _: Sel, url: Id) -> Id {
    let host = string(msg0(url, sel!("host")));
    let path = string(msg0(url, sel!("path")));
    let https = string(msg0(url, sel!("scheme"))).eq_ignore_ascii_case("https");
    let t = now();
    let jar = jar();
    let hits = jar.iter().copied().filter(|&c| {
        domain_matches(&host, &string(prop(c, "Domain")))
            && path_matches(&path, &string(prop(c, "Path")))
            && (https || !cookie_secure(c, sel("isSecure")))
            && expires(c).is_none_or(|e| e > t)
    });
    autorelease(array(hits.collect()))
}
/// Stores a cookie, replacing one with the same name, domain and path. An expired cookie
/// deletes its match (how servers log a session out).
extern "C" fn storage_set_cookie(_this: Id, _: Sel, cookie: Id) {
    if cookie == 0 {
        return;
    }
    retain(cookie); // the jar may hold the only reference, and may be read anew
    let mut jar = jar();
    if let Some(i) = jar.iter().position(|&c| same_cookie(c, cookie)) {
        release(jar.remove(i));
    }
    if expires(cookie).is_none_or(|e| e > now()) {
        jar.push(retain(cookie));
    }
    save_jar(&jar);
    release(cookie);
}
extern "C" fn storage_delete_cookie(_this: Id, _: Sel, cookie: Id) {
    retain(cookie);
    let mut jar = jar();
    let gone = jar.iter().position(|&c| c == cookie || same_cookie(c, cookie)).map(|i| jar.remove(i));
    save_jar(&jar);
    gone.into_iter().chain([cookie]).for_each(|o| release(o));
}
extern "C" fn storage_set_cookies(this: Id, sel: Sel, cookies: Id, _url: Id, _main: Id) {
    for &c in items(cookies).clone().iter() {
        storage_set_cookie(this, sel, c);
    }
}
extern "C" fn cookies_from_headers(_cls: Id, _: Sel, headers: Id, url: Id) -> Id {
    let host = string(msg0(url, sel!("host")));
    let Some(d) = dict(headers) else { return autorelease(array(Vec::new())) };
    let ns = super::foundation::nsstring;
    let header = ["Set-Cookie", "set-cookie", "SET-COOKIE"].iter().find_map(|k| d.get(ns(k))).map(string).unwrap_or_default();
    let cookies: Vec<Id> = parse_set_cookie(&header, &host, now()).iter().map(make_cookie).collect();
    let out = array(cookies.clone());
    cookies.into_iter().for_each(|o| release(o));
    autorelease(out)
}
extern "C" fn header_fields_with_cookies(_cls: Id, _: Sel, cookies: Id) -> Id {
    let line = items(cookies).iter().map(|&c| format!("{}={}", string(prop(c, "Name")), string(prop(c, "Value")))).collect::<Vec<_>>().join("; ");
    let ns = super::foundation::nsstring;
    let (k, v) = (ns("Cookie"), ns(&line));
    let d = super::collections::dictionary_from(&[(k, v)], "NSDictionary");
    release(k);
    release(v);
    autorelease(d)
}
extern "C" fn ignore1(_this: Id, _: Sel, _a: usize) {}

// ---- NSPredicate ----------------------------------------------------------------------------

struct Predicate {
    format: String,
    arg: Id,
    /// predicateWithBlock:'s BOOL (^)(id object, NSDictionary *bindings), copied.
    block: Id,
}
impl Drop for Predicate {
    fn drop(&mut self) {
        release(self.arg);
        if self.block != 0 {
            super::foundation::block_release(self.block);
        }
    }
}

/// Variadic: the first argument after the format arrives in the next integer register.
extern "C" fn predicate_with_format(_cls: Id, _: Sel, format: Id, arg: Id) -> Id {
    let format = string(format);
    let arg = if format.contains("%@") { retain(arg) } else { 0 };
    let p = new_of("NSPredicate");
    set_state(p, Predicate { format, arg, block: 0 });
    autorelease(p)
}
extern "C" fn predicate_with_block(_cls: Id, _: Sel, block: Id) -> Id {
    let p = new_of("NSPredicate");
    set_state(p, Predicate { format: String::new(), arg: 0, block: super::foundation::block_copy(block) });
    autorelease(p)
}
fn evaluate(p: Id, obj: Id) -> bool {
    let Some(p) = state::<Predicate>(p) else { return true };
    if p.block != 0 {
        let f: extern "C" fn(Id, Id, Id) -> bool = unsafe { std::mem::transmute(super::foundation::block_invoke(p.block)) };
        return f(p.block, obj, 0);
    }
    match p.format.as_str() {
        "SELF CONTAINS %@" => string(obj).contains(&string(p.arg)),
        other => {
            eprintln!("starlight-rt: NSPredicate format not supported (matches everything): {other}");
            true
        }
    }
}
extern "C" fn predicate_evaluate(this: Id, _: Sel, obj: Id) -> bool {
    evaluate(this, obj)
}
extern "C" fn array_filtered(this: Id, _: Sel, predicate: Id) -> Id {
    autorelease(array(items(this).iter().copied().filter(|&o| evaluate(predicate, o)).collect()))
}

// ---- NSURLRequest ---------------------------------------------------------------------------

/// A request: URL (retained), method and header fields. Mutable and immutable share it.
pub struct Request {
    pub url: Id,
    pub method: String,
    pub headers: Vec<(String, String)>,
}
impl Drop for Request {
    fn drop(&mut self) {
        release(self.url);
    }
}
pub fn request(obj: Id) -> Option<&'static mut Request> {
    state::<Request>(obj)
}
fn new_request(class: &str, url: Id) -> Id {
    let r = new_of(class);
    set_state(r, Request { url: retain(url), method: "GET".into(), headers: Vec::new() });
    r
}
extern "C" fn request_with_url(cls: Id, _: Sel, url: Id) -> Id {
    autorelease(new_request(&class_name(cls as *mut Class), url))
}
extern "C" fn request_with_url_policy(cls: Id, s: Sel, url: Id, _policy: usize, _timeout: f64) -> Id {
    request_with_url(cls, s, url)
}
extern "C" fn request_init_url(this: Id, _: Sel, url: Id) -> Id {
    set_state(this, Request { url: retain(url), method: "GET".into(), headers: Vec::new() });
    this
}
extern "C" fn request_url(this: Id, _: Sel) -> Id {
    request(this).map_or(0, |r| r.url)
}
extern "C" fn request_method(this: Id, _: Sel) -> Id {
    autorelease(super::foundation::nsstring(request(this).map_or("GET", |r| r.method.as_str())))
}
extern "C" fn request_set_method(this: Id, _: Sel, m: Id) {
    if let Some(r) = request(this) {
        r.method = string(m);
    }
}
extern "C" fn request_set_url(this: Id, _: Sel, url: Id) {
    if let Some(r) = request(this) {
        release(std::mem::replace(&mut r.url, retain(url)));
    }
}
extern "C" fn request_set_header(this: Id, _: Sel, value: Id, field: Id) {
    let Some(r) = request(this) else { return };
    let field = string(field);
    r.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(&field));
    if value != 0 {
        r.headers.push((field, string(value)));
    }
}
extern "C" fn request_header(this: Id, _: Sel, field: Id) -> Id {
    let field = string(field);
    request(this).and_then(|r| r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(&field))).map_or(0, |(_, v)| autorelease(super::foundation::nsstring(v)))
}
extern "C" fn request_headers(this: Id, _: Sel) -> Id {
    let ns = super::foundation::nsstring;
    let pairs: Vec<(Id, Id)> = request(this).map_or(Vec::new(), |r| r.headers.iter().map(|(k, v)| (ns(k), ns(v))).collect());
    let d = super::collections::dictionary_from(&pairs, "NSDictionary");
    pairs.iter().for_each(|&(k, v)| {
        release(k);
        release(v);
    });
    autorelease(d)
}
fn copy_request(this: Id, class: &str) -> Id {
    let Some(r) = request(this) else { return new_of(class) };
    let c = new_request(class, r.url);
    let copy = request(c).unwrap();
    copy.method = r.method.clone();
    copy.headers = r.headers.clone();
    c
}
extern "C" fn request_copy(this: Id, _: Sel) -> Id {
    copy_request(this, "NSURLRequest")
}
extern "C" fn request_mutable_copy(this: Id, _: Sel) -> Id {
    copy_request(this, "NSMutableURLRequest")
}

// ---- NSJSONSerialization --------------------------------------------------------------------

/// A JSON value as Foundation objects (retained): NSDictionary, NSArray, NSString, NSNumber, NSNull.
pub fn from_json(v: &serde_json::Value, mutable: bool) -> Id {
    use super::collections::{Num, number};
    use serde_json::Value as V;
    match v {
        V::Null => retain(null_object()),
        V::Bool(b) => number(Num::Bool(*b)),
        V::Number(n) => number(n.as_i64().map_or_else(|| Num::Float(n.as_f64().unwrap_or(0.0)), Num::Int)),
        V::String(s) => super::foundation::nsstring(s),
        V::Array(a) => {
            let list: Vec<Id> = a.iter().map(|x| from_json(x, mutable)).collect();
            let out = super::collections::array_from(list.clone(), if mutable { "NSMutableArray" } else { "NSArray" });
            list.into_iter().for_each(|o| release(o));
            out
        }
        V::Object(m) => {
            let pairs: Vec<(Id, Id)> = m.iter().map(|(k, x)| (super::foundation::nsstring(k), from_json(x, mutable))).collect();
            let out = super::collections::dictionary_from(&pairs, if mutable { "NSMutableDictionary" } else { "NSDictionary" });
            pairs.into_iter().for_each(|(k, x)| {
                release(k);
                release(x);
            });
            out
        }
    }
}
/// Foundation objects as JSON; None for anything JSON cannot hold.
pub fn to_json(obj: Id) -> Option<serde_json::Value> {
    use super::collections::{List, Num};
    use serde_json::Value as V;
    if obj == 0 {
        return None;
    }
    if obj == null_object() {
        return Some(V::Null);
    }
    if let Some(d) = dict(obj) {
        let mut m = serde_json::Map::new();
        for &(k, v) in &d.entries {
            m.insert(string(k), to_json(v)?);
        }
        return Some(V::Object(m));
    }
    if state::<List>(obj).is_some() {
        return items(obj).iter().map(|&x| to_json(x)).collect::<Option<Vec<_>>>().map(V::Array);
    }
    if let Some(n) = state::<Num>(obj) {
        return Some(match *n {
            Num::Bool(b) => V::Bool(b),
            Num::Int(i) => V::from(i),
            Num::Float(f) => serde_json::Number::from_f64(f).map_or(V::Null, V::Number),
        });
    }
    responds(isa(obj), sel("UTF8String")).then(|| V::String(string(obj)))
}
extern "C" fn json_object_with_data(_cls: Id, _: Sel, data: Id, options: usize, error: *mut Id) -> Id {
    let bytes = state::<super::collections::Bytes>(data).map_or(&[][..], |b| b.0.as_slice());
    match serde_json::from_slice::<serde_json::Value>(bytes) {
        Ok(v) => autorelease(from_json(&v, options & 1 != 0)),
        Err(e) => {
            if !error.is_null() {
                unsafe { *error = 0 };
            }
            eprintln!("starlight-rt: JSONObjectWithData: {e}");
            0
        }
    }
}
extern "C" fn json_data_with_object(_cls: Id, _: Sel, obj: Id, options: usize, error: *mut Id) -> Id {
    let Some(v) = to_json(obj) else {
        if !error.is_null() {
            unsafe { *error = 0 };
        }
        return 0;
    };
    let text = if options & 1 != 0 { serde_json::to_vec_pretty(&v) } else { serde_json::to_vec(&v) };
    autorelease(super::collections::data(text.unwrap_or_default()))
}
extern "C" fn json_is_valid(_cls: Id, _: Sel, obj: Id) -> bool {
    to_json(obj).is_some()
}

// ---- NSCharacterSet and percent encoding --------------------------------------------------

/// The ASCII members of a character set (non-ASCII characters are never members).
struct CharSet([bool; 128]);

fn charset(extra: &str, alnum: bool) -> Id {
    let mut set = [false; 128];
    for (i, m) in set.iter_mut().enumerate() {
        *m = (alnum && (i as u8).is_ascii_alphanumeric()) || extra.as_bytes().contains(&(i as u8));
    }
    let c = new_of("NSCharacterSet");
    set_state(c, CharSet(set));
    autorelease(c)
}
// Apple's URL component sets.
extern "C" fn cs_query(_cls: Id, _: Sel) -> Id {
    charset("!$&'()*+,-./:;=?@_~", true)
}
extern "C" fn cs_path(_cls: Id, _: Sel) -> Id {
    charset("!$&'()*+,-./:=@_~", true)
}
extern "C" fn cs_host(_cls: Id, _: Sel) -> Id {
    charset("!$&'()*+,-.:;=@[]_~", true)
}
extern "C" fn cs_user(_cls: Id, _: Sel) -> Id {
    charset("!$&'()*+,-.;=_~", true)
}
extern "C" fn cs_alnum(_cls: Id, _: Sel) -> Id {
    charset("", true)
}
extern "C" fn cs_whitespace(_cls: Id, _: Sel) -> Id {
    charset(" \t", false)
}
extern "C" fn cs_whitespace_newline(_cls: Id, _: Sel) -> Id {
    charset(" \t\n\r", false)
}
extern "C" fn str_trim(this: Id, _: Sel, set: Id) -> Id {
    let Some(c) = state::<CharSet>(set) else { return this };
    autorelease(super::foundation::nsstring(string(this).trim_matches(|ch: char| (ch as usize) < 128 && c.0[ch as usize])))
}
extern "C" fn cs_member(this: Id, _: Sel, ch: u16) -> bool {
    state::<CharSet>(this).is_some_and(|c| (ch as usize) < 128 && c.0[ch as usize])
}
fn percent_encode(text: &str, allowed: &[bool; 128]) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if (b as usize) < 128 && allowed[b as usize] {
            out.push(b as char);
        } else {
            out += &format!("%{b:02X}");
        }
    }
    out
}
extern "C" fn str_percent_encode(this: Id, _: Sel, set: Id) -> Id {
    let Some(c) = state::<CharSet>(set) else { return 0 };
    autorelease(super::foundation::nsstring(&percent_encode(&string(this), &c.0)))
}
extern "C" fn str_percent_decode(this: Id, _: Sel) -> Id {
    let text = string(this);
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        match (b[i], b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (b'%', ..) => return 0,
            (c, ..) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_or(0, |t| autorelease(super::foundation::nsstring(&t)))
}

// ---- NSNull, NSWorkspace --------------------------------------------------------------------

pub fn null_object() -> Id {
    static NULL: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *NULL.get_or_init(|| {
        let n = new_of("NSNull");
        unsafe { (*header(n)).refs.store(isize::MAX / 2, Relaxed) };
        n
    })
}
extern "C" fn null_null(_cls: Id, _: Sel) -> Id {
    null_object()
}
extern "C" fn workspace_shared(_cls: Id, _: Sel) -> Id {
    static SHARED: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *SHARED.get_or_init(|| {
        let w = new_of("NSWorkspace");
        unsafe { (*header(w)).refs.store(isize::MAX / 2, Relaxed) };
        w
    })
}
/// NSHTTPCookieAcceptPolicyAlways.
extern "C" fn cookies_all(_this: Id, _: Sel) -> usize {
    0
}
/// Web links open in the user's browser (xdg-open); other schemes are refused.
extern "C" fn workspace_open_url(_this: Id, _: Sel, url: Id) -> bool {
    let text = string(msg0(url, sel!("absoluteString")));
    let lower = text.to_ascii_lowercase();
    // (Studio opens folders and logs too.)
    if !(lower.starts_with("https://") || lower.starts_with("http://") || crate::appkit::desktop() && lower.starts_with("file:///")) {
        eprintln!("starlight-rt: not opening {text}");
        return false;
    }
    std::process::Command::new("xdg-open").arg(&text).spawn().is_ok()
}

extern "C" fn workspace_open_file(_this: Id, _: Sel, path: Id) -> bool {
    std::process::Command::new("xdg-open").arg(string(path)).spawn().is_ok()
}
/// The desktop knows which program opens something: any answer but nil will do.
extern "C" fn workspace_opener(_this: Id, _: Sel, _url: Id) -> Id {
    autorelease(super::system::file_url("/usr/bin/xdg-open"))
}
extern "C" fn workspace_open_with(this: Id, cmd: Sel, urls: Id, _program: Id, _how: Id, done: Id) {
    items(urls).clone().iter().for_each(|&u| { workspace_open_url(this, cmd, u); });
    if done != 0 {
        let f: extern "C" fn(Id, Id, Id) = unsafe { std::mem::transmute(*((done + 16) as *const usize)) };
        f(done, 0, 0);
    }
}
extern "C" fn workspace_running(_this: Id, _: Sel) -> Id {
    autorelease(array(Vec::new()))
}

/// Every running copy of this program with the same guest home, this one included. Studio finds its other windows' processes
/// this way, and the one that a browser's answer to a sign-in belongs to.
fn copies() -> Vec<i32> {
    let part = |pid: i32, file: &str| std::fs::read(format!("/proc/{pid}/{file}")).unwrap_or_default();
    let program = |pid: i32| {
        let command = part(pid, "cmdline");
        let mut args = command.split(|&b| b == 0);
        let runtime = args.next().is_some_and(|a| a.ends_with(b"starlight-rt"));
        args.find(|a| !a.starts_with(b"--")).filter(|_| runtime).map(|a| a.rsplit(|&b| b == b'/').next().unwrap_or(a).to_vec())
    };
    let home = |pid: i32| part(pid, "environ").split(|&b| b == 0).find(|v| v.starts_with(b"STARLIGHT_HOME=")).map(<[u8]>::to_vec);
    let me = std::process::id() as i32;
    // Studio starts differently beside another copy: it loads no web page ahead. For tests while the user's own is open.
    if cfg!(feature = "dev") && std::env::var_os("STARLIGHT_DEBUG_ALONE").is_some() {
        return vec![me];
    }
    let (name, place) = (program(me), home(me));
    let all = std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.parse().ok());
    let mut pids: Vec<i32> = all.filter(|&pid| pid == me || name.is_some() && program(pid) == name && home(pid) == place).collect();
    pids.sort();
    pids
}
struct Running(i32);
extern "C" fn running_with_identifier(_cls: Id, _: Sel, id: Id) -> Id {
    let own = msg0(msg0(class_named("NSBundle").unwrap() as Id, sel!("mainBundle")), sel!("bundleIdentifier"));
    let pids = if own != 0 && string(id) == string(own) { copies() } else { Vec::new() };
    let list = pids.into_iter().map(|pid| {
        let app = new_of("NSRunningApplication");
        set_state(app, Running(pid));
        autorelease(app)
    });
    autorelease(array(list.collect()))
}
extern "C" fn running_pid(this: Id, _: Sel) -> i32 {
    state::<Running>(this).map_or(-1, |r| r.0)
}

// ---- NSOperationQueue ------------------------------------------------------------------------

/// Operation queues as dispatch queues: the main queue runs blocks on the main run loop,
/// any other queue on the dispatch worker pool.
struct OpQueue {
    main: bool,
}
extern "C" fn opq_main(_cls: Id, _: Sel) -> Id {
    static MAIN: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *MAIN.get_or_init(|| {
        let q = new_of("NSOperationQueue");
        set_state(q, OpQueue { main: true });
        unsafe { (*header(q)).refs.store(isize::MAX / 2, Relaxed) };
        q
    })
}
extern "C" fn opq_current(cls: Id, s: Sel) -> Id {
    if super::system::is_main_thread() { opq_main(cls, s) } else { 0 }
}
extern "C" fn opq_add_block(this: Id, _: Sel, block: Id) {
    let main = state::<OpQueue>(this).is_some_and(|q| q.main);
    crate::shims::dispatch::async_block(main, block);
}
extern "C" fn opq_zero(_this: Id, _: Sel) -> usize {
    0
}

// ---- SystemConfiguration: the network is always reachable, with no proxies ----------------

extern "C" fn sc_reachability_create(_alloc: usize, _target: usize) -> Id {
    new_of("NSObject")
}
/// kSCNetworkReachabilityFlagsReachable.
extern "C" fn sc_reachability_flags(_target: Id, flags: *mut u32) -> u8 {
    if !flags.is_null() {
        unsafe { *flags = 2 };
    }
    1
}
extern "C" fn sc_reachability_true(_target: Id, _a: usize, _b: usize) -> u8 {
    1
}
extern "C" fn sc_key_global(_alloc: usize, domain: Id, entity: Id) -> Id {
    super::foundation::nsstring(&format!("{}/Network/Global/{}", string(domain), string(entity)))
}
extern "C" fn sc_copy_proxies(_store: usize) -> Id {
    super::collections::dictionary_from(&[], "NSDictionary")
}

// ---- empty answers --------------------------------------------------------------------------

extern "C" fn empty_array1(_cls: Id, _: Sel, _a: Id) -> Id {
    autorelease(array(Vec::new()))
}
extern "C" fn nil0(_cls: Id, _: Sel) -> Id {
    0
}
extern "C" fn nil1(_cls: Id, _: Sel, _a: Id) -> Id {
    0
}
/// AVAuthorizationStatusDenied: no camera or microphone behind AVFoundation.
/// Microphone permission (AVAuthorizationStatus): authorized (3), or denied (2) when the launcher's
/// "Microphone" setting is off.
fn mic_allowed() -> bool {
    std::env::var_os("STARLIGHT_NO_MIC").is_none()
}
extern "C" fn capture_authorization(_cls: Id, _: Sel, _media: Id) -> isize {
    if mic_allowed() { 3 } else { 2 }
}
/// +[AVCaptureDevice requestAccessForMediaType:completionHandler:]: answers at once with the same decision.
extern "C" fn capture_request_access(_cls: Id, _: Sel, _media: Id, handler: Id) {
    if handler != 0 {
        let f: extern "C" fn(Id, bool) = unsafe { std::mem::transmute(crate::objc::foundation::block_invoke(handler)) };
        f(handler, mic_allowed());
    }
}

pub fn install() {
    let object = class_named("NSObject");
    define_class(
        "NSHTTPCookie",
        object,
        8,
        m! { "name" => cookie_name, "value" => cookie_value, "domain" => cookie_domain, "path" => cookie_path,
             "expiresDate" => cookie_expires, "properties" => cookie_properties, "isSecure" => cookie_secure,
             "isSessionOnly" => cookie_session_only },
        m! { "cookieWithProperties:" => cookie_with_properties, "cookiesWithResponseHeaderFields:forURL:" => cookies_from_headers,
             "requestHeaderFieldsWithCookies:" => header_fields_with_cookies },
    );
    define_class(
        "NSHTTPCookieStorage",
        object,
        8,
        m! { "cookies" => storage_cookies, "cookiesForURL:" => storage_cookies_for_url, "setCookie:" => storage_set_cookie,
             "deleteCookie:" => storage_delete_cookie, "setCookies:forURL:mainDocumentURL:" => storage_set_cookies,
             "setCookieAcceptPolicy:" => ignore1, "cookieAcceptPolicy" => cookies_all },
        m! { "sharedHTTPCookieStorage" => storage_shared },
    );
    define_class("NSKeyedArchiver", object, 8, &[], m! { "archivedDataWithRootObject:requiringSecureCoding:error:" => archive_nil });
    define_class("NSKeyedUnarchiver", object, 8, &[], m! { "unarchivedObjectOfClass:fromData:error:" => unarchive_nil });
    define_class("NSPredicate", object, 8, m! { "evaluateWithObject:" => predicate_evaluate }, m! { "predicateWithFormat:" => predicate_with_format, "predicateWithBlock:" => predicate_with_block });
    add_methods(class_named("NSArray").unwrap(), [(sel("filteredArrayUsingPredicate:"), array_filtered as *const () as usize)]);
    define_class("NSRunningApplication", object, 8, m! { "processIdentifier" => running_pid },
        m! { "runningApplicationsWithBundleIdentifier:" => running_with_identifier });
    define_class(
        "AVCaptureDevice",
        object,
        8,
        &[],
        m! { "devicesWithMediaType:" => empty_array1, "defaultDeviceWithMediaType:" => nil1,
             "authorizationStatusForMediaType:" => capture_authorization,
             "requestAccessForMediaType:completionHandler:" => capture_request_access },
    );
    define_class("WebPreferences", object, 8, &[], m! { "standardPreferences" => nil0 });
    define_class(
        "NSOperationQueue",
        object,
        8,
        m! { "addOperationWithBlock:" => opq_add_block, "operationCount" => opq_zero, "setMaxConcurrentOperationCount:" => ignore1,
             "setName:" => ignore1, "setQualityOfService:" => ignore1, "cancelAllOperations" => opq_zero },
        m! { "mainQueue" => opq_main, "currentQueue" => opq_current },
    );
    let request_methods = m! {
        "initWithURL:" => request_init_url, "URL" => request_url, "HTTPMethod" => request_method,
        "valueForHTTPHeaderField:" => request_header, "allHTTPHeaderFields" => request_headers,
        "copy" => request_copy, "mutableCopy" => request_mutable_copy,
    };
    let request_class_methods = m! { "requestWithURL:" => request_with_url, "requestWithURL:cachePolicy:timeoutInterval:" => request_with_url_policy };
    let req = define_class("NSURLRequest", object, 8, request_methods, request_class_methods);
    define_class(
        "NSMutableURLRequest",
        Some(req),
        8,
        m! { "setHTTPMethod:" => request_set_method, "setValue:forHTTPHeaderField:" => request_set_header, "setURL:" => request_set_url,
             "setHTTPBodyStream:" => ignore1, "setHTTPBody:" => ignore1, "setTimeoutInterval:" => ignore1, "setCachePolicy:" => ignore1 },
        &[],
    );
    define_class(
        "NSJSONSerialization",
        object,
        8,
        &[],
        m! { "JSONObjectWithData:options:error:" => json_object_with_data, "dataWithJSONObject:options:error:" => json_data_with_object,
             "isValidJSONObject:" => json_is_valid },
    );
    define_class("NSNull", object, 8, &[], m! { "null" => null_null });
    define_class(
        "NSCharacterSet",
        object,
        8,
        m! { "characterIsMember:" => cs_member },
        m! { "URLQueryAllowedCharacterSet" => cs_query, "URLFragmentAllowedCharacterSet" => cs_query,
             "URLPathAllowedCharacterSet" => cs_path, "URLHostAllowedCharacterSet" => cs_host,
             "URLUserAllowedCharacterSet" => cs_user, "URLPasswordAllowedCharacterSet" => cs_user,
             "alphanumericCharacterSet" => cs_alnum, "whitespaceCharacterSet" => cs_whitespace,
             "whitespaceAndNewlineCharacterSet" => cs_whitespace_newline },
    );
    add_methods(class_named("NSString").unwrap(), [
        (sel("stringByAddingPercentEncodingWithAllowedCharacters:"), str_percent_encode as *const () as usize),
        (sel("stringByTrimmingCharactersInSet:"), str_trim as *const () as usize),
        (sel("stringByRemovingPercentEncoding"), str_percent_decode as *const () as usize),
    ]);
    define_class("NSWorkspace", object, 8, m! {
        "openURL:" => workspace_open_url, "openFile:" => workspace_open_file, "URLForApplicationToOpenURL:" => workspace_opener,
        "openURLs:withApplicationAtURL:configuration:completionHandler:" => workspace_open_with, "runningApplications" => workspace_running,
    }, m! { "sharedWorkspace" => workspace_shared });
}

// ---- NSKeyedArchiver / NSKeyedUnarchiver -------------------------------------------------------

/// No keyed archives: archiving yields nil and unarchiving finds nothing, each with a nil error
/// (Roblox treats both as "nothing stored").
// ponytail: implement a plist-based archive if a feature ever needs one round-tripped.
extern "C" fn archive_nil(_cls: Id, _: Sel, _object: Id, _secure: bool, error: *mut Id) -> Id {
    if !error.is_null() {
        unsafe { *error = 0 };
    }
    0
}
extern "C" fn unarchive_nil(_cls: Id, _: Sel, _class: Id, _data: Id, error: *mut Id) -> Id {
    if !error.is_null() {
        unsafe { *error = 0 };
    }
    0
}

// ---- Keychain (Security.framework) ----------------------------------------------------------

/// Generic-password keychain items, kept in the guest home like the cookie jar (mode 0600: Roblox
/// stores its login cookie here as "https://www.roblox.com/:SharedROBLOSECURITY"). Items match
/// on service and account; values are the item's data.
#[derive(Clone, PartialEq, Debug)]
struct KeychainItem {
    service: String,
    account: String,
    data: Vec<u8>,
}
/// The items, and when the file they came from was written: another game that shares the login may have changed it since.
static KEYCHAIN: Mutex<Option<(Option<std::time::SystemTime>, Vec<KeychainItem>)>> = Mutex::new(None);
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
const ERR_SEC_DUPLICATE_ITEM: i32 = -25299;

fn s(text: &str) -> Id {
    autorelease(super::foundation::nsstring(text))
}
fn keychain_path() -> std::path::PathBuf {
    login_file("Library/Keychains/starlight-keychain.json")
}
fn with_keychain<T>(f: impl FnOnce(&mut Vec<KeychainItem>) -> T) -> T {
    let mut guard = KEYCHAIN.lock().unwrap();
    let written = if cfg!(test) { None } else { std::fs::metadata(keychain_path()).and_then(|m| m.modified()).ok() };
    if guard.as_ref().is_some_and(|(at, _)| *at != written) {
        *guard = None;
    }
    let (_, items) = guard.get_or_insert_with(|| {
        let text = read_login(&keychain_path(), "keychain").unwrap_or_default();
        let list: Vec<serde_json::Value> = serde_json::from_slice(&text).unwrap_or_default();
        let items = list.iter()
            .filter_map(|v| {
                let field = |k: &str| v[k].as_str().map(str::to_owned);
                let hex = field("data")?;
                let data = (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)).collect::<Result<_, _>>().ok()?;
                Some(KeychainItem { service: field("service")?, account: field("account")?, data })
            })
            .collect();
        (written, items)
    });
    f(items)
}
fn save_keychain(items: &[KeychainItem]) {
    if cfg!(test) {
        return; // never touch the real guest home from tests
    }
    let list: Vec<serde_json::Value> = items
        .iter()
        .map(|i| serde_json::json!({ "service": i.service, "account": i.account, "data": i.data.iter().map(|b| format!("{b:02x}")).collect::<String>() }))
        .collect();
    write_login(&keychain_path(), "keychain", serde_json::to_string(&list).unwrap_or_default().as_bytes());
}
/// A query or attribute dictionary's value for a Security key (our kSec... constants hold their own names).
fn sec_value(attributes: Id, key: &str) -> Id {
    dict(attributes).and_then(|d| d.get(s(key))).unwrap_or(0)
}
fn sec_string(attributes: Id, key: &str) -> Option<String> {
    let v = sec_value(attributes, key);
    (v != 0).then(|| string(v))
}
fn sec_flag(attributes: Id, key: &str) -> bool {
    let v = sec_value(attributes, key);
    v != 0 && msg0(v, sel("boolValue")) & 0xFF != 0
}
fn sec_matches(item: &KeychainItem, query: Id) -> bool {
    sec_string(query, "kSecAttrService").is_none_or(|s| s == item.service) && sec_string(query, "kSecAttrAccount").is_none_or(|a| a == item.account)
}
extern "C" fn sec_item_add(attributes: Id, result: *mut Id) -> i32 {
    if !result.is_null() {
        unsafe { *result = 0 };
    }
    let value = sec_value(attributes, "kSecValueData");
    let data = if value == 0 {
        Vec::new()
    } else {
        let (p, n) = (msg0(value, sel("bytes")) as *const u8, msg0(value, sel("length")));
        if p.is_null() { Vec::new() } else { unsafe { std::slice::from_raw_parts(p, n) }.to_vec() }
    };
    let item = KeychainItem {
        service: sec_string(attributes, "kSecAttrService").unwrap_or_default(),
        account: sec_string(attributes, "kSecAttrAccount").unwrap_or_default(),
        data,
    };
    with_keychain(|items| {
        if items.iter().any(|i| i.service == item.service && i.account == item.account) {
            return ERR_SEC_DUPLICATE_ITEM;
        }
        items.push(item);
        save_keychain(items);
        0
    })
}
/// Returns the first match's data (kSecReturnData) or its attributes (kSecReturnAttributes),
/// following the Copy rule (+1).
extern "C" fn sec_item_copy_matching(query: Id, result: *mut Id) -> i32 {
    if !result.is_null() {
        unsafe { *result = 0 };
    }
    let Some(item) = with_keychain(|items| items.iter().find(|i| sec_matches(i, query)).cloned()) else { return ERR_SEC_ITEM_NOT_FOUND };
    if !result.is_null() {
        let value = if sec_flag(query, "kSecReturnData") {
            super::collections::data(item.data)
        } else if sec_flag(query, "kSecReturnAttributes") {
            let entries = [(s("kSecAttrService"), s(&item.service)), (s("kSecAttrAccount"), s(&item.account))];
            super::collections::dictionary_from(&entries, "NSDictionary")
        } else {
            0
        };
        unsafe { *result = value };
    }
    0
}
extern "C" fn sec_item_delete(query: Id) -> i32 {
    with_keychain(|items| {
        let before = items.len();
        items.retain(|i| !sec_matches(i, query));
        if items.len() == before {
            return ERR_SEC_ITEM_NOT_FOUND;
        }
        save_keychain(items);
        0
    })
}
extern "C" fn sec_item_update(query: Id, attributes: Id) -> i32 {
    let value = sec_value(attributes, "kSecValueData");
    if value == 0 {
        return 0;
    }
    let (p, n) = (msg0(value, sel("bytes")) as *const u8, msg0(value, sel("length")));
    let data = if p.is_null() { Vec::new() } else { unsafe { std::slice::from_raw_parts(p, n) }.to_vec() };
    with_keychain(|items| {
        let mut found = false;
        for i in items.iter_mut().filter(|i| sec_matches(i, query)) {
            i.data = data.clone();
            found = true;
        }
        if !found {
            return ERR_SEC_ITEM_NOT_FOUND;
        }
        save_keychain(items);
        0
    })
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    let mut t = table! {
        "_SecItemAdd" => sec_item_add, "_SecItemCopyMatching" => sec_item_copy_matching,
        "_SecItemDelete" => sec_item_delete, "_SecItemUpdate" => sec_item_update,
        "_SCNetworkReachabilityCreateWithAddress" => sc_reachability_create,
        "_SCNetworkReachabilityCreateWithName" => sc_reachability_create,
        "_SCNetworkReachabilityGetFlags" => sc_reachability_flags,
        "_SCNetworkReachabilitySetCallback" => sc_reachability_true,
        "_SCNetworkReachabilityScheduleWithRunLoop" => sc_reachability_true,
        "_SCNetworkReachabilityUnscheduleFromRunLoop" => sc_reachability_true,
        "_SCNetworkReachabilitySetDispatchQueue" => sc_reachability_true,
        "_SCDynamicStoreCopyProxies" => sc_copy_proxies,
        "_SCDynamicStoreKeyCreateNetworkGlobalEntity" => sc_key_global,
    };
    t.extend(cookie_keys());
    t
}

fn cookie_keys() -> Vec<(&'static str, usize)> {
    ["Name", "Value", "Domain", "OriginURL", "Path", "Expires", "Secure", "Version"]
        .iter()
        .map(|&k| (&*Box::leak(format!("_NSHTTPCookie{k}").into_boxed_str()), string_constant(k)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Studio keeps its login in cookies made from an address, not a domain. It must find them again after a restart.
    #[test]
    fn a_cookie_from_an_address() {
        // (never the real login: no other test reads or writes the cookie file)
        let home = std::env::temp_dir().join(format!("starlight-cookie-test-{}", std::process::id()));
        unsafe { std::env::set_var("STARLIGHT_LOGIN", &home) };
        crate::objc::foundation::init();
        let pool = pool_push();
        let k = crate::objc::foundation::nsstring;
        let url = msg1(class_named("NSURL").unwrap() as Id, sel!("URLWithString:"), k("https://www.roblox.com/Keys/userid"));
        let props = msg0(class_named("NSMutableDictionary").unwrap() as Id, sel!("new"));
        let later = msg0(class_named("NSDate").unwrap() as Id, sel!("distantFuture"));
        let constants: std::collections::HashMap<_, _> = symbols().into_iter().collect();
        for (key, value) in [("OriginURL", url), ("Name", k("userid")), ("Value", k("42")), ("Path", k("/Keys/userid")), ("Expires", later)] {
            let constant = unsafe { *(constants[&*format!("_NSHTTPCookie{key}")] as *const Id) };
            crate::appkit::msg_n(props, sel!("setObject:forKey:"), &[value, constant]);
        }
        let cookie = cookie_with_properties(0, sel!("x"), props);
        assert_eq!(["Name", "Value", "Domain", "Path"].map(|p| string(prop(cookie, p))), ["userid", "42", "www.roblox.com", "/Keys/userid"]);
        storage_set_cookie(0, sel!("x"), cookie);
        let found = || items(storage_cookies_for_url(0, sel!("x"), url)).iter().map(|&c| string(prop(c, "Value"))).collect::<Vec<_>>();
        JAR.lock().unwrap().clear();
        *SEEN.lock().unwrap() = None; // a restart
        assert_eq!(found(), ["42"]);
        // Another game renews the key: we use the new one, and saving something else does not bring the old one back.
        let theirs = std::fs::read_to_string(jar_path()).unwrap().replace("\t42\t", "\t43\t");
        crate::vault::write_private(&jar_path(), theirs.as_bytes()).unwrap();
        assert_eq!(found(), ["43"]);
        let other = make_cookie(&Parsed { name: "other".into(), value: "1".into(), domain: "x.com".into(), path: "/".into(), expires: Some(now() + 60.0), secure: false });
        storage_set_cookie(0, sel!("x"), other);
        let text = std::fs::read_to_string(jar_path()).unwrap();
        std::fs::remove_dir_all(&home).unwrap();
        assert!(text.contains("\t43\t") && !text.contains("\t42\t") && text.contains("other\t1"), "{text}");
        pool_pop(pool);
    }

    #[test]
    fn cookie_domains() {
        assert!(domain_matches("www.roblox.com", ".roblox.com"));
        assert!(domain_matches("roblox.com", "roblox.com"));
        assert!(!domain_matches("evilroblox.com", ".roblox.com"));
        assert!(!domain_matches("roblox.com", ""));
        assert!(path_matches("/v1/x", "/v1") && path_matches("/", "/") && !path_matches("/v10", "/v1"));
    }

    #[test]
    fn percent_encoding() {
        let mut query = [false; 128];
        for (i, m) in query.iter_mut().enumerate() {
            *m = (i as u8).is_ascii_alphanumeric() || b"!$&'()*+,-./:;=?@_~".contains(&(i as u8));
        }
        assert_eq!(percent_encode("https://x.com/a b?q=\"é\"", &query), "https://x.com/a%20b?q=%22%C3%A9%22");
    }

    #[test]
    fn keychain_round_trip() {
        super::super::foundation::init();
        *KEYCHAIN.lock().unwrap() = Some((None, Vec::new()));
        let item = |extra: &[(&str, Id)]| {
            let mut e = vec![(s("kSecAttrService"), s("https://www.roblox.com/")), (s("kSecAttrAccount"), s("SharedROBLOSECURITY"))];
            e.extend(extra.iter().map(|&(k, v)| (s(k), v)));
            super::super::collections::dictionary_from(&e, "NSDictionary")
        };
        let secret = super::super::collections::data(b"cookie".to_vec());
        assert_eq!(sec_item_add(item(&[("kSecValueData", secret)]), std::ptr::null_mut()), 0);
        assert_eq!(sec_item_add(item(&[("kSecValueData", secret)]), std::ptr::null_mut()), ERR_SEC_DUPLICATE_ITEM);
        let yes = msg1(class_named("NSNumber").unwrap() as Id, sel("numberWithBool:"), 1);
        let mut out = 0;
        assert_eq!(sec_item_copy_matching(item(&[("kSecReturnData", yes)]), &mut out), 0);
        assert_eq!(super::super::collections::bytes_of(out), b"cookie");
        assert_eq!(sec_item_delete(item(&[])), 0);
        assert_eq!(sec_item_copy_matching(item(&[("kSecReturnData", yes)]), &mut out), ERR_SEC_ITEM_NOT_FOUND);
    }

    #[test]
    fn json_round_trip() {
        super::super::foundation::init();
        let v: serde_json::Value = serde_json::from_str(r#"{"a":[1,2.5,true,null,"x"],"b":{"c":"d"}}"#).unwrap();
        assert_eq!(to_json(from_json(&v, false)), Some(v));
    }

    #[test]
    fn set_cookie_parsing() {
        assert_eq!(parse_http_date("Wed, 21 Oct 2015 07:28:00 GMT"), Some(1_445_412_480.0));
        assert_eq!(parse_http_date("Thu, 01-Jan-70 00:00:01 GMT"), Some(1.0));
        let h = "A=1; domain=roblox.com; path=/; expires=Wed, 21 Oct 2015 07:28:00 GMT; secure; HttpOnly, B=x=y; Max-Age=10";
        let c = parse_set_cookie(h, "auth.roblox.com", 100.0);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0], Parsed { name: "A".into(), value: "1".into(), domain: ".roblox.com".into(), path: "/".into(), expires: Some(1_445_412_480.0), secure: true });
        assert_eq!((c[1].value.as_str(), c[1].domain.as_str(), c[1].expires), ("x=y", "auth.roblox.com", Some(110.0)));
    }
}
