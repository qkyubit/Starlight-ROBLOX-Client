//! CoreText's font list on fontconfig (system library, dlopen'd): which fonts exist and what they are. Qt draws the glyphs
//! itself, with its own FreeType (`QT_QPA_PLATFORM=cocoa:fontengine=freetype`, see `qt::prepare`), so nothing here draws.

use super::*;
use crate::objc::collections::{data, dictionary_from, num};
use crate::objc::system::file_url;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::OnceLock;

type Ptr = *mut c_void;

#[repr(C)]
struct FontSet {
    count: c_int,
    space: c_int,
    fonts: *mut Ptr,
}
struct Fontconfig {
    list: extern "C" fn(Ptr, Ptr, Ptr) -> *mut FontSet,
    sort: extern "C" fn(Ptr, Ptr, c_int, *mut Ptr, *mut c_int) -> *mut FontSet,
    find: extern "C" fn(Ptr, Ptr, *mut c_int) -> Ptr,
    substitute: extern "C" fn(Ptr, Ptr, c_int) -> c_int,
    defaults: extern "C" fn(Ptr),
    parse: extern "C" fn(*const c_char) -> Ptr,
    query: extern "C" fn(*const c_char, u32, Ptr, *mut c_int) -> Ptr,
    text: extern "C" fn(Ptr, *const c_char, c_int, *mut *const c_char) -> c_int,
    number: extern "C" fn(Ptr, *const c_char, c_int, *mut c_int) -> c_int,
    pattern: extern "C" fn() -> Ptr,
    objects: extern "C" fn() -> Ptr,
    add: extern "C" fn(Ptr, *const c_char) -> c_int,
}

// Each transmute's target is the field it initialises.
#[allow(clippy::missing_transmute_annotations)]
fn fc() -> Option<&'static Fontconfig> {
    static F: OnceLock<Option<Fontconfig>> = OnceLock::new();
    F.get_or_init(|| unsafe {
        let lib = libc::dlopen(c"libfontconfig.so.1".as_ptr(), libc::RTLD_NOW);
        macro_rules! f {
            ($name:literal) => {{
                let p = if lib.is_null() { lib } else { libc::dlsym(lib, concat!($name, "\0").as_ptr().cast()) };
                if p.is_null() {
                    eprintln!("starlight-rt: fonts: {} not found in libfontconfig.so.1", $name);
                    return None;
                }
                std::mem::transmute::<*mut c_void, _>(p)
            }};
        }
        Some(Fontconfig {
            list: f!("FcFontList"),
            sort: f!("FcFontSort"),
            find: f!("FcFontMatch"),
            substitute: f!("FcConfigSubstitute"),
            defaults: f!("FcDefaultSubstitute"),
            parse: f!("FcNameParse"),
            query: f!("FcFreeTypeQuery"),
            text: f!("FcPatternGetString"),
            number: f!("FcPatternGetInteger"),
            pattern: f!("FcPatternCreate"),
            objects: f!("FcObjectSetCreate"),
            add: f!("FcObjectSetAdd"),
        })
    })
    .as_ref()
}

#[derive(Clone, Debug, PartialEq)]
struct Face {
    family: String,
    style: String,
    path: String,
    /// fontconfig's scale: 80 regular, 200 bold.
    weight: i32,
    italic: bool,
    mono: bool,
}

