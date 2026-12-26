//! Maps Mach-O images into this process, applies their rebases and binds, and runs them.
//! Binds are all resolved at load (lazy ones too), so the guest never stalls in a binder.
//!
//! Images: the main executable plus our own dylibs (libc++). Each import resolves by its
//! two-level library name: a loaded dylib with that install name, else the shims, else any
//! loaded image's exports. Weak C++ definitions coalesce to the main executable's, as with
//! dyld's load order (main first).

use crate::fault::{self, PoisonBuilder};
use crate::macho::{BindKind, Image, Ordinal, Result};
use crate::shims::pthread::Tlv;
use std::collections::HashMap;
use std::ffi::{CString, c_char};
use std::os::fd::AsRawFd;

const PAGE: u64 = 4096;
const S_MOD_INIT_FUNC_POINTERS: u32 = 0x9;
const S_THREAD_LOCAL_REGULAR: u32 = 0x11;
const S_THREAD_LOCAL_ZEROFILL: u32 = 0x12;
const S_THREAD_LOCAL_VARIABLES: u32 = 0x13;
const S_INIT_FUNC_OFFSETS: u32 = 0x16;

/// Finds a host implementation of `symbol` exported by guest library `library`.
pub type Lookup<'a> = &'a dyn Fn(&str, &str) -> Option<usize>;

pub struct Mapped {
    /// Install name's last component ("libc++.1.dylib"), or the file name.
    pub name: String,
    pub path: String,
    data: Vec<u8>,
    segments: Vec<usize>,
    pub slide: u64,
    pub lo: usize,
    pub hi: usize,
    pub header: usize,
    pub entry: Option<usize>,
    pub initializers: Vec<usize>,
    pub tlv: Option<Tlv>,
    /// Exported symbol -> (address, weak definition).
    exports: HashMap<String, (usize, bool)>,
}

impl Mapped {
    /// Exported symbol -> address, for dlsym.
    pub fn export_map(&self) -> HashMap<String, usize> {
        self.exports.iter().map(|(k, v)| (k.clone(), v.0)).collect()
    }
}

pub struct Loaded {
    /// The main executable first, then the dylibs.
    pub images: Vec<Mapped>,
    pub binds: usize,
    /// Imports of missing weak dylibs or weak_import symbols bound to null.
    pub nulled: usize,
    /// "library symbol" of every import bound to the poison region.
    pub unresolved: Vec<String>,
}

fn os_error(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
}

/// Reserves [64 KiB, 4 GiB) as macOS's __PAGEZERO does, so no host allocation lands where
/// a 64-bit macOS process never has memory.
pub fn reserve_low_4g() {
    let start = 0x1_0000usize;
    let p = unsafe {
        libc::mmap(
            start as *mut _,
            0x1_0000_0000 - start,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | libc::MAP_FIXED_NOREPLACE,
            -1,
            0,
        )
    };
    if p == libc::MAP_FAILED {
        eprintln!("starlight-rt: warning: {}", os_error("low 4 GiB reservation"));
    }
}

/// A Mach-O file's x86_64 code, and where in the file it starts.
pub fn read(path: &str) -> Result<(Vec<u8>, u64)> {
    let mut data = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let slice = crate::macho::slice(&data).map_err(|e| format!("{path}: {e}"))?;
    data.truncate(slice.end);
    data.drain(..slice.start);
    Ok((data, slice.start as u64))
}

