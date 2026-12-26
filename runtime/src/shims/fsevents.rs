//! FSEvents (Studio watches folders of plugins and synced files) on inotify: one thread per started stream, one watch per
//! folder below the given ones, events handed to the stream's dispatch queue in batches.

use crate::objc::Id;
use crate::objc::foundation::{nsstring, string};
use std::collections::HashMap;
use std::ffi::{CString, c_char, c_int};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};

type Callback = extern "C" fn(stream: usize, info: usize, count: usize, paths: usize, flags: *const u32, ids: *const u64);

struct Stream {
    callback: Callback,
    info: usize,
    paths: Vec<PathBuf>,
    latency: f64,
    flags: u32,
    queue: AtomicUsize,
    stopped: AtomicBool,
    /// An eventfd that wakes the thread to stop it.
    wake: c_int,
}
impl Drop for Stream {
    fn drop(&mut self) {
        unsafe { libc::close(self.wake) };
    }
}
const USE_CF_TYPES: u32 = 1;
const FILE_EVENTS: u32 = 0x10;
const CREATED: u32 = 0x100;
const REMOVED: u32 = 0x200;
const CHANGED_META: u32 = 0x400;
const RENAMED: u32 = 0x800;
const MODIFIED: u32 = 0x1000;
const IS_FILE: u32 = 0x1_0000;
const IS_DIR: u32 = 0x2_0000;
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// What the guest holds is a boxed `Arc`: one reference of its own.
type Handle = *mut Arc<Stream>;

extern "C" fn create(_alloc: usize, callback: Callback, context: *const [usize; 5], paths: Id, _since: u64, latency: f64, flags: u32) -> Handle {
    let paths = crate::objc::collections::items(paths).iter().map(|p| PathBuf::from(string(*p))).collect();
    let wake = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) };
    let info = if context.is_null() { 0 } else { unsafe { (*context)[1] } };
    Box::into_raw(Box::new(Arc::new(Stream { callback, info, paths, latency, flags, queue: AtomicUsize::new(0), stopped: AtomicBool::new(false), wake })))
}
extern "C" fn set_queue(s: Handle, queue: usize) {
    let s: &Stream = unsafe { &*s };
    s.queue.store(queue, Release);
}
extern "C" fn start(s: Handle) -> bool {
    let (stream, handle) = (unsafe { (*s).clone() }, s as usize);
    std::thread::Builder::new().name("fsevents".into()).spawn(move || watch(stream, handle)).is_ok()
}
extern "C" fn stop(s: Handle) {
    let s: &Stream = unsafe { &*s };
    s.stopped.store(true, Release);
    unsafe { libc::eventfd_write(s.wake, 1) };
}
extern "C" fn release(s: Handle) {
    stop(s);
    drop(unsafe { Box::from_raw(s) });
}
extern "C" fn nothing() {}
extern "C" fn current_id() -> u64 {
    NEXT_ID.load(Relaxed)
}

struct Watches {
    fd: c_int,
    dirs: HashMap<c_int, PathBuf>,
}
impl Watches {
    /// Watches `dir` and every folder below it (links are not followed).
    fn add(&mut self, dir: &Path) {
        let mask = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE | libc::IN_ATTRIB | libc::IN_ONLYDIR;
        let Ok(path) = CString::new(dir.as_os_str().as_bytes()) else { return };
        let wd = unsafe { libc::inotify_add_watch(self.fd, path.as_ptr(), mask) };
        if wd < 0 {
            return;
        }
        self.dirs.insert(wd, dir.to_owned());
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
            self.add(&e.path());
        }
    }
    /// What came in, as paths and flags.
    fn read(&mut self, out: &mut Vec<(PathBuf, u32)>) {
        #[repr(align(8))]
        struct Buffer([u8; 16384]);
        let mut buf = Buffer([0; 16384]);
        loop {
            let n = unsafe { libc::read(self.fd, buf.0.as_mut_ptr().cast(), buf.0.len()) };
            if n <= 0 {
                return;
            }
            let mut at = 0;
            while at < n as usize {
                let e = unsafe { &*buf.0.as_ptr().add(at).cast::<libc::inotify_event>() };
                let name = &buf.0[at + 16..at + 16 + e.len as usize];
                at += 16 + e.len as usize;
                if e.mask & libc::IN_IGNORED != 0 {
                    self.dirs.remove(&e.wd);
                    continue;
                }
                let Some(dir) = self.dirs.get(&e.wd) else { continue };
                let path = dir.join(std::ffi::OsStr::from_bytes(name.split(|&c| c == 0).next().unwrap_or_default()));
                let is_dir = e.mask & libc::IN_ISDIR != 0;
                let what = [
                    (libc::IN_CREATE, CREATED),
                    (libc::IN_DELETE, REMOVED),
                    (libc::IN_MOVED_FROM | libc::IN_MOVED_TO, RENAMED),
                    (libc::IN_CLOSE_WRITE, MODIFIED),
                    (libc::IN_ATTRIB, CHANGED_META),
                ];
                let flags = what.iter().filter(|(host, _)| e.mask & host != 0).fold(if is_dir { IS_DIR } else { IS_FILE }, |f, w| f | w.1);
                if is_dir && e.mask & (libc::IN_CREATE | libc::IN_MOVED_TO) != 0 {
                    self.add(&path);
                }
                match out.iter_mut().find(|(p, _)| *p == path) {
                    Some(same) => same.1 |= flags,
                    None => out.push((path, flags)),
                }
            }
        }
    }
}

