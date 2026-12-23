//! starlight-rt: Mach-O runtime for the macOS Roblox player. See docs/DESIGN.md.
//!
//!   starlight-rt --imports [-v] <mach-o>     imports per library (-v: every symbol)
//!   starlight-rt --load <mach-o>             map and bind, report, exit
//!   starlight-rt <mach-o> [--url URL] ...    run

/// Variadic entry with `$fixed` named integer arguments: spills the argument registers into a
/// SysV register save area, builds a va_list over it and the caller's stack arguments, and
/// calls `$target(named args.., va_list*)`.
macro_rules! variadic {
    ($name:ident, $fixed:literal, $va_reg:literal, $target:ident) => {
        #[unsafe(naked)]
        extern "C" fn $name() {
            std::arch::naked_asm!(
                "push rbp",
                "mov rbp, rsp",
                "sub rsp, 208",
                // Register save area at rsp+32: 6 GP registers, then xmm0-7.
                "mov [rsp + 32], rdi", "mov [rsp + 40], rsi", "mov [rsp + 48], rdx",
                "mov [rsp + 56], rcx", "mov [rsp + 64], r8", "mov [rsp + 72], r9",
                "movaps [rsp + 80], xmm0", "movaps [rsp + 96], xmm1", "movaps [rsp + 112], xmm2",
                "movaps [rsp + 128], xmm3", "movaps [rsp + 144], xmm4", "movaps [rsp + 160], xmm5",
                "movaps [rsp + 176], xmm6", "movaps [rsp + 192], xmm7",
                // va_list at rsp: gp_offset, fp_offset, overflow_arg_area, reg_save_area.
                concat!("mov dword ptr [rsp], ", $fixed, " * 8"),
                "mov dword ptr [rsp + 4], 48",
                "lea rax, [rbp + 16]",
                "mov [rsp + 8], rax",
                "lea rax, [rsp + 32]",
                "mov [rsp + 16], rax",
                concat!("mov ", $va_reg, ", rsp"),
                "call {target}",
                "leave",
                "ret",
                target = sym $target,
            )
        }
    };
}


mod appkit;
mod fault;
mod loader;
mod objc;
mod overlay;
mod shims;
#[path = "../../launcher/src/socks.rs"]
mod socks;
#[path = "../../launcher/src/vault.rs"]
#[allow(dead_code)] // passwords are the launcher's business; the runtime gets the key
mod vault;
#[allow(dead_code)] // some parsed fields are not consumed yet
mod macho;
mod metal;
mod pe;

use std::collections::BTreeMap;
use std::process::ExitCode;

fn imports(path: &str, verbose: bool) -> macho::Result<()> {
    let data = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let image = macho::Image::parse(&data)?;
    let segments: Vec<&str> = image.segments.iter().map(|s| s.name.as_str()).collect();
    println!("segments: {}", segments.join(" "));
    println!("rebases:  {}", image.rebases()?.len());

    let binds = image.binds()?;
    let mut by_lib: BTreeMap<&str, BTreeMap<&str, bool>> = BTreeMap::new();
    for b in &binds {
        let weak = by_lib.entry(image.library_name(b.ordinal)).or_default().entry(&b.symbol).or_insert(true);
        *weak &= b.weak_import;
    }
    let unique: usize = by_lib.values().map(BTreeMap::len).sum();
    println!("binds:    {} ({unique} unique symbols)\n", binds.len());

    let mut libs: Vec<_> = by_lib.iter().collect();
    libs.sort_by_key(|(_, syms)| std::cmp::Reverse(syms.len()));
    for (lib, syms) in libs {
        println!("{:>5}  {lib}", syms.len());
        if verbose {
            for (sym, weak) in syms {
                println!("         {sym}{}", if *weak { "  (weak)" } else { "" });
            }
        }
    }
    Ok(())
}

/// Every bind as "address symbol", for mapping a GOT slot (or a stub's target) to its import.
fn binds(path: &str) -> macho::Result<()> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let image = macho::Image::parse(&data)?;
    for b in image.binds()? {
        println!("{:#x} {}", image.segments[b.segment].vmaddr + b.offset, b.symbol);
    }
    Ok(())
}

/// Dylibs the app ships itself (`@rpath/…` or `@executable_path/…`, e.g. libmimalloc in 0.750),
/// found beside the executable or in ../Frameworks. They load as guest images like the main one.
fn bundled_dylibs(main: &str) -> macho::Result<Vec<String>> {
    let data = std::fs::read(main).map_err(|e| format!("{main}: {e}"))?;
    let image = macho::Image::parse(&data)?;
    let dir = std::path::Path::new(main).parent().unwrap_or(std::path::Path::new("."));
    let mut out = Vec::new();
    for d in &image.dylibs {
        let Some(rest) = d.path.strip_prefix("@rpath/").or_else(|| d.path.strip_prefix("@executable_path/")) else { continue };
        let name = rest.rsplit('/').next().unwrap_or(rest);
        let found = [dir.join(rest), dir.join(name), dir.join("../Frameworks").join(rest)].into_iter().find(|p| p.is_file());
        match found {
            Some(p) => out.push(p.display().to_string()),
            None if d.weak => {}
            None => return Err(format!("{main} needs {} and it is not in the app bundle", d.path)),
        }
    }
    Ok(out)
}

/// Our Darwin dylibs (sdk/build.sh): $STARLIGHT_DYLIBS, else ../darwin/lib beside this binary.
fn dylibs() -> Vec<String> {
    let dir = std::env::var_os("STARLIGHT_DYLIBS").map(std::path::PathBuf::from).unwrap_or_else(|| {
        let exe = std::env::current_exe().unwrap_or_default();
        exe.parent().and_then(|p| p.parent()).unwrap_or(std::path::Path::new(".")).join("darwin/lib")
    });
    ["libc++.1.dylib"].iter().map(|n| dir.join(n).display().to_string()).collect()
}