/// Maps one image and slides it; binds come later, once every image's exports are known.
fn map(path: &str) -> Result<Mapped> {
    let (data, start) = read(path)?;
    let file = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let image = Image::parse(&data)?;

    // __PAGEZERO is the segment with no access and no file data; everything else is mapped.
    let segments: Vec<usize> = (0..image.segments.len())
        .filter(|&i| {
            let s = &image.segments[i];
            s.vmsize > 0 && !(s.initprot == 0 && s.maxprot == 0 && s.filesize == 0)
        })
        .collect();
    let lo = segments.iter().map(|&i| image.segments[i].vmaddr).min().ok_or("no segments")?;
    let hi = segments.iter().map(|&i| image.segments[i].vmaddr + image.segments[i].vmsize).max().unwrap();

    // Prefer the link address (slide 0: the rebase pass is skipped); otherwise any address.
    let reserve = |at: usize, flags| unsafe {
        libc::mmap(
            at as *mut _,
            (hi - lo) as usize,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | flags,
            -1,
            0,
        )
    };
    let mut base = if lo >= 0x1_0000 { reserve(lo as usize, libc::MAP_FIXED_NOREPLACE) } else { libc::MAP_FAILED };
    if base == libc::MAP_FAILED {
        base = reserve(0, 0);
    }
    if base == libc::MAP_FAILED {
        return Err(os_error("image reservation"));
    }
    let slide = (base as u64).wrapping_sub(lo);

    for &i in &segments {
        let s = &image.segments[i];
        let addr = s.vmaddr.wrapping_add(slide);
        if (start + s.fileoff) % PAGE != 0 || s.vmaddr % PAGE != 0 {
            return Err(format!("segment {} is not page aligned", s.name));
        }
        let rw = libc::PROT_READ | libc::PROT_WRITE;
        let file_pages = s.filesize.next_multiple_of(PAGE).min(s.vmsize);
        if s.filesize > 0 {
            let p = unsafe {
                libc::mmap(addr as *mut _, file_pages as usize, rw, libc::MAP_PRIVATE | libc::MAP_FIXED, file.as_raw_fd(), (start + s.fileoff) as libc::off_t)
            };
            if p == libc::MAP_FAILED {
                return Err(os_error(&format!("mapping {}", s.name)));
            }
            // File bytes past filesize in the last page belong to the next segment: zero them.
            let tail = file_pages.saturating_sub(s.filesize);
            unsafe { std::ptr::write_bytes((addr + s.filesize) as *mut u8, 0, tail as usize) };
        }
        if s.vmsize > file_pages {
            let rest = (addr + file_pages) as *mut _;
            if unsafe { libc::mprotect(rest, (s.vmsize - file_pages) as usize, rw) } != 0 {
                return Err(os_error(&format!("zero fill of {}", s.name)));
            }
        }
    }

    if slide != 0 {
        for r in image.rebases()? {
            let p = slot(&image, slide, r.segment, r.offset)?;
            unsafe { p.write_unaligned(p.read_unaligned().wrapping_add(slide)) };
        }
    }

    let text = image.segments.iter().find(|s| s.fileoff == 0 && s.filesize > 0).ok_or("no __TEXT segment")?;
    let header = text.vmaddr.wrapping_add(slide) as usize;

    let mut initializers = Vec::new();
    let (mut tlv_vars, mut tlv_lo, mut tlv_hi) = (None, u64::MAX, 0u64);
    for s in image.segments.iter().flat_map(|s| &s.sections) {
        match s.flags & 0xFF {
            S_MOD_INIT_FUNC_POINTERS => {
                let first = s.addr.wrapping_add(slide) as *const u64;
                initializers.extend((0..s.size as usize / 8).map(|i| unsafe { first.add(i).read_unaligned() } as usize));
            }
            S_INIT_FUNC_OFFSETS => {
                let first = s.addr.wrapping_add(slide) as *const u32;
                initializers.extend((0..s.size as usize / 4).map(|i| header + unsafe { first.add(i).read_unaligned() } as usize));
            }
            S_THREAD_LOCAL_REGULAR | S_THREAD_LOCAL_ZEROFILL => {
                tlv_lo = tlv_lo.min(s.addr);
                tlv_hi = tlv_hi.max(s.addr + s.size);
            }
            S_THREAD_LOCAL_VARIABLES => tlv_vars = Some((s.addr.wrapping_add(slide) as usize, s.size as usize / 24)),
            _ => {}
        }
    }
    // The per-thread template is the image's own (never touched) copy of its TLV sections.
    let tlv = tlv_vars.map(|(descriptors, count)| Tlv {
        descriptors,
        count,
        start: tlv_lo.wrapping_add(slide) as usize,
        size: tlv_hi.saturating_sub(tlv_lo) as usize,
    });

    let exports = image
        .exports()?
        .into_iter()
        .filter(|e| e.plain)
        .map(|e| (e.name, (header + e.offset as usize, e.weak)))
        .collect();
    let entry = image.entry_offset.map(|off| header + off as usize);
    let name = image.install_name.as_deref().unwrap_or(path).rsplit('/').next().unwrap_or(path).to_owned();
    let (lo, hi) = (lo.wrapping_add(slide) as usize, hi.wrapping_add(slide) as usize);
    drop(image);
    Ok(Mapped { name, path: path.to_owned(), data, segments, slide, lo, hi, header, entry, initializers, tlv, exports })
}

fn slot(image: &Image, slide: u64, segment: usize, offset: u64) -> Result<*mut u64> {
    let s = &image.segments[segment];
    if offset + 8 > s.vmsize {
        return Err(format!("fixup outside segment {}", s.name));
    }
    Ok((s.vmaddr.wrapping_add(slide) + offset) as *mut u64)
}

enum Target {
    Host(usize),
    Null,
    Poison(usize),
}

