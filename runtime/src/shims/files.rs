//! File functions a desktop program needs and the player does not. Each must work or fail for real: a missing function
//! answers 0 in log mode, which reads as "done", and a file that was never written would be believed to be saved.

use super::fix_errno;
use super::posix::{self, Dirent, at_fd, check, fail};
use std::ffi::{CStr, CString, c_char, c_int, c_void};

/// Files are not cloned: the callers (Qt, libc++) copy the bytes then.
extern "C" fn no_clone(_from: *const c_char, _to: *const c_char, _flags: u32) -> c_int {
    fail(45) // ENOTSUP
}
/// Darwin: RENAME_SWAP 2, RENAME_EXCL 4. Linux: RENAME_NOREPLACE 1, RENAME_EXCHANGE 2.
extern "C" fn renameatx_np(from_dir: c_int, from: *const c_char, to_dir: c_int, to: *const c_char, flags: u32) -> c_int {
    let host = (if flags & 2 != 0 { libc::RENAME_EXCHANGE } else { 0 }) | if flags & 4 != 0 { libc::RENAME_NOREPLACE } else { 0 };
    check(unsafe { libc::renameat2(at_fd(from_dir), from, at_fd(to_dir), to, host) })
}
extern "C" fn renamex_np(from: *const c_char, to: *const c_char, flags: u32) -> c_int {
    renameatx_np(-2, from, -2, to, flags)
}
extern "C" fn renameat(from_dir: c_int, from: *const c_char, to_dir: c_int, to: *const c_char) -> c_int {
    renameatx_np(from_dir, from, to_dir, to, 0)
}
/// Darwin: MS_ASYNC 1, MS_INVALIDATE 2, MS_SYNC 0x10.
extern "C" fn msync(at: *mut c_void, len: usize, flags: c_int) -> c_int {
    check(unsafe { libc::msync(at, len, (flags & 3) | if flags & 0x10 != 0 { libc::MS_SYNC } else { 0 }) })
}

/// The name of an entry is as long as its struct here, so one struct size fits all.
extern "C" fn readdir_r(dir: *mut posix::Dir, entry: *mut Dirent, result: *mut *mut Dirent) -> c_int {
    unsafe {
        let next = posix::readdir(dir);
        *result = std::ptr::null_mut();
        if !next.is_null() {
            entry.write((*next).clone());
            *result = entry;
        }
    }
    0
}
type Compare = extern "C" fn(*const *const Dirent, *const *const Dirent) -> c_int;
/// The list and its entries are the caller's to free.
extern "C" fn scandir(path: *const c_char, out: *mut *mut *mut Dirent, keep: Option<extern "C" fn(*const Dirent) -> c_int>, compare: Option<Compare>) -> c_int {
    let dir = posix::opendir(path);
    if dir.is_null() {
        return -1;
    }
    let mut found = Vec::new();
    loop {
        let e = posix::readdir(dir);
        if e.is_null() {
            break;
        }
        if keep.is_none_or(|k| k(e) != 0) {
            unsafe {
                let copy = libc::malloc(size_of::<Dirent>()).cast::<Dirent>();
                copy.write((*e).clone());
                found.push(copy.cast_const());
            }
        }
    }
    posix::closedir(dir);
    if let Some(c) = compare {
        found.sort_by(|a, b| c(a, b).cmp(&0));
    }
    unsafe {
        let list = libc::malloc((found.len() * 8).max(8)).cast::<*mut Dirent>();
        found.iter().enumerate().for_each(|(i, e)| list.add(i).write(e.cast_mut()));
        *out = list;
    }
    found.len() as c_int
}
extern "C" fn alphasort(a: *const *const Dirent, b: *const *const Dirent) -> c_int {
    unsafe { libc::strcmp((**a).name.as_ptr().cast(), (**b).name.as_ptr().cast()) }
}

/// Darwin's _PC_* are Linux's plus one; _PC_CASE_SENSITIVE is 11.
extern "C" fn pathconf(path: *const c_char, name: c_int) -> libc::c_long {
    match name {
        1..=9 => unsafe { libc::pathconf(path, name - 1) },
        11 => 1,
        _ => fail(22) as libc::c_long,
    }
}
extern "C" fn fpathconf(fd: c_int, name: c_int) -> libc::c_long {
    match name {
        1..=9 => unsafe { libc::fpathconf(fd, name - 1) },
        11 => 1,
        _ => fail(22) as libc::c_long,
    }
}
/// _CS_DARWIN_USER_TEMP_DIR and _CS_DARWIN_USER_CACHE_DIR (65537, 65538): both the temporary folder here.
extern "C" fn confstr(name: c_int, out: *mut c_char, len: usize) -> usize {
    if !matches!(name, 65537 | 65538) {
        unsafe { *libc::__errno_location() = 22 };
        return 0;
    }
    let dir = format!("{}/", std::env::temp_dir().display().to_string().trim_end_matches('/'));
    let text = CString::new(dir).unwrap_or_default();
    let bytes = text.as_bytes_with_nul();
    if !out.is_null() && len > 0 {
        let n = bytes.len().min(len);
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr().cast(), out, n);
            *out.add(n - 1) = 0;
        }
    }
    bytes.len()
}