/// Qt opens the first font of a file only, so faces further inside a collection are left out.
fn face(pattern: Ptr) -> Option<Face> {
    let fc = fc()?;
    let text = |key: &CStr| {
        let mut p = std::ptr::null();
        ((fc.text)(pattern, key.as_ptr(), 0, &mut p) == 0).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
    };
    let number = |key: &CStr| {
        let mut n = 0;
        ((fc.number)(pattern, key.as_ptr(), 0, &mut n) == 0).then_some(n)
    };
    if number(c"index").unwrap_or(0) != 0 {
        return None;
    }
    Some(Face {
        family: text(c"family")?,
        style: text(c"style").unwrap_or_else(|| "Regular".into()),
        path: text(c"file")?,
        weight: number(c"weight").unwrap_or(80),
        italic: number(c"slant").unwrap_or(0) > 0,
        mono: number(c"spacing").unwrap_or(0) >= 100,
    })
}
/// Every scalable font of the system.
fn faces() -> &'static [Face] {
    static ALL: OnceLock<Vec<Face>> = OnceLock::new();
    ALL.get_or_init(|| {
        let Some(fc) = fc() else { return Vec::new() };
        let wanted = (fc.objects)();
        for key in [c"family", c"style", c"file", c"index", c"weight", c"slant", c"spacing"] {
            (fc.add)(wanted, key.as_ptr());
        }
        let set = (fc.list)(std::ptr::null_mut(), (fc.pattern)(), wanted);
        let mut all = in_set(set);
        all.retain(|f| [".ttf", ".otf", ".ttc", ".otc"].iter().any(|e| f.path.to_lowercase().ends_with(e)));
        all.sort_by(|a, b| (&a.family, a.weight, a.italic).cmp(&(&b.family, b.weight, b.italic)));
        all
    })
}
fn in_set(set: *mut FontSet) -> Vec<Face> {
    if set.is_null() {
        return Vec::new();
    }
    let set = unsafe { &*set };
    (0..set.count as usize).filter_map(|i| face(unsafe { *set.fonts.add(i) })).collect()
}
/// A search for a family: fontconfig's own rules pick what stands in for a missing one ("Helvetica" is Nimbus Sans or Arimo).
fn search(family: &str) -> Option<Ptr> {
    let fc = fc()?;
    let pattern = (fc.parse)(CString::new(family.replace(['\0', '-', ':'], " ")).ok()?.as_ptr());
    (fc.substitute)(std::ptr::null_mut(), pattern, 0);
    (fc.defaults)(pattern);
    Some(pattern)
}
fn closest(family: &str) -> Option<Face> {
    let mut result = 0;
    face((fc()?.find)(std::ptr::null_mut(), search(family)?, &mut result)).or_else(|| faces().first().cloned())
}
/// The fonts macOS always has, under their own names: apps ask for them without looking whether they are there.
const APPLE: [(&str, &str); 6] = [("Helvetica", "sans-serif"), ("Helvetica Neue", "sans-serif"), ("Arial", "Arial"), ("Menlo", "monospace"), ("Courier New", "monospace"), ("Times New Roman", "serif")];

fn family(name: &str) -> Vec<Face> {
    let of = |name: &str| -> Vec<Face> { faces().iter().filter(|f| f.family.eq_ignore_ascii_case(name)).cloned().collect() };
    let found = of(name);
    match APPLE.iter().find(|a| found.is_empty() && a.0.eq_ignore_ascii_case(name)) {
        Some((apple, generic)) => {
            let mut stand_in = closest(generic).map_or(Vec::new(), |f| of(&f.family));
            stand_in.iter_mut().for_each(|f| f.family = (*apple).into());
            stand_in
        }
        None => found,
    }
}

// ---- CTFontDescriptor and CTFont: one kind of object, attributes first, then what its face says ----

struct Font {
    face: Option<Face>,
    attributes: Id,
    size: f64,
}
impl Drop for Font {
    fn drop(&mut self) {
        release(self.attributes);
    }
}
fn object(face: Option<Face>, attributes: Id, size: f64) -> Id {
    let obj = new_of("CTFont");
    set_state(obj, Font { face, attributes: retain(attributes), size });
    obj
}
fn attribute(font: &Font, name: Id) -> Id {
    if font.attributes == 0 { 0 } else { dict(font.attributes).and_then(|d| d.get(name)).unwrap_or(0) }
}
/// The face a descriptor stands for: its own, else the first of the family it names.
fn face_of(obj: Id) -> Option<Face> {
    let font = state::<Font>(obj)?;
    font.face.clone().or_else(|| matching(font).into_iter().next())
}
fn matching(font: &Font) -> Vec<Face> {
    if let Some(f) = &font.face {
        return vec![f.clone()];
    }
    let name = |key: &str| {
        let key = nsstring(key);
        let value = attribute(font, key);
        release(key);
        (value != 0).then(|| string(value))
    };
    name("kCTFontFamilyNameAttribute").or_else(|| name("kCTFontNameAttribute")).map_or(Vec::new(), |n| family(&n))
}