/// Loads `main` and `dylibs` and binds them to each other and to the shims.
/// Guest names served by another image's export under a different name.
const ALIASES: &[(&str, &str)] = &[
    ("___objc_personality_v0", "___gxx_personality_v0"),
    ("_objc_begin_catch", "___cxa_begin_catch"),
    ("_objc_end_catch", "___cxa_end_catch"),
];

/// `__DATA,__interpose` of the dylibs: (replacement, replacee) pointer pairs. The replacement is a
/// rebased pointer, already slid by `map`; the replacee is a bind, named by the bind at its slot.
/// Returns replaced symbol -> (replacement address, image that interposes).
fn interposes(images: &[Mapped]) -> Result<HashMap<String, (usize, usize)>> {
    let mut out = HashMap::new();
    for (i, m) in images.iter().enumerate().skip(1) {
        let image = Image::parse(&m.data)?;
        let Some(sec) = image.segments.iter().flat_map(|s| &s.sections).find(|s| s.name == "__interpose") else { continue };
        let binds = image.binds()?;
        let by_slot: HashMap<u64, &str> = binds.iter().map(|b| (image.segments[b.segment].vmaddr + b.offset, b.symbol.as_str())).collect();
        for entry in (0..sec.size / 16).map(|k| sec.addr + k * 16) {
            let replacement = unsafe { *(entry.wrapping_add(m.slide) as *const u64) } as usize;
            if let Some(symbol) = by_slot.get(&(entry + 8)) {
                out.insert(symbol.to_string(), (replacement, i));
            }
        }
    }
    Ok(out)
}

pub fn load(main: &str, dylibs: &[&str], lookup: Lookup, fallback: Lookup) -> Result<Loaded> {
    let mut images = vec![map(main)?];
    for d in dylibs {
        images.push(map(d)?);
    }

    let find_export = |name: &str, skip: usize| {
        let name = ALIASES.iter().find(|(guest, _)| *guest == name).map_or(name, |(_, real)| real);
        images.iter().enumerate().filter(|(i, _)| *i != skip).find_map(|(_, m)| m.exports.get(name).map(|e| e.0))
    };
    let interpose = interposes(&images)?;
    let resolve = |me: usize, library: &str, symbol: &str| -> Option<usize> {
        // dyld interposing: a dylib's __interpose pairs replace a symbol for every other image.
        if let Some(&(addr, owner)) = interpose.get(symbol)
            && owner != me
        {
            return Some(addr);
        }
        if let Some(dylib) = images.iter().find(|m| m.name == library) {
            return dylib.exports.get(symbol).map(|e| e.0).or_else(|| lookup(library, symbol));
        }
        let library = if library == "flat" { "libSystem.B.dylib" } else { library };
        lookup(library, symbol).or_else(|| find_export(symbol, me))
    };

    let mut poison = PoisonBuilder::default();
    let mut pending: Vec<(*mut u64, i64, usize)> = Vec::new();
    let (mut binds, mut nulled) = (0usize, 0usize);
    for (me, m) in images.iter().enumerate() {
        let image = Image::parse(&m.data)?;
        let mut resolved: HashMap<(Ordinal, &str), Target> = HashMap::new();
        let all = image.binds()?;
        for b in &all {
            let p = slot(&image, m.slide, b.segment, b.offset)?;
            if b.kind == BindKind::Weak {
                // One definition for all images: the first in load order, so the main executable's wins and its own
                // weak binds have nothing to rewrite.
                if me != 0
                    && let Some(&(addr, _)) = images.iter().find_map(|m| m.exports.get(&b.symbol))
                {
                    unsafe { p.write_unaligned((addr as u64).wrapping_add(b.addend as u64)) };
                    binds += 1;
                }
                continue;
            }
            let library = match b.ordinal {
                Ordinal::Dylib(_) | Ordinal::FlatLookup => image.library_name(b.ordinal),
                other => return Err(format!("{}: unsupported bind ordinal {other:?} for {}", m.name, b.symbol)),
            };
            let weak_dylib = matches!(b.ordinal, Ordinal::Dylib(n) if image.dylibs.get((n as usize).wrapping_sub(1)).is_some_and(|d| d.weak));
            let target = resolved.entry((b.ordinal, &b.symbol)).or_insert_with(|| match resolve(me, library, &b.symbol) {
                Some(addr) => Target::Host(addr),
                // A missing weak import is NULL, except framework constants (newer notification
                // names, keys) the fallback can supply: code checks @available, not the pointer.
                // Weak classes stay NULL (e.g. CAMetalLayer: Roblox picks GL when it is nil).
                None if b.weak_import || weak_dylib => match fallback(library, &b.symbol) {
                    Some(addr) if !b.symbol.starts_with("_OBJC_") => Target::Host(addr),
                    _ => Target::Null,
                },
                None => match fallback(library, &b.symbol) {
                    Some(addr) => Target::Host(addr),
                    None => Target::Poison(poison.slot(format!("{library} {}", b.symbol))),
                },
            });
            binds += 1;
            match *target {
                Target::Host(addr) => unsafe { p.write_unaligned((addr as u64).wrapping_add(b.addend as u64)) },
                Target::Null => {
                    nulled += 1;
                    unsafe { p.write_unaligned(0) }
                }
                Target::Poison(i) => pending.push((p, b.addend, i)),
            }
        }
    }
    let unresolved = poison.names().to_vec();
    let poison_base = poison.finish();
    for (p, addend, i) in pending {
        let addr = fault::slot_address(poison_base, i) as u64;
        unsafe { p.write_unaligned(addr.wrapping_add(addend as u64)) };
    }

    // Final protections. VM_PROT_* and PROT_* bits match (1 read, 2 write, 4 execute).
    for m in &images {
        let image = Image::parse(&m.data)?;
        for &i in &m.segments {
            let s = &image.segments[i];
            let prot = (s.initprot & 7) as i32;
            if unsafe { libc::mprotect(s.vmaddr.wrapping_add(m.slide) as *mut _, s.vmsize as usize, prot) } != 0 {
                return Err(os_error(&format!("protecting {}", s.name)));
            }
        }
    }

    images.iter_mut().for_each(|m| m.data = Vec::new()); // the files' copies: hundreds of MB, not needed again
    fault::set_guest(images[0].slide, images[0].lo, images[0].hi);
    Ok(Loaded { images, binds, nulled, unresolved })
}

