//! Starting other programs, for Studio (the player starts none: its crash reporter gets a made-up child, see `posix::fork`).
//! A Mach-O program goes back through this runtime, a host program (a shell, Python) runs as it is, and the Mac's `open`
//! becomes `xdg-open`.

use super::fix_errno;
use super::posix::check;
use std::ffi::{CStr, CString, c_char, c_int};
use std::io::Read;

struct Program {
    path: CString,
    args: Vec<CString>,
    env: Vec<CString>,
}
type Strings = *const *const c_char;

fn list(mut p: Strings) -> Vec<CString> {
    let mut out = Vec::new();
    unsafe {
        while !p.is_null() && !(*p).is_null() {
            out.push(CStr::from_ptr(*p).to_owned());
            p = p.add(1);
        }
    }
    out
}
fn pointers(v: &[CString]) -> Vec<*const c_char> {
    v.iter().map(|s| s.as_ptr()).chain([std::ptr::null()]).collect()
}
fn environment() -> Vec<CString> {
    unsafe extern "C" {
        static environ: Strings;
    }
    list(unsafe { environ })
}
fn is_mach_o(path: &CStr) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let mut magic = [0u8; 4];
    std::fs::File::open(std::ffi::OsStr::from_bytes(path.to_bytes())).and_then(|mut f| f.read_exact(&mut magic)).is_ok()
        && matches!(magic, [0xCF, 0xFA, 0xED, 0xFE] | [0xCA, 0xFE, 0xBA, 0xBE])
}

/// What to run when the guest asks for `path` with `args` (its own name first).
fn prepare(path: &CStr, args: Vec<CString>, mut env: Vec<CString>) -> Program {
    // The launcher's socket and the login's key are for this process only.
    env.retain(|e| !e.to_bytes().starts_with(b"STARLIGHT_CONTROL=") && !e.to_bytes().starts_with(b"STARLIGHT_LOGIN_KEY_FD="));
    if is_mach_o(path) {
        // A caller's own environment lacks what the runtime needs to find its folders.
        for ours in environment() {
            let name = ours.to_bytes().split_inclusive(|&c| c == b'=').next().unwrap_or_default().to_owned();
            if name.starts_with(b"STARLIGHT_") && name != b"STARLIGHT_CONTROL=" && name != b"STARLIGHT_LOGIN_KEY_FD=" && !env.iter().any(|e| e.to_bytes().starts_with(&name)) {
                env.push(ours);
            }
        }
        env.push(c"STARLIGHT_DESKTOP=1".to_owned()); // Studio's small helpers do not look like desktop programs by themselves
        let args = [c"starlight-rt".to_owned(), path.to_owned()].into_iter().chain(args.into_iter().skip(1)).collect();
        return Program { path: c"/proc/self/exe".to_owned(), args, env };
    }
    if matches!(path.to_bytes(), b"/usr/bin/open" | b"open") {
        let mut what = args.last().cloned().unwrap_or_default();
        if args.iter().any(|a| a.as_bytes() == b"-R") {
            // "Show in Finder": the folder, not the file.
            let bytes = what.as_bytes();
            let end = bytes.iter().rposition(|&b| b == b'/').unwrap_or(0).max(1);
            what = CString::new(&bytes[..end.min(bytes.len())]).unwrap();
        }
        return Program { path: c"xdg-open".to_owned(), args: vec![c"xdg-open".to_owned(), what], env };
    }
    Program { path: path.to_owned(), args, env }
}

/// Becomes the other program; comes back only if that failed.
fn exec(path: *const c_char, args: Strings, env: Vec<CString>) -> c_int {
    let p = prepare(unsafe { CStr::from_ptr(path) }, list(args), env);
    let (args, env) = (pointers(&p.args), pointers(&p.env));
    check(unsafe { libc::execvpe(p.path.as_ptr(), args.as_ptr(), env.as_ptr()) })
}
extern "C" fn execv(path: *const c_char, args: Strings) -> c_int {
    exec(path, args, environment())
}
extern "C" fn execve(path: *const c_char, args: Strings, env: Strings) -> c_int {
    exec(path, args, list(env))
}