/// Darwin's sendfile: from `file` at `offset` to socket `to`; `*len` is how much (0: all of it) and then how much went.
extern "C" fn sendfile(file: c_int, to: c_int, offset: i64, len: *mut i64, headers: usize, _flags: c_int) -> c_int {
    if headers != 0 {
        return fail(45);
    }
    let want = unsafe { *len };
    let (mut at, mut sent) = (offset, 0);
    let result = loop {
        let left = if want == 0 { 1 << 30 } else { want - sent };
        if left == 0 {
            break 0;
        }
        match unsafe { libc::sendfile(to, file, &mut at, left as usize) } {
            0 => break 0,
            n if n > 0 => sent += n as i64,
            _ => break check(-1),
        }
    };
    unsafe { *len = sent };
    result
}

/// fsctl and the terminal functions: no such thing here, and the callers go on without.
extern "C" fn not_a_terminal() -> c_int {
    fail(25) // ENOTTY
}
/// System V memory and semaphores (Qt's QSharedMemory): ENOSYS.
extern "C" fn no_system_v() -> c_int {
    fail(78)
}
extern "C" fn reallocf(p: *mut c_void, size: usize) -> *mut c_void {
    unsafe {
        let new = libc::realloc(p, size);
        if new.is_null() && size != 0 {
            libc::free(p);
        }
        new
    }
}
extern "C" fn mb_cur_max() -> c_int {
    4
}
/// Darwin's file times and paths of a program say nothing about where it came from; only the scheduling of whole processes and
/// users exists on both systems.
extern "C" fn getpriority(which: c_int, who: u32) -> c_int {
    if which > 2 { 0 } else { check(unsafe { libc::getpriority(which as _, who) }) }
}
extern "C" fn setpriority(which: c_int, who: u32, value: c_int) -> c_int {
    if which > 2 { 0 } else { check(unsafe { libc::setpriority(which as _, who, value) }) }
}
/// The program's name of a process: what QLockFile keeps in a lock to tell a live owner from a reused number.
extern "C" fn proc_name(pid: c_int, out: *mut c_char, len: u32) -> c_int {
    let Ok(name) = std::fs::read(format!("/proc/{pid}/comm")) else {
        fail(3);
        return 0;
    };
    let n = name.trim_ascii_end().len().min((len as usize).saturating_sub(1));
    unsafe {
        std::ptr::copy_nonoverlapping(name.as_ptr().cast(), out, n);
        *out.add(n) = 0;
    }
    n as c_int
}
extern "C" fn getpwnam_r(name: *const c_char, out: *mut posix::Passwd, _buf: usize, _len: usize, result: *mut *mut posix::Passwd) -> c_int {
    unsafe {
        let host = libc::getpwnam(name);
        *result = std::ptr::null_mut();
        if !host.is_null() {
            out.write(posix::passwd_for((*host).pw_uid));
            *result = out;
        }
    }
    0
}
/// Shell commands. `open` is the Mac's way to have the desktop open something.
extern "C" fn system(command: *const c_char) -> c_int {
    if command.is_null() {
        return 1;
    }
    let text = unsafe { CStr::from_ptr(command) };
    let opened = text.to_bytes().strip_prefix(b"open ").and_then(|rest| CString::new([b"xdg-open ", rest].concat()).ok());
    let r = unsafe { libc::system(opened.as_deref().unwrap_or(text).as_ptr()) };
    if r == -1 {
        fix_errno();
    }
    r
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}
pub fn symbols() -> Vec<(&'static str, usize)> {
    table! {
        "_clonefile" => no_clone, "_renameatx_np" => renameatx_np, "_renamex_np" => renamex_np, "_renameat" => renameat, "_msync" => msync,
        "_readdir_r" => readdir_r, "_scandir" => scandir, "_alphasort" => alphasort, "_pathconf" => pathconf, "_fpathconf" => fpathconf,
        "_confstr" => confstr, "_sendfile" => sendfile, "_reallocf" => reallocf, "____mb_cur_max" => mb_cur_max, "___mb_cur_max" => mb_cur_max,
        "_fsctl" => not_a_terminal, "_tcgetattr" => not_a_terminal, "_tcsetattr" => not_a_terminal, "_gethostuuid" => no_system_v,
        "_semget" => no_system_v, "_semctl" => no_system_v, "_semop" => no_system_v, "_shmget" => no_system_v, "_shmat" => no_system_v,
        "_shmctl" => no_system_v, "_shmdt" => no_system_v, "_ftok" => no_system_v,
        "_getpriority" => getpriority, "_setpriority" => setpriority, "_proc_name" => proc_name, "_getpwnam_r" => getpwnam_r, "_system" => system,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The renames that protect a file from being overwritten or lost.
    #[test]
    fn exclusive_rename_and_listing() {
        let dir = std::env::temp_dir().join(format!("starlight-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = |n: &str| CString::new(dir.join(n).display().to_string()).unwrap();
        std::fs::write(dir.join("a"), "new").unwrap();
        std::fs::write(dir.join("b"), "old").unwrap();
        assert_eq!(renamex_np(path("a").as_ptr(), path("b").as_ptr(), 4), -1, "RENAME_EXCL");
        assert_eq!(std::fs::read_to_string(dir.join("b")).unwrap(), "old");
        assert_eq!(renamex_np(path("a").as_ptr(), path("b").as_ptr(), 2), 0, "RENAME_SWAP");
        assert_eq!(std::fs::read_to_string(dir.join("b")).unwrap(), "new");
        let mut list = std::ptr::null_mut();
        assert_eq!(scandir(path("").as_ptr(), &mut list, None, Some(alphasort)), 4);
        let name = |i: usize| unsafe { CStr::from_ptr((**list.add(i)).name.as_ptr().cast()) }.to_str().unwrap().to_owned();
        assert_eq!([name(0), name(1), name(2), name(3)], [".", "..", "a", "b"]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