/// dyld's ProgramVars, passed to every initializer.
#[repr(C)]
struct ProgramVars {
    mh: usize,
    argc: *const i32,
    argv: *const *const *const c_char,
    environ: *const *const *const c_char,
    progname: *const *const c_char,
}

fn c_vec(strings: &[CString]) -> Vec<*const c_char> {
    strings.iter().map(|s| s.as_ptr()).chain([std::ptr::null()]).collect()
}

/// Runs the dylibs' initializers, then the main executable's, then `main`, and exits.
pub fn run(loaded: &Loaded, args: &[String]) -> ! {
    let cstr = |s: &str| CString::new(s).expect("argument contains NUL");
    let argv_s: Vec<CString> = args.iter().map(|a| cstr(a)).collect();
    let env_s: Vec<CString> = std::env::vars().map(|(k, v)| cstr(&format!("{k}={v}"))).collect();
    let apple_s = [cstr(&format!("executable_path={}", args[0]))];
    let (argv, envp, apple) = (c_vec(&argv_s), c_vec(&env_s), c_vec(&apple_s));
    let progname_s = cstr(args[0].rsplit('/').next().unwrap_or(&args[0]));

    // Leaked: the guest keeps these pointers for the life of the process.
    let argc: &'static i32 = Box::leak(Box::new(args.len() as i32));
    let argv: &'static [*const c_char] = argv.leak();
    let envp: &'static [*const c_char] = envp.leak();
    let apple: &'static [*const c_char] = apple.leak();
    let argv_p: &'static *const *const c_char = Box::leak(Box::new(argv.as_ptr()));
    let envp_p: &'static *const *const c_char = Box::leak(Box::new(envp.as_ptr()));
    let progname: &'static *const c_char = Box::leak(Box::new(progname_s.into_raw() as *const c_char));
    std::mem::forget((argv_s, env_s, apple_s));
    crate::shims::posix::set_args(argc, argv_p);

    type Init = extern "C" fn(i32, *const *const c_char, *const *const c_char, *const *const c_char, *const ProgramVars);
    type Main = extern "C" fn(i32, *const *const c_char, *const *const c_char, *const *const c_char) -> i32;
    let main_image = &loaded.images[0];
    for m in loaded.images[1..].iter().chain([main_image]) {
        let vars = ProgramVars { mh: m.header, argc, argv: argv_p, environ: envp_p, progname };
        for &init in &m.initializers {
            let f: Init = unsafe { std::mem::transmute(init) };
            f(*argc, argv.as_ptr(), envp.as_ptr(), apple.as_ptr(), &vars);
        }
    }
    let main: Main = unsafe { std::mem::transmute(main_image.entry.expect("main executable has no LC_MAIN")) };
    std::process::exit(main(*argc, argv.as_ptr(), envp.as_ptr(), apple.as_ptr()))
}