// ---- posix_spawn: Darwin's attributes and file actions are pointers to something of ours ------

#[derive(Default)]
struct Attributes {
    flags: c_int,
    group: c_int,
    defaults: u32,
    mask: u32,
}
enum Action {
    Dup(c_int, c_int),
    Close(c_int),
    Open(c_int, CString, c_int, libc::mode_t),
    Folder(CString),
}
extern "C" fn attributes_init(a: *mut *mut Attributes) -> c_int {
    unsafe { *a = Box::into_raw(Box::default()) };
    0
}
extern "C" fn attributes_destroy(a: *mut *mut Attributes) -> c_int {
    unsafe {
        if !(*a).is_null() {
            drop(Box::from_raw(*a));
            *a = std::ptr::null_mut();
        }
    }
    0
}
extern "C" fn set_flags(a: *mut *mut Attributes, flags: i16) -> c_int {
    unsafe { (**a).flags = flags as c_int };
    0
}
extern "C" fn set_group(a: *mut *mut Attributes, group: c_int) -> c_int {
    unsafe { (**a).group = group };
    0
}
extern "C" fn set_defaults(a: *mut *mut Attributes, set: *const u32) -> c_int {
    unsafe { (**a).defaults = *set };
    0
}
extern "C" fn set_mask(a: *mut *mut Attributes, set: *const u32) -> c_int {
    unsafe { (**a).mask = *set };
    0
}
type Actions = *mut *mut Vec<Action>;
extern "C" fn actions_init(a: Actions) -> c_int {
    unsafe { *a = Box::into_raw(Box::default()) };
    0
}
extern "C" fn actions_destroy(a: Actions) -> c_int {
    unsafe {
        if !(*a).is_null() {
            drop(Box::from_raw(*a));
            *a = std::ptr::null_mut();
        }
    }
    0
}
fn add(a: Actions, action: Action) -> c_int {
    unsafe { (**a).push(action) };
    0
}
extern "C" fn add_dup(a: Actions, from: c_int, to: c_int) -> c_int {
    add(a, Action::Dup(from, to))
}
extern "C" fn add_inherit(a: Actions, fd: c_int) -> c_int {
    add(a, Action::Dup(fd, fd))
}
extern "C" fn add_close(a: Actions, fd: c_int) -> c_int {
    add(a, Action::Close(fd))
}
extern "C" fn add_open(a: Actions, fd: c_int, path: *const c_char, flags: c_int, mode: libc::mode_t) -> c_int {
    add(a, Action::Open(fd, unsafe { CStr::from_ptr(path) }.to_owned(), super::posix::open_flags(flags), mode))
}
extern "C" fn add_folder(a: Actions, path: *const c_char) -> c_int {
    add(a, Action::Folder(unsafe { CStr::from_ptr(path) }.to_owned()))
}
/// A Darwin signal set (32 bits, signal n in bit n - 1) as the host's.
pub fn host_signals(set: u32) -> libc::sigset_t {
    unsafe {
        let mut out = std::mem::zeroed();
        libc::sigemptyset(&mut out);
        (1..32).filter(|n| set & 1 << (n - 1) != 0).for_each(|n| {
            libc::sigaddset(&mut out, super::signal::to_linux_signal(n));
        });
        out
    }
}