fn dictionary(entries: &[(&str, Id)]) -> Id {
    let entries: Vec<(Id, Id)> = entries.iter().map(|&(k, v)| (nsstring(k), v)).collect();
    let d = dictionary_from(&entries, "NSDictionary");
    entries.iter().for_each(|e| {
        release(e.0);
        release(e.1);
    });
    d
}
/// CoreText's weights, from -1 to 1 (0 regular, 0.4 bold).
fn weight(fontconfig: i32) -> f64 {
    match fontconfig {
        ..=20 => -0.8,
        21..=45 => -0.6,
        46..=60 => -0.4,
        61..=90 => 0.0,
        91..=140 => 0.23,
        141..=190 => 0.3,
        191..=202 => 0.4,
        203..=207 => 0.56,
        _ => 0.62,
    }
}
fn traits(f: &Face) -> Id {
    const ITALIC: i64 = 1;
    const BOLD: i64 = 2;
    const MONOSPACE: i64 = 1 << 10;
    let symbolic = if f.italic { ITALIC } else { 0 } | if f.weight >= 180 { BOLD } else { 0 } | if f.mono { MONOSPACE } else { 0 };
    dictionary(&[
        ("kCTFontSymbolicTrait", number(Num::Int(symbolic))),
        ("kCTFontWeightTrait", number(Num::Float(weight(f.weight)))),
        ("kCTFontSlantTrait", number(Num::Float(if f.italic { 0.07 } else { 0.0 }))),
        ("kCTFontWidthTrait", number(Num::Float(0.0))),
    ])
}
extern "C" fn copy_attribute(obj: Id, name: Id) -> Id {
    let Some(font) = state::<Font>(obj) else { return 0 };
    let own = attribute(font, name);
    if own != 0 {
        return retain(own);
    }
    let Some(f) = face_of(obj) else { return 0 };
    match string(name).as_str() {
        "kCTFontFamilyNameAttribute" => nsstring(&f.family),
        "kCTFontStyleNameAttribute" => nsstring(&f.style),
        "kCTFontNameAttribute" => nsstring(&format!("{}-{}", f.family, f.style).replace(' ', "")),
        "kCTFontDisplayNameAttribute" => nsstring(&format!("{} {}", f.family, f.style)),
        "kCTFontTraitsAttribute" => traits(&f),
        "kCTFontSizeAttribute" => number(Num::Float(font.size)),
        "kCTFontURLAttribute" => file_url(&f.path),
        _ => 0,
    }
}
extern "C" fn with_attributes(attributes: Id) -> Id {
    object(None, attributes, 0.0)
}
/// The old attributes with the new ones over them.
extern "C" fn copy_with_attributes(obj: Id, attributes: Id) -> Id {
    let Some(font) = state::<Font>(obj) else { return 0 };
    let mut all: Vec<(Id, Id)> = Vec::new();
    for d in [font.attributes, attributes] {
        if d != 0 {
            let keys = msg0(d, sel("allKeys"));
            all.extend(items(keys).iter().map(|&k| (k, msg1(d, sel("objectForKey:"), k))));
        }
    }
    let merged = dictionary_from(&all, "NSDictionary");
    let new = object(font.face.clone(), merged, font.size);
    release(merged);
    new
}
extern "C" fn matching_all(obj: Id, _mandatory: Id) -> Id {
    let found = state::<Font>(obj).map_or(Vec::new(), |f| matching(f));
    if found.is_empty() { 0 } else { array_of(found) }
}
fn array_of(faces: Vec<Face>) -> Id {
    let objects: Vec<Id> = faces.into_iter().map(|f| object(Some(f), 0, 0.0)).collect();
    let a = array(objects.clone());
    objects.into_iter().for_each(|o| release(o));
    a
}
extern "C" fn matching_one(obj: Id, _mandatory: Id) -> Id {
    face_of(obj).map_or(0, |f| object(Some(f), 0, 0.0))
}
extern "C" fn families() -> Id {
    let mut names: Vec<&str> = faces().iter().map(|f| f.family.as_str()).chain(APPLE.map(|a| a.0)).collect();
    names.sort_unstable();
    names.dedup();
    let names: Vec<Id> = names.into_iter().map(nsstring).collect();
    let a = array(names.clone());
    names.into_iter().for_each(|o| release(o));
    a
}
/// A font always comes back, as on macOS: another one where the wanted one does not exist.
extern "C" fn font_with_descriptor(obj: Id, size: f64, _matrix: usize) -> Id {
    let key = nsstring("kCTFontSizeAttribute");
    let named = state::<Font>(obj).map_or(0, |f| attribute(f, key));
    release(key);
    let size = if size > 0.0 { size } else if named != 0 { num(named).into_f64() } else { 12.0 };
    face_of(obj).or_else(|| closest("sans-serif")).map_or(0, |f| object(Some(f), 0, size))
}
extern "C" fn font_with_name(name: Id, size: f64, _matrix: usize) -> Id {
    let found = family(&string(name)).into_iter().next();
    found.or_else(|| closest(&string(name))).map_or(0, |f| object(Some(f), 0, if size > 0.0 { size } else { 12.0 }))
}
/// CTFontCreateUIFontForLanguage: the desktop's own sans-serif, or monospace, at macOS's sizes.
extern "C" fn ui_font(kind: u32, size: f64, _language: Id) -> Id {
    let bold = matches!(kind, 3 | 5 | 7);
    let usual = match kind {
        0 => 12.0,
        1 | 4 | 5 | 19 => 11.0,
        6 | 7 => 9.0,
        10 => 10.0,
        _ => 13.0,
    };
    let Some(regular) = closest(if kind == 1 { "monospace" } else { "sans-serif" }) else { return 0 };
    let face = family(&regular.family).into_iter().find(|f| bold && f.weight == 200 && !f.italic).unwrap_or(regular);
    object(Some(face), 0, if size > 0.0 { size } else { usual })
}
extern "C" fn descriptor_of(font: Id) -> Id {
    retain(font)
}
/// What stands in for characters the font does not have.
extern "C" fn cascade(font: Id, _languages: Id) -> Id {
    let (Some(fc), Some(own)) = (fc(), face_of(font)) else { return 0 };
    let Some(pattern) = search(&own.family) else { return 0 };
    let mut result = 0;
    let mut list = in_set((fc.sort)(std::ptr::null_mut(), pattern, 1, std::ptr::null_mut(), &mut result));
    let mut seen = vec![own.family];
    list.retain(|f| !seen.contains(&f.family) && { seen.push(f.family.clone()); true });
    list.truncate(30);
    array_of(list)
}
/// A font the app brings as bytes: fontconfig only reads files, so it gets one that exists in memory only.
extern "C" fn from_data(bytes: Id) -> Id {
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
    let fd = unsafe { libc::memfd_create(c"font".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return 0;
    }
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    if file.write_all(crate::objc::collections::bytes_of(bytes)).is_err() {
        return 0;
    }
    match read_face(&format!("/proc/self/fd/{}", file.as_raw_fd())) {
        Some(f) => {
            let _ = file.into_raw_fd(); // stays open as long as the program runs: the descriptor's path leads to it
            object(Some(f), 0, 0.0)
        }
        None => 0,
    }
}
extern "C" fn from_url(url: Id) -> Id {
    let path = string(msg0(url, sel("path")));
    read_face(&path).map_or(0, |f| array_of(vec![f]))
}
fn read_face(path: &str) -> Option<Face> {
    let c = CString::new(path).ok()?;
    let mut count = 0;
    let pattern = (fc()?.query)(c.as_ptr(), 0, std::ptr::null_mut(), &mut count);
    if pattern.is_null() { None } else { face(pattern).map(|f| Face { path: path.into(), ..f }) }
}

/// One table of a font file ('OS/2', …); the first font's in a collection.
fn table(file: &[u8], tag: [u8; 4]) -> Option<&[u8]> {
    let word = |at: usize| Some(u32::from_be_bytes(file.get(at..at + 4)?.try_into().unwrap()) as usize);
    let start = if file.starts_with(b"ttcf") { word(12)? } else { 0 };
    let count = u16::from_be_bytes(file.get(start + 4..start + 6)?.try_into().unwrap()) as usize;
    let entry = (0..count).map(|i| start + 12 + i * 16).find(|&at| file.get(at..at + 4) == Some(&tag))?;
    let (offset, length) = (word(entry + 8)?, word(entry + 12)?);
    file.get(offset..offset.checked_add(length)?)
}
extern "C" fn copy_table(font: Id, tag: u32, _options: u32) -> Id {
    let Some(f) = face_of(font) else { return 0 };
    // Fonts are asked for one after the other, a few tables each: the last file is kept.
    static LAST: Mutex<(String, Vec<u8>)> = Mutex::new((String::new(), Vec::new()));
    let mut last = LAST.lock().unwrap();
    if last.0 != f.path {
        *last = (f.path.clone(), std::fs::read(&f.path).unwrap_or_default());
    }
    table(&last.1, tag.to_be_bytes()).map_or(0, |t| data(t.to_vec()))
}
extern "C" fn size_of_font(font: Id) -> f64 {
    state::<Font>(font).map_or(0.0, |f| f.size)
}
extern "C" fn family_of_font(font: Id) -> Id {
    face_of(font).map_or(0, |f| nsstring(&f.family))
}

// ---- NSFontManager ----

extern "C" fn localized(_this: Id, _: Sel, family: Id, _face: Id) -> Id {
    family
}
extern "C" fn all_families(_this: Id, _: Sel) -> Id {
    autorelease(families())
}
extern "C" fn manager(_cls: Id, _: Sel) -> Id {
    static SHARED: AtomicUsize = AtomicUsize::new(0);
    crate::objc::system::singleton(&SHARED, "NSFontManager")
}

macro_rules! m {
    ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] };
}
macro_rules! symbols {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

pub fn define() {
    define_class("CTFont", class_named("NSObject"), 8, &[], &[]);
    define_class("NSFontManager", class_named("NSObject"), 8, m! {
        "localizedNameForFamily:face:" => localized, "availableFontFamilies" => all_families,
    }, m! { "sharedFontManager" => manager });
}
pub fn symbols() -> Vec<(&'static str, usize)> {
    symbols! {
        "_CTFontManagerCopyAvailableFontFamilyNames" => families, "_CTFontDescriptorCreateWithAttributes" => with_attributes,
        "_CTFontDescriptorCreateCopyWithAttributes" => copy_with_attributes, "_CTFontDescriptorCreateMatchingFontDescriptors" => matching_all,
        "_CTFontDescriptorCreateMatchingFontDescriptor" => matching_one, "_CTFontDescriptorCopyAttribute" => copy_attribute,
        "_CTFontCopyAttribute" => copy_attribute, "_CTFontCreateWithFontDescriptor" => font_with_descriptor,
        "_CTFontCreateWithName" => font_with_name, "_CTFontCreateUIFontForLanguage" => ui_font, "_CTFontCopyFontDescriptor" => descriptor_of,
        "_CTFontCopyDefaultCascadeListForLanguages" => cascade, "_CTFontManagerCreateFontDescriptorFromData" => from_data,
        "_CTFontManagerCreateFontDescriptorsFromURL" => from_url, "_CTFontCopyTable" => copy_table, "_CTFontGetSize" => size_of_font,
        "_CTFontCopyFamilyName" => family_of_font,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_and_descriptors() {
        // A font file with one table, 'OS/2', of three bytes; the same as the second half of a collection.
        let mut file = b"\0\x01\0\0\0\x01\0\0\0\0\0\0OS/2\0\0\0\0".to_vec();
        file.extend(28u32.to_be_bytes());
        file.extend(3u32.to_be_bytes());
        file.extend([7, 8, 9]);
        assert_eq!(table(&file, *b"OS/2"), Some(&[7u8, 8, 9][..]));
        assert_eq!(table(&file, *b"name"), None);
        assert_eq!(table(&file[..30], *b"OS/2"), None);

        crate::objc::symbols();
        crate::appkit::symbols();
        define();
        if faces().is_empty() {
            return; // no fonts here
        }
        let (key, name) = (nsstring("kCTFontFamilyNameAttribute"), nsstring("Helvetica"));
        let asked = with_attributes(dictionary_from(&[(key, name)], "NSDictionary"));
        let found = matching_one(asked, 0);
        assert_eq!(string(copy_attribute(found, key)), "Helvetica");
        let os2 = copy_table(found, u32::from_be_bytes(*b"OS/2"), 0);
        assert!(crate::objc::collections::bytes_of(os2).len() >= 78);
        let path = string(msg0(copy_attribute(found, nsstring("kCTFontURLAttribute")), sel("path")));
        let bytes = from_data(data(std::fs::read(&path).unwrap()));
        assert_eq!(face_of(bytes).unwrap().family, read_face(&path).unwrap().family);
    }
}