fn load(path: &str) -> macho::Result<loader::Loaded> {
    fault::install();
    shims::set_executable_path(path);
    loader::reserve_low_4g();
    let mut dylibs = dylibs();
    dylibs.extend(bundled_dylibs(path)?);
    let refs: Vec<&str> = dylibs.iter().map(String::as_str).collect();
    let loaded = loader::load(path, &refs, &shims::lookup, &shims::fallback)?;
    for m in &loaded.images {
        shims::mach::add_image(m.header, m.slide, (m.lo, m.hi), &m.path, m.export_map());
        if let Some(tlv) = m.tlv {
            shims::pthread::init_tlv(tlv);
        }
        objc::register_image(m.header, m.slide as usize, m.lo, m.hi);
    }
    shims::pthread::init_main_thread();
    Ok(loaded)
}

fn report(path: &str) -> macho::Result<()> {
    if cfg!(feature = "dev") && std::env::var_os("STARLIGHT_TEST_SLIDE").is_some() {
        // Occupy the link address so the image slides and the rebase pass runs.
        unsafe { libc::mmap(0x1_0000_0000 as *mut _, 4096, libc::PROT_NONE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE, -1, 0) };
    }
    let start = std::time::Instant::now();
    let l = load(path)?;
    let elapsed = start.elapsed();
    println!("loaded in {elapsed:.2?}: {} binds ({} null, {} unresolved symbols)", l.binds, l.nulled, l.unresolved.len());
    for m in &l.images {
        let guest = |addr: usize| addr as u64 - m.slide;
        println!("  {:<16} {:#x}..{:#x} slide {:#x}, {} initializers", m.name, m.lo, m.hi, m.slide, m.initializers.len());
        if let Some(entry) = m.entry {
            println!("  {:<16} entry {:#x}, first initializer {:#x}", "", guest(entry), m.initializers.first().map_or(0, |&a| guest(a)));
        }
    }
    // Self-check: the main entry point's bytes in memory must equal the file's.
    let main = &l.images[0];
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let entry = main.entry.ok_or("no entry point")?;
    let off = entry - main.header;
    let mem = unsafe { std::slice::from_raw_parts(entry as *const u8, 16) };
    if data.get(off..off + 16) != Some(mem) {
        return Err("entry bytes differ from the file".into());
    }
    if cfg!(feature = "dev") && std::env::var_os("STARLIGHT_LIST_UNRESOLVED").is_some() {
        l.unresolved.iter().for_each(|u| println!("    {u}"));
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        // Analysis and self-test modes: development builds only.
        ["--imports", path] if cfg!(feature = "dev") => imports(path, false),
        ["--imports", "-v", path] if cfg!(feature = "dev") => imports(path, true),
        ["--binds", path] if cfg!(feature = "dev") => binds(path),
        ["--load", path] if cfg!(feature = "dev") => report(path),
        ["--webview", url] if cfg!(feature = "dev") => appkit::webview::selftest(url),
        ["--framegen", out, ref picture @ ..] if cfg!(feature = "dev") => {
            fault::install();
            let r = metal::framegen::selftest(out, picture.first().copied());
            if let Err(e) = &r {
                eprintln!("starlight-rt: {e}");
            }
            unsafe { libc::_exit(r.is_err() as i32) } // as below
        }
        [upscaler @ ("--xess" | "--fsr3" | "--dlss"), out] if cfg!(feature = "dev") => {
            fault::install();
            let r = match upscaler {
                "--xess" => metal::xess::selftest(out),
                "--dlss" => metal::dlss::selftest(out),
                _ => metal::fsr3::selftest(out),
            };
            if let Err(e) = &r {
                eprintln!("starlight-rt: {e}");
            }
            // No exit handlers: NVIDIA's driver crashes in its background compiler when a process ends this soon.
            unsafe { libc::_exit(r.is_err() as i32) }
        }
        ["--effects", out, ref rest @ ..] if cfg!(feature = "dev") => {
            fault::install();
            let r = metal::effects::selftest(out, rest.first().copied(), rest.get(1).copied());
            if let Err(e) = &r {
                eprintln!("starlight-rt: {e}");
            }
            unsafe { libc::_exit(r.is_err() as i32) } // as above
        }
        ["--motion"] if cfg!(feature = "dev") => {
            fault::install();
            let r = metal::motion::selftest();
            if let Err(e) = &r {
                eprintln!("starlight-rt: {e}");
            }
            unsafe { libc::_exit(r.is_err() as i32) } // as above
        }
        ["--gpus"] => metal::gpu::list(),
        ["--audio-devices"] => {
            shims::audio::list_devices();
            Ok(())
        }
        [path, ..] if !path.starts_with('-') => {
            // --url arrives as a kAEGetURL Apple event once the app finishes launching.
            let mut guest_args = vec![path.to_owned()];
            let mut rest = args[1..].iter();
            while let Some(a) = rest.next() {
                if a == "--url" {
                    *appkit::PENDING_URL.lock().unwrap() = rest.next().cloned();
                } else {
                    guest_args.push(a.clone());
                }
            }
            objc::web::take_login_key();
            overlay::start_control();
            load(path).map(|l| loader::run(&l, &guest_args))
        }
        _ if cfg!(feature = "dev") => Err("usage: starlight-rt --imports [-v] <mach-o> | --binds <mach-o> | --load <mach-o> | --webview <url> | --audio-devices | <mach-o> [--url URL]".into()),
        _ => Err("usage: starlight-rt --audio-devices | <mach-o> [--url URL]".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("starlight-rt: {e}");
            ExitCode::FAILURE
        }
    }
}