extern "C" fn posix_spawn(pid: *mut c_int, path: *const c_char, actions: Actions, attributes: *const *const Attributes, args: Strings, env: Strings) -> c_int {
    if !crate::appkit::desktop() {
        return 2; // ENOENT
    }
    let env = if env.is_null() { environment() } else { list(env) };
    let p = prepare(unsafe { CStr::from_ptr(path) }, list(args), env);
    let (args, env) = (pointers(&p.args), pointers(&p.env));
    unsafe extern "C" {
        fn posix_spawn_file_actions_addclosefrom_np(a: *mut libc::posix_spawn_file_actions_t, from: c_int) -> c_int;
        fn posix_spawn_file_actions_addchdir_np(a: *mut libc::posix_spawn_file_actions_t, path: *const c_char) -> c_int;
    }
    unsafe {
        let (mut fa, mut at) = (std::mem::zeroed(), std::mem::zeroed());
        libc::posix_spawn_file_actions_init(&mut fa);
        libc::posix_spawnattr_init(&mut at);
        let mut highest = 2;
        for a in if actions.is_null() { &[][..] } else { &**actions } {
            match a {
                Action::Dup(from, to) => {
                    highest = highest.max(*to);
                    libc::posix_spawn_file_actions_adddup2(&mut fa, *from, *to)
                }
                Action::Close(fd) => libc::posix_spawn_file_actions_addclose(&mut fa, *fd),
                Action::Open(fd, path, flags, mode) => {
                    highest = highest.max(*fd);
                    libc::posix_spawn_file_actions_addopen(&mut fa, *fd, path.as_ptr(), *flags, *mode)
                }
                Action::Folder(path) => posix_spawn_file_actions_addchdir_np(&mut fa, path.as_ptr()),
            };
        }
        if let Some(a) = attributes.as_ref().and_then(|a| a.as_ref()) {
            // RESETIDS 1, SETPGROUP 2, SETSIGDEF 4 and SETSIGMASK 8 are alike; SETSID is 0x400 there.
            let flags = (a.flags & 0xF) | if a.flags & 0x400 != 0 { libc::POSIX_SPAWN_SETSID as c_int } else { 0 };
            libc::posix_spawnattr_setflags(&mut at, flags as i16);
            libc::posix_spawnattr_setpgroup(&mut at, a.group);
            libc::posix_spawnattr_setsigdefault(&mut at, &host_signals(a.defaults));
            libc::posix_spawnattr_setsigmask(&mut at, &host_signals(a.mask));
            if a.flags & 0x4000 != 0 {
                // POSIX_SPAWN_CLOEXEC_DEFAULT: the child gets only the files that were named.
                posix_spawn_file_actions_addclosefrom_np(&mut fa, highest + 1);
            }
        }
        let mut child = 0;
        let r = libc::posix_spawnp(&mut child, p.path.as_ptr(), &fa, &at, args.as_ptr().cast(), env.as_ptr().cast());
        libc::posix_spawn_file_actions_destroy(&mut fa);
        libc::posix_spawnattr_destroy(&mut at);
        if r == 0 && !pid.is_null() {
            *pid = child;
        }
        super::to_mac(r)
    }
}

/// Darwin's struct rusage has 32-bit microseconds (the padding makes the times equal) and counts memory in bytes.
extern "C" fn wait4(pid: c_int, status: *mut c_int, options: c_int, usage: *mut libc::rusage) -> c_int {
    let r = check(unsafe { libc::wait4(pid, status, options, usage) });
    if r > 0 && !usage.is_null() {
        unsafe { (*usage).ru_maxrss *= 1024 };
    }
    r
}
/// Darwin's options: WEXITED 4, WSTOPPED 8, WCONTINUED 0x10, WNOWAIT 0x20; its siginfo_t begins with number, errno, code, process, user and status.
extern "C" fn waitid(kind: c_int, id: libc::id_t, out: *mut [c_int; 26], options: c_int) -> c_int {
    let map = [(1, libc::WNOHANG), (4, libc::WEXITED), (8, libc::WSTOPPED), (0x10, libc::WCONTINUED), (0x20, libc::WNOWAIT)];
    let options = map.iter().filter(|(mac, _)| options & mac != 0).fold(0, |o, m| o | m.1);
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let r = check(libc::waitid(kind as _, id, &mut info, options));
        if r == 0 && !out.is_null() {
            let mut mac = [0; 26];
            if info.si_pid() != 0 {
                (mac[0], mac[2], mac[3], mac[4], mac[5]) = (20, info.si_code, info.si_pid(), info.si_uid() as c_int, info.si_status());
            }
            out.write(mac);
        }
        r
    }
}
/// sigprocmask/pthread_sigmask: SIG_BLOCK, SIG_UNBLOCK and SIG_SETMASK are 1, 2 and 3 there. Only a child on its way to exec
/// asks for it here, to clear what it inherited.
extern "C" fn sigprocmask(how: c_int, set: *const u32, old: *mut u32) -> c_int {
    unsafe {
        if !old.is_null() {
            *old = 0;
        }
        if set.is_null() { 0 } else { check(libc::sigprocmask(how - 1, &host_signals(*set), std::ptr::null_mut())) }
    }
}
extern "C" fn raise(signal: c_int) -> c_int {
    let r = unsafe { libc::raise(super::signal::to_linux_signal(signal)) };
    if r != 0 {
        fix_errno();
    }
    r
}