struct Batch {
    stream: Arc<Stream>,
    handle: usize,
    events: Vec<(PathBuf, u32)>,
}

fn watch(stream: Arc<Stream>, handle: usize) {
    let mut w = Watches { fd: unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) }, dirs: HashMap::new() };
    stream.paths.iter().for_each(|p| w.add(p));
    loop {
        let mut fds = [w.fd, stream.wake].map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
        unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if stream.stopped.load(Acquire) {
            break;
        }
        let mut events = Vec::new();
        std::thread::sleep(std::time::Duration::from_secs_f64(stream.latency.clamp(0.0, 5.0)));
        w.read(&mut events);
        let queue = stream.queue.load(Acquire);
        if !events.is_empty() && queue != 0 {
            let batch = Box::new(Batch { stream: stream.clone(), handle, events });
            super::dispatch::submit(queue, (Box::into_raw(batch) as usize, deliver));
        }
    }
    unsafe { libc::close(w.fd) };
}

extern "C" fn deliver(batch: usize) {
    let b = unsafe { Box::from_raw(batch as *mut Batch) };
    let s = &b.stream;
    if s.stopped.load(Acquire) {
        return;
    }
    // Without file events only the folder is told, with a slash at its end.
    let mut events: Vec<(String, u32)> = b.events.iter().map(|(p, f)| {
        if s.flags & FILE_EVENTS != 0 { (p.display().to_string(), *f) } else { (format!("{}/", p.parent().unwrap_or(p).display()), 0) }
    }).collect();
    events.dedup();
    let flags: Vec<u32> = events.iter().map(|e| e.1).collect();
    let ids: Vec<u64> = events.iter().map(|_| NEXT_ID.fetch_add(1, Relaxed)).collect();
    if s.flags & USE_CF_TYPES != 0 {
        let list = crate::objc::collections::array(events.iter().map(|e| nsstring(&e.0)).collect());
        (s.callback)(b.handle, s.info, events.len(), list, flags.as_ptr(), ids.as_ptr());
        crate::objc::release(list);
    } else {
        let paths: Vec<CString> = events.iter().map(|e| CString::new(e.0.as_str()).unwrap_or_default()).collect();
        let list: Vec<*const c_char> = paths.iter().map(|p| p.as_ptr()).collect();
        (s.callback)(b.handle, s.info, events.len(), list.as_ptr() as usize, flags.as_ptr(), ids.as_ptr());
    }
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}
pub fn symbols() -> Vec<(&'static str, usize)> {
    table! {
        "_FSEventStreamCreate" => create, "_FSEventStreamSetDispatchQueue" => set_queue, "_FSEventStreamStart" => start,
        "_FSEventStreamStop" => stop, "_FSEventStreamInvalidate" => nothing, "_FSEventStreamRelease" => release,
        "_FSEventStreamFlushSync" => nothing, "_FSEventStreamFlushAsync" => nothing, "_FSEventsGetCurrentEventId" => current_id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_below_a_folder_are_told() {
        static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        extern "C" fn seen(_s: usize, info: usize, n: usize, paths: usize, _flags: *const u32, _ids: *const u64) {
            assert_eq!(info, 7);
            let paths = unsafe { std::slice::from_raw_parts(paths as *const *const c_char, n) };
            SEEN.lock().unwrap().extend(paths.iter().map(|&p| unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned()));
        }
        let dir = std::env::temp_dir().join(format!("starlight-events-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let stream = Arc::new(Stream {
            callback: seen, info: 7, paths: vec![dir.clone()], latency: 0.0, flags: FILE_EVENTS, queue: AtomicUsize::new(0),
            stopped: AtomicBool::new(false), wake: unsafe { libc::eventfd(0, 0) },
        });
        let mut w = Watches { fd: unsafe { libc::inotify_init1(libc::IN_NONBLOCK) }, dirs: HashMap::new() };
        w.add(&dir);
        let mut events = Vec::new();
        std::fs::create_dir(dir.join("new")).unwrap();
        w.read(&mut events);
        std::fs::write(dir.join("new/file"), "x").unwrap();
        w.read(&mut events);
        assert!(events.iter().any(|e| e.0 == dir.join("new/file") && e.1 & (CREATED | MODIFIED) != 0), "a folder made later is watched too");
        deliver(Box::into_raw(Box::new(Batch { stream, handle: 0, events })) as usize);
        assert!(SEEN.lock().unwrap().contains(&dir.join("new/file").display().to_string()));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