/// Starts `path` with `args` (without its own name) for NSTask; the number of the process.
pub fn start(path: &str, args: &[String]) -> Result<c_int, String> {
    let c = |s: &str| CString::new(s).map_err(|e| e.to_string());
    if !std::path::Path::new(path).is_file() {
        return Err("no such program".into());
    }
    let path = c(path)?;
    let args: Vec<CString> = std::iter::once(Ok(path.clone())).chain(args.iter().map(|a| c(a))).collect::<Result<_, _>>()?;
    let mut pid = 0;
    match posix_spawn(&mut pid, path.as_ptr(), std::ptr::null_mut(), std::ptr::null(), pointers(&args).as_ptr(), std::ptr::null()) {
        0 => Ok(pid),
        e => Err(std::io::Error::from_raw_os_error(super::to_linux(e)).to_string()),
    }
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}
pub fn symbols() -> Vec<(&'static str, usize)> {
    table! {
        "_execv" => execv, "_execvp" => execv, "_execve" => execve, "_wait4" => wait4, "_waitid" => waitid, "_sigprocmask" => sigprocmask, "_raise" => raise,
        "_posix_spawn" => posix_spawn, "_posix_spawnp" => posix_spawn,
        "_posix_spawnattr_init" => attributes_init, "_posix_spawnattr_destroy" => attributes_destroy, "_posix_spawnattr_setflags" => set_flags,
        "_posix_spawnattr_setpgroup" => set_group, "_posix_spawnattr_setsigdefault" => set_defaults, "_posix_spawnattr_setsigmask" => set_mask,
        "_posix_spawn_file_actions_init" => actions_init, "_posix_spawn_file_actions_destroy" => actions_destroy,
        "_posix_spawn_file_actions_adddup2" => add_dup, "_posix_spawn_file_actions_addinherit_np" => add_inherit,
        "_posix_spawn_file_actions_addclose" => add_close, "_posix_spawn_file_actions_addopen" => add_open,
        "_posix_spawn_file_actions_addchdir_np" => add_folder,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_programs_go_through_the_runtime() {
        let dir = std::env::temp_dir().join(format!("starlight-process-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("mac"), [0xCF, 0xFA, 0xED, 0xFE, 0, 0]).unwrap();
        let mac = CString::new(dir.join("mac").display().to_string()).unwrap();
        let env = vec![c"STARLIGHT_CONTROL=/s".to_owned(), c"A=b".to_owned()];
        let p = prepare(&mac, vec![mac.clone(), c"-x".to_owned()], env.clone());
        assert_eq!(p.path.as_c_str(), c"/proc/self/exe");
        assert_eq!(p.args[1..], [mac.clone(), c"-x".to_owned()]);
        assert!(!p.env.contains(&env[0]) && p.env.contains(&env[1]));
        let p = prepare(c"/bin/sh", vec![c"sh".to_owned()], vec![]);
        assert_eq!((p.path.as_c_str(), p.args.len()), (c"/bin/sh", 1));
        let p = prepare(c"/usr/bin/open", vec![c"open".to_owned(), c"-R".to_owned(), c"/x/y.rbxl".to_owned()], vec![]);
        assert_eq!(p.args, [c"xdg-open".to_owned(), c"/x".to_owned()]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
