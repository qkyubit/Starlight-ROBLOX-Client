//! CoreAudio (the HAL object model) and the output AudioUnit, on SDL3 audio.
//!
//! The HAL shows one output device (2) and one input device (3) under the system object (1).
//! An output unit renders straight into an SDL audio stream: SDL's audio thread asks for
//! bytes, we call the guest's render callback for that many frames and queue the result, so
//! the only buffering is SDL's device buffer (sized from kAudioDevicePropertyBufferFrameSize).

use crate::appkit::sdl;
use crate::objc::foundation::{nsstring, string};
use std::collections::HashSet;
use std::ffi::{CString, c_int, c_void};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering::*};

const fn fc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

const SYSTEM: u32 = 1;
const OUTPUT: u32 = 2;
const INPUT: u32 = 3;
const RATE: f64 = 48000.0;

const UNKNOWN_PROPERTY: i32 = fc(b"who?") as i32;
const BAD_OBJECT: i32 = fc(b"!obj") as i32;
const UNSUPPORTED: i32 = fc(b"unop") as i32;
const BAD_SIZE: i32 = fc(b"!siz") as i32;
const AU_INVALID_PROPERTY: i32 = -10879;
const AU_CANNOT_DO_NOW: i32 = -10863;
const PARAM_ERR: i32 = -50;

/// The device buffer, in frames: set through kAudioDevicePropertyBufferFrameSize.
static FRAMES: AtomicU32 = AtomicU32::new(512);

fn log_once(what: String) {
    static SEEN: Mutex<Option<HashSet<String>>> = Mutex::new(None);
    if SEEN.lock().unwrap().get_or_insert_with(HashSet::new).insert(what.clone()) {
        eprintln!("starlight-rt: audio: {what}");
    }
}
fn fourcc(v: u32) -> String {
    let b = v.to_be_bytes();
    if b.iter().all(|c| c.is_ascii_graphic() || *c == b' ') { String::from_utf8_lossy(&b).into() } else { v.to_string() }
}

// ---- HAL objects ----------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Asbd {
    rate: f64,
    format_id: u32,
    flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels: u32,
    bits: u32,
    reserved: u32,
}
const FLOAT: u32 = 1;
const SIGNED: u32 = 4;
const PACKED: u32 = 8;
const NON_INTERLEAVED: u32 = 0x20;

impl Asbd {
    fn float(channels: u32) -> Asbd {
        Asbd { rate: RATE, format_id: fc(b"lpcm"), flags: FLOAT | PACKED, bytes_per_packet: 4 * channels, frames_per_packet: 1,
               bytes_per_frame: 4 * channels, channels, bits: 32, reserved: 0 }
    }
    fn interleaved(&self) -> bool {
        self.flags & NON_INTERLEAVED == 0
    }
    /// Bytes of one frame with every channel side by side (what SDL takes).
    fn frame_bytes(&self) -> usize {
        (self.channels * self.bits / 8) as usize
    }
    fn sdl_format(&self) -> Option<u32> {
        match (self.format_id == fc(b"lpcm"), self.flags & FLOAT != 0, self.bits) {
            (true, true, 32) => Some(0x8120),                          // SDL_AUDIO_F32LE
            (true, false, 16) if self.flags & SIGNED != 0 => Some(0x8010), // S16LE
            (true, false, 32) if self.flags & SIGNED != 0 => Some(0x8020), // S32LE
            _ => None,
        }
    }
}

enum Value {
    U32(u32),
    F64(f64),
    Ids(Vec<u32>),
    Str(&'static str),
    Bytes(Vec<u8>),
}

/// An AudioBufferList describing a device stream: `channels` in one buffer, or none.
fn stream_config(channels: u32) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend(u32::from(channels > 0).to_le_bytes());
    b.extend([0; 4]);
    if channels > 0 {
        b.extend(channels.to_le_bytes());
        b.extend([0; 12]);
    }
    b
}
fn range(lo: f64, hi: f64) -> Value {
    Value::Bytes([lo.to_le_bytes(), hi.to_le_bytes()].concat())
}

/// AudioChannelLayout {tag UseChannelDescriptions (0), bitmap 0, 2 descriptions}, each
/// AudioChannelDescription {label, flags, coordinates[3]}.
fn stereo_layout() -> Vec<u8> {
    let mut b = [0u32, 0, 2].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
    for label in [1u32, 2] {
        b.extend(label.to_le_bytes());
        b.extend([0u8; 16]);
    }
    b
}

fn property(obj: u32, a: Address, qualifier: *const c_void) -> Option<Value> {
    let out_scope = a.scope == fc(b"outp");
    let in_scope = a.scope == fc(b"inpt");
    Some(match (obj, &a.selector.to_be_bytes()) {
        (SYSTEM, b"dev#") => Value::Ids(vec![OUTPUT, INPUT]),
        (SYSTEM, b"dOut" | b"sOut") => Value::U32(OUTPUT),
        (SYSTEM, b"dIn ") => Value::U32(INPUT),
        (SYSTEM, b"uidd") => {
            let uid = if qualifier.is_null() { String::new() } else { string(unsafe { *(qualifier as *const usize) }) };
            Value::U32(match uid.as_str() { "starlight-output" => OUTPUT, "starlight-input" => INPUT, _ => 0 })
        }
        (OUTPUT | INPUT, b"lnam") => Value::Str(if obj == OUTPUT { "Starlight Output" } else { "Starlight Input" }),
        (OUTPUT | INPUT, b"uid " | b"muid") => Value::Str(if obj == OUTPUT { "starlight-output" } else { "starlight-input" }),
        (OUTPUT | INPUT, b"lmak") => Value::Str("Starlight"),
        (OUTPUT | INPUT, b"name") => Value::Bytes(if obj == OUTPUT { b"Starlight Output\0".to_vec() } else { b"Starlight Input\0".to_vec() }),
        (OUTPUT | INPUT, b"slay") => {
            let ch = match obj { OUTPUT if out_scope || a.scope == fc(b"glob") => 2, INPUT if in_scope || a.scope == fc(b"glob") => 1, _ => 0 };
            Value::Bytes(stream_config(ch))
        }
        (OUTPUT | INPUT, b"stm#") => {
            let has = (obj == OUTPUT && !in_scope) || (obj == INPUT && !out_scope);
            Value::Ids(if has { vec![obj + 8] } else { vec![] })
        }
        (OUTPUT | INPUT, b"dch2") => Value::Ids(vec![1, 2]), // preferred channels for stereo
        // Preferred channel layout: an AudioChannelLayout with two channel descriptions, left (1)
        // and right (2). FMOD sizes its output from this (a wrong answer made Roblox mono).
        (OUTPUT | INPUT, b"srnd") => Value::Bytes(stereo_layout()),
        (OUTPUT | INPUT, b"nsrt") => Value::F64(RATE),
        (OUTPUT | INPUT, b"nsr#") => range(RATE, RATE),
        (OUTPUT | INPUT, b"fsiz") => Value::U32(FRAMES.load(Relaxed)),
        (OUTPUT | INPUT, b"fsz#") => range(64.0, 4096.0),
        (OUTPUT | INPUT, b"tran") => Value::U32(fc(b"bltn")),
        (OUTPUT | INPUT, b"livn" | b"alv?" | b"dflt" | b"sflt") => Value::U32(1),
        (OUTPUT | INPUT, b"goin" | b"gone" | b"hide") => Value::U32(0),
        (OUTPUT | INPUT, b"ltnc" | b"saft") => Value::U32(0),
        (OUTPUT | INPUT, b"oink") => Value::U32(0xFFFF_FFFF), // hog mode: nobody
        (OUTPUT | INPUT, b"clas") => Value::U32(fc(b"adev")),
        _ => return None,
    })
}

fn bytes(v: &Value) -> Vec<u8> {
    match v {
        Value::U32(x) => x.to_le_bytes().to_vec(),
        Value::F64(x) => x.to_le_bytes().to_vec(),
        Value::Ids(ids) => ids.iter().flat_map(|i| i.to_le_bytes()).collect(),
        // A CFStringRef the caller releases (a Copy-rule result).
        Value::Str(s) => nsstring(s).to_le_bytes().to_vec(),
        Value::Bytes(b) => b.clone(),
    }
}

fn lookup(obj: u32, addr: *const Address, qualifier: *const c_void) -> Result<Value, i32> {
    let a = unsafe { *addr };
    if !(SYSTEM..=INPUT).contains(&obj) {
        return Err(BAD_OBJECT);
    }
    property(obj, a, qualifier).ok_or_else(|| {
        log_once(format!("unknown property {} on object {obj} (scope {})", fourcc(a.selector), fourcc(a.scope)));
        UNKNOWN_PROPERTY
    })
}

extern "C" fn object_has_property(obj: u32, addr: *const Address) -> u8 {
    lookup(obj, addr, std::ptr::null()).is_ok() as u8
}
extern "C" fn object_get_size(obj: u32, addr: *const Address, _qsize: u32, q: *const c_void, size: *mut u32) -> i32 {
    match lookup(obj, addr, q) {
        Ok(Value::Str(_)) => unsafe { *size = 8 },
        Ok(v) => unsafe { *size = bytes(&v).len() as u32 },
        Err(e) => return e,
    }
    0
}
extern "C" fn object_get(obj: u32, addr: *const Address, _qsize: u32, q: *const c_void, size: *mut u32, out: *mut u8) -> i32 {
    let v = match lookup(obj, addr, q) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let room = unsafe { *size } as usize;
    // Lists (devices, streams, rates) may be read partly; scalars and strings must fit.
    let partial = matches!(v, Value::Ids(_) | Value::Bytes(_));
    let b = match v {
        Value::Str(_) if room < 8 => return BAD_SIZE,
        v => bytes(&v),
    };
    if b.len() > room && !partial {
        return BAD_SIZE;
    }
    let n = b.len().min(room);
    unsafe {
        std::ptr::copy_nonoverlapping(b.as_ptr(), out, n);
        *size = n as u32;
    }
    0
}
extern "C" fn object_settable(obj: u32, addr: *const Address, out: *mut u8) -> i32 {
    let settable = matches!(&unsafe { (*addr).selector }.to_be_bytes(), b"fsiz" | b"nsrt");
    match lookup(obj, addr, std::ptr::null()) {
        Ok(_) => {
            unsafe { *out = settable as u8 };
            0
        }
        Err(e) => e,
    }
}
extern "C" fn object_set(obj: u32, addr: *const Address, _qsize: u32, _q: *const c_void, size: u32, data: *const u8) -> i32 {
    let a = unsafe { *addr };
    if a.selector == fc(b"fsiz") && size >= 4 {
        let frames = unsafe { *(data as *const u32) }.clamp(64, 4096);
        FRAMES.store(frames, Relaxed);
        return 0;
    }
    if a.selector == fc(b"nsrt") {
        return 0; // SDL resamples whatever rate the client renders at
    }
    log_once(format!("ignored set of {} on object {obj}", fourcc(a.selector)));
    match lookup(obj, addr, std::ptr::null()) {
        Ok(_) => UNSUPPORTED,
        Err(e) => e,
    }
}
/// Devices never change, so listeners are never called.
extern "C" fn object_listener(_obj: u32, _addr: *const Address, _proc: usize, _client: usize) -> i32 {
    0
}

// ---- AudioUnit (output) ---------------------------------------------------------------------

#[repr(C)]
struct AudioBuffer {
    channels: u32,
    size: u32,
    data: *mut c_void,
}
#[repr(C)]
struct BufferList {
    count: u32,
    buffers: [AudioBuffer; 8],
}
#[repr(C)]
#[derive(Default)]
struct TimeStamp {
    sample_time: f64,
    host_time: u64,
    rate_scalar: f64,
    word_clock: u64,
    smpte: [u8; 24],
    flags: u32,
    reserved: u32,
}

type RenderProc = extern "C" fn(usize, *mut u32, *const TimeStamp, u32, u32, *mut BufferList) -> i32;

struct Unit {
    format: Asbd,
    render: Option<(RenderProc, usize)>,
    device: u32,
    max_frames: u32,
    stream: *mut c_void,
    sample_time: f64,
    planes: Vec<Vec<u8>>,
    mixed: Vec<u8>,
    /// kAudioOutputUnitProperty_EnableIO: output bus 0 (on by default), input bus 1 (the microphone).
    output_enabled: bool,
    input_enabled: bool,
    /// The microphone side: the format the guest reads (output scope of bus 1), its input callback, the SDL
    /// recording stream, and the frames waiting for its AudioUnitRender.
    input_format: Asbd,
    input_callback: Option<(RenderProc, usize)>,
    input_stream: *mut c_void,
    captured: Vec<u8>,
    input_time: f64,
}

#[repr(C)]
struct ComponentDescription {
    kind: u32,
    subtype: u32,
    manufacturer: u32,
    flags: u32,
    mask: u32,
}
static OUTPUT_COMPONENT: u64 = 0;

extern "C" fn component_find_next(prev: usize, desc: *const ComponentDescription) -> usize {
    let d = unsafe { &*desc };
    if debug() {
        eprintln!("starlight-rt: audio: find component {}/{}", fourcc(d.kind), fourcc(d.subtype));
    }
    if prev == 0 && d.kind == fc(b"auou") {
        return &OUTPUT_COMPONENT as *const u64 as usize;
    }
    log_once(format!("no component {}/{}", fourcc(d.kind), fourcc(d.subtype)));
    0
}
/// The units that exist. As on macOS, a call with a disposed one is an error, not a crash: without a working sound device FMOD
/// closes the same unit twice.
static UNITS: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
fn exists(u: *mut Unit) -> bool {
    UNITS.lock().unwrap().contains(&(u as usize))
}
extern "C" fn component_instance_new(_c: usize, out: *mut *mut Unit) -> i32 {
    let u = Box::new(Unit { format: Asbd::float(2), render: None, device: OUTPUT, max_frames: 4096, stream: std::ptr::null_mut(),
                            sample_time: 0.0, planes: Vec::new(), mixed: Vec::new(), output_enabled: true, input_enabled: false,
                            input_format: Asbd::float(1), input_callback: None, input_stream: std::ptr::null_mut(), captured: Vec::new(),
                            input_time: 0.0 });
    let u = Box::into_raw(u);
    UNITS.lock().unwrap().push(u as usize);
    unsafe { *out = u };
    0
}
extern "C" fn component_instance_dispose(u: *mut Unit) -> i32 {
    let mut units = UNITS.lock().unwrap();
    let Some(i) = units.iter().position(|x| *x == u as usize) else { return PARAM_ERR };
    units.swap_remove(i);
    drop(units);
    let u = unsafe { Box::from_raw(u) };
    for s in [u.stream, u.input_stream] {
        if !s.is_null() {
            unsafe { sdl::SDL_DestroyAudioStream(s) };
        }
    }
    0
}

const AU_STREAM_FORMAT: u32 = 8;
const AU_LATENCY: u32 = 12;
const AU_MAX_FRAMES: u32 = 14;
const AU_CHANNEL_LAYOUT: u32 = 19;
const AU_RENDER_CALLBACK: u32 = 23;
const AU_CURRENT_DEVICE: u32 = 2000;
const AU_ENABLE_IO: u32 = 2003;
const AU_INPUT_CALLBACK: u32 = 2005;
const SCOPE_INPUT: u32 = 1;
const SCOPE_OUTPUT: u32 = 2;

fn put<T: Copy>(data: *mut c_void, size: *mut u32, v: T) -> i32 {
    unsafe {
        if (*size as usize) < size_of::<T>() {
            return BAD_SIZE;
        }
        *(data as *mut T) = v;
        *size = size_of::<T>() as u32;
    }
    0
}

fn debug() -> bool {
    static D: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *D.get_or_init(|| std::env::var_os("STARLIGHT_DEBUG_AUDIO").is_some())
}

extern "C" fn unit_get(u: *mut Unit, id: u32, scope: u32, element: u32, data: *mut c_void, size: *mut u32) -> i32 {
    if !exists(u) {
        return PARAM_ERR;
    }
    if debug() {
        eprintln!("starlight-rt: audio: unit {u:p} get {id} scope {scope} element {element}");
    }
    let u = unsafe { &mut *u };
    match id {
        // The device side: output scope of bus 0 (speaker) and input scope of bus 1 (microphone).
        AU_STREAM_FORMAT if (scope == SCOPE_OUTPUT && element == 0) => put(data, size, Asbd::float(2)),
        AU_STREAM_FORMAT if (scope == SCOPE_INPUT && element == 1) => put(data, size, Asbd::float(1)),
        AU_STREAM_FORMAT if (scope == SCOPE_OUTPUT && element == 1) => put(data, size, u.input_format),
        AU_STREAM_FORMAT => put(data, size, u.format),
        AU_MAX_FRAMES => put(data, size, u.max_frames),
        AU_CURRENT_DEVICE => put(data, size, u.device),
        AU_ENABLE_IO => put(data, size, if element == 1 { u.input_enabled } else { u.output_enabled } as u32),
        AU_LATENCY => put(data, size, 0f64),
        _ => {
            log_once(format!("unknown AudioUnit property {id} get (scope {scope}, element {element})"));
            AU_INVALID_PROPERTY
        }
    }
}
extern "C" fn unit_set(u: *mut Unit, id: u32, scope: u32, element: u32, data: *const c_void, size: u32) -> i32 {
    if !exists(u) {
        return PARAM_ERR;
    }
    if debug() {
        let bytes = if data.is_null() { &[][..] } else { unsafe { std::slice::from_raw_parts(data as *const u8, (size as usize).min(40)) } };
        let detail = if id == AU_STREAM_FORMAT && size as usize >= size_of::<Asbd>() { format!("{:?}", unsafe { *(data as *const Asbd) }) } else { format!("{bytes:02x?}") };
        eprintln!("starlight-rt: audio: unit {u:p} set {id} scope {scope} element {element}: {detail}");
    }
    let u = unsafe { &mut *u };
    let need = |n: usize| data.is_null() || (size as usize) < n;
    match id {
        AU_STREAM_FORMAT if scope == SCOPE_INPUT && element == 0 => {
            if need(size_of::<Asbd>()) {
                return BAD_SIZE;
            }
            let f = unsafe { *(data as *const Asbd) };
            if f.sdl_format().is_none() || f.channels == 0 || f.channels > 8 {
                log_once(format!("unsupported stream format {f:?}"));
                return fc(b"fmt?") as i32;
            }
            u.format = f;
        }
        AU_RENDER_CALLBACK => {
            if need(16) {
                return BAD_SIZE;
            }
            let [proc, refcon] = unsafe { *(data as *const [usize; 2]) };
            u.render = (proc != 0).then(|| (unsafe { std::mem::transmute::<usize, RenderProc>(proc) }, refcon));
        }
        AU_MAX_FRAMES if !need(4) => u.max_frames = unsafe { *(data as *const u32) }.max(1),
        AU_CURRENT_DEVICE if !need(4) => u.device = unsafe { *(data as *const u32) },
        AU_ENABLE_IO if !need(4) => {
            let on = unsafe { *(data as *const u32) } != 0;
            if element == 1 { u.input_enabled = on } else { u.output_enabled = on }
        }
        // The format the guest reads microphone frames in.
        AU_STREAM_FORMAT if scope == SCOPE_OUTPUT && element == 1 => {
            if need(size_of::<Asbd>()) {
                return BAD_SIZE;
            }
            let f = unsafe { *(data as *const Asbd) };
            if f.sdl_format().is_none() || f.channels == 0 || f.channels > 8 {
                log_once(format!("unsupported input format {f:?}"));
                return fc(b"fmt?") as i32;
            }
            u.input_format = f;
        }
        AU_INPUT_CALLBACK => {
            if need(16) {
                return BAD_SIZE;
            }
            let [proc, refcon] = unsafe { *(data as *const [usize; 2]) };
            u.input_callback = (proc != 0).then(|| (unsafe { std::mem::transmute::<usize, RenderProc>(proc) }, refcon));
        }
        AU_STREAM_FORMAT | AU_CHANNEL_LAYOUT => {}
        _ => log_once(format!("ignored AudioUnit property {id} set (scope {scope}, element {element})")),
    }
    0
}
extern "C" fn unit_noop(_u: *mut Unit) -> i32 {
    0
}
/// AudioUnitRender on bus 1: the guest pulls the microphone frames its input callback was told about.
extern "C" fn unit_render(u: *mut Unit, _flags: *mut u32, _ts: *const TimeStamp, bus: u32, frames: u32, list: *mut BufferList) -> i32 {
    let u = unsafe { &mut *u };
    if bus != 1 || list.is_null() || !u.input_enabled {
        return AU_CANNOT_DO_NOW;
    }
    let f = u.input_format;
    let frame = f.frame_bytes();
    let n = (frames as usize).min(u.captured.len() / frame.max(1));
    let list = unsafe { &mut *list };
    let channels = f.channels as usize;
    let sample = (f.bits / 8) as usize;
    if f.interleaved() || channels == 1 {
        let b = &mut list.buffers[0];
        if b.data.is_null() {
            // The unit provides the buffer (AUHAL does when mData is NULL).
            b.data = u.captured.as_mut_ptr().cast();
        } else {
            let len = (n * frame).min(b.size as usize);
            unsafe { std::ptr::copy_nonoverlapping(u.captured.as_ptr(), b.data.cast(), len) };
        }
        b.size = (n * frame) as u32;
        b.channels = if f.interleaved() { f.channels } else { 1 };
    } else {
        // Planar: one buffer per channel from the interleaved capture.
        for c in 0..channels.min(list.count as usize) {
            let b = &mut list.buffers[c];
            if b.data.is_null() || (b.size as usize) < n * sample {
                return BAD_SIZE;
            }
            let dst = b.data as *mut u8;
            for i in 0..n {
                let src = (i * channels + c) * sample;
                unsafe { std::ptr::copy_nonoverlapping(u.captured.as_ptr().add(src), dst.add(i * sample), sample) };
            }
            b.size = (n * sample) as u32;
        }
    }
    0
}

/// SDL has microphone data: hand it to the guest in chunks through its input callback (which calls AudioUnitRender).
extern "C" fn capture(user: *mut c_void, stream: *mut c_void, _additional: c_int, _total: c_int) {
    crate::shims::pthread::adopt_current();
    let u = unsafe { &mut *(user as *mut Unit) };
    let Some((callback, refcon)) = u.input_callback else { return };
    let f = u.input_format;
    // One frame on the guest side is one frame in SDL (interleaved, same channel count).
    let frame = (f.channels * f.bits / 8) as usize;
    let chunk = (f.rate as usize / 100).max(1).min(u.max_frames as usize); // 10 ms
    while unsafe { sdl::SDL_GetAudioStreamAvailable(stream) } as usize >= chunk * frame {
        u.captured.resize(chunk * frame, 0);
        let got = unsafe { sdl::SDL_GetAudioStreamData(stream, u.captured.as_mut_ptr().cast(), (chunk * frame) as c_int) };
        if got <= 0 {
            break;
        }
        u.captured.truncate(got as usize);
        if debug() {
            static N: AtomicU32 = AtomicU32::new(0);
            if N.fetch_add(1, Relaxed).is_multiple_of(200) && f.bits == 32 && f.flags & 1 != 0 {
                let s: Vec<f32> = u.captured.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
                let rms = (s.iter().map(|x| x * x).sum::<f32>() / s.len().max(1) as f32).sqrt();
                eprintln!("starlight-rt: audio: microphone level {:.1} dBFS", 20.0 * rms.max(1e-9).log10());
            }
        }
        let frames = (got as usize / frame) as u32;
        let ts = TimeStamp { sample_time: u.input_time, host_time: crate::shims::mach::now(), rate_scalar: 1.0, flags: 1 | 2 | 4, ..Default::default() };
        let mut flags = 0u32;
        callback(refcon, &mut flags, &ts, 1, frames, std::ptr::null_mut());
        u.input_time += frames as f64;
    }
}

/// SDL's audio thread wants `additional` more bytes: render them with the guest's callback.
extern "C" fn feed(user: *mut c_void, stream: *mut c_void, additional: c_int, _total: c_int) {
    crate::shims::pthread::adopt_current();
    let u = unsafe { &mut *(user as *mut Unit) };
    let Some((render, refcon)) = u.render else { return };
    let f = u.format;
    let frame = f.frame_bytes();
    let mut left = additional.max(0) as usize / frame;
    while left > 0 {
        let n = left.min(u.max_frames as usize).min(4096);
        let mut list = BufferList { count: 0, buffers: std::array::from_fn(|_| AudioBuffer { channels: 0, size: 0, data: std::ptr::null_mut() }) };
        if f.interleaved() {
            u.mixed.resize(n * frame, 0);
            list.count = 1;
            list.buffers[0] = AudioBuffer { channels: f.channels, size: (n * frame) as u32, data: u.mixed.as_mut_ptr().cast() };
        } else {
            let plane = n * (f.bits / 8) as usize;
            u.planes.resize_with(f.channels as usize, Vec::new);
            list.count = f.channels;
            for (i, p) in u.planes.iter_mut().enumerate() {
                p.resize(plane, 0);
                list.buffers[i] = AudioBuffer { channels: 1, size: plane as u32, data: p.as_mut_ptr().cast() };
            }
        }
        let ts = TimeStamp { sample_time: u.sample_time, host_time: crate::shims::mach::now(), rate_scalar: 1.0, flags: 1 | 2 | 4, ..Default::default() };
        let mut flags = 0u32;
        if render(refcon, &mut flags, &ts, 0, n as u32, &mut list) != 0 {
            u.mixed.clear();
            u.mixed.resize(n * frame, 0);
        } else if !f.interleaved() {
            u.mixed = interleave(&u.planes, (f.bits / 8) as usize, n);
        }
        unsafe { sdl::SDL_PutAudioStreamData(stream, u.mixed.as_ptr().cast(), (n * frame) as c_int) };
        u.sample_time += n as f64;
        left -= n;
    }
}

fn interleave(planes: &[Vec<u8>], sample: usize, frames: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(planes.len() * sample * frames);
    for i in 0..frames {
        for p in planes {
            out.extend_from_slice(&p[i * sample..(i + 1) * sample]);
        }
    }
    out
}

/// SDL audio devices: (id, name), playback or recording.
fn devices(recording: bool) -> Vec<(u32, String)> {
    init_audio();
    unsafe {
        let mut n = 0;
        let ids = if recording { sdl::SDL_GetAudioRecordingDevices(&mut n) } else { sdl::SDL_GetAudioPlaybackDevices(&mut n) };
        if ids.is_null() {
            return Vec::new();
        }
        let out = (0..n.max(0) as usize).map(|i| {
            let id = *ids.add(i);
            let name = sdl::SDL_GetAudioDeviceName(id);
            (id, if name.is_null() { String::new() } else { std::ffi::CStr::from_ptr(name).to_string_lossy().into_owned() })
        }).collect();
        sdl::SDL_free(ids.cast());
        out
    }
}
/// The device named by $var (the launcher's choice), else SDL's default.
fn chosen_device(var: &str, recording: bool, default: u32) -> u32 {
    let Ok(name) = std::env::var(var) else { return default };
    match devices(recording).into_iter().find(|(_, n)| *n == name) {
        Some((id, _)) => id,
        None => {
            eprintln!("starlight-rt: audio device {name:?} not found; using the default");
            default
        }
    }
}
fn gain(var: &str) -> Option<f32> {
    std::env::var(var).ok()?.parse().ok().filter(|g: &f32| g.is_finite() && *g >= 0.0)
}
fn init_audio() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| unsafe {
        if !sdl::SDL_InitSubSystem(sdl::INIT_AUDIO) {
            eprintln!("starlight-rt: SDL audio: {}", sdl::error());
        }
    });
}
/// `starlight-rt --audio-devices`: the device names the launcher offers, as JSON.
pub fn list_devices() {
    let names = |r| devices(r).into_iter().map(|(_, n)| n).collect::<Vec<_>>();
    println!("{}", serde_json::json!({ "output": names(false), "input": names(true) }));
}

extern "C" fn output_start(u: *mut Unit) -> i32 {
    if !exists(u) {
        return PARAM_ERR;
    }
    let unit = unsafe { &mut *u };
    unsafe {
        if unit.input_enabled && unit.input_stream.is_null() && std::env::var_os("STARLIGHT_NO_MIC").is_none() {
            init_audio();
            let f = unit.input_format;
            // Interleaved on the SDL side; unit_render splits planar formats.
            let spec = sdl::AudioSpec { format: f.sdl_format().unwrap_or(0x8120), channels: f.channels as c_int, freq: f.rate as c_int };
            let device = chosen_device("STARLIGHT_AUDIO_IN", true, sdl::AUDIO_DEVICE_DEFAULT_RECORDING);
            unit.input_stream = sdl::SDL_OpenAudioDeviceStream(device, &spec, capture, u.cast());
            if unit.input_stream.is_null() {
                eprintln!("starlight-rt: microphone: {}", sdl::error());
            } else {
                if let Some(g) = gain("STARLIGHT_AUDIO_IN_VOLUME") {
                    sdl::SDL_SetAudioStreamGain(unit.input_stream, g);
                }
                log_once(format!("microphone {} Hz, {} channel(s)", f.rate, f.channels));
            }
        }
        if !unit.input_stream.is_null() {
            sdl::SDL_ResumeAudioStreamDevice(unit.input_stream);
        }
        if !unit.output_enabled {
            return 0;
        }
        if unit.stream.is_null() {
            init_audio();
            let frames = CString::new(FRAMES.load(Relaxed).to_string()).unwrap();
            sdl::SDL_SetHint(c"SDL_AUDIO_DEVICE_SAMPLE_FRAMES".as_ptr(), frames.as_ptr());
            let f = unit.format;
            let spec = sdl::AudioSpec { format: f.sdl_format().unwrap_or(0x8120), channels: f.channels as c_int, freq: f.rate as c_int };
            let device = chosen_device("STARLIGHT_AUDIO_OUT", false, sdl::AUDIO_DEVICE_DEFAULT_PLAYBACK);
            unit.stream = sdl::SDL_OpenAudioDeviceStream(device, &spec, feed, u.cast());
            if let Some(g) = gain("STARLIGHT_AUDIO_OUT_VOLUME") {
                sdl::SDL_SetAudioStreamGain(unit.stream, g);
            }
            log_once(format!("output {} Hz, {} channel(s), {} frames per buffer, format {:?}", f.rate, f.channels, FRAMES.load(Relaxed), f));
            if unit.stream.is_null() {
                eprintln!("starlight-rt: SDL_OpenAudioDeviceStream: {}", sdl::error());
                return UNSUPPORTED;
            }
        }
        sdl::SDL_ResumeAudioStreamDevice(unit.stream);
    }
    0
}
extern "C" fn output_stop(u: *mut Unit) -> i32 {
    if !exists(u) {
        return PARAM_ERR;
    }
    let unit = unsafe { &mut *u };
    for s in [unit.stream, unit.input_stream] {
        if !s.is_null() {
            unsafe { sdl::SDL_PauseAudioStreamDevice(s) };
        }
    }
    0
}

// ---- the rest -------------------------------------------------------------------------------

extern "C" fn host_time() -> u64 {
    crate::shims::mach::now()
}
/// Host time is nanoseconds already (mach timebase 1/1).
extern "C" fn host_time_identity(t: u64) -> u64 {
    t
}
extern "C" fn hardware_unload() -> i32 {
    0
}
extern "C" fn io_proc_create(_dev: u32, _proc: usize, _client: usize, _out: *mut usize) -> i32 {
    log_once("AudioDeviceCreateIOProcID not supported".into());
    UNSUPPORTED
}
extern "C" fn io_proc_other(_dev: u32, _id: usize) -> i32 {
    UNSUPPORTED
}
extern "C" fn converter_new(_from: *const Asbd, _to: *const Asbd, _out: *mut usize) -> i32 {
    log_once("AudioConverterNew not supported".into());
    UNSUPPORTED
}
extern "C" fn converter_other(_c: usize) -> i32 {
    PARAM_ERR
}
extern "C" fn converter_fill(_c: usize, _proc: usize, _user: usize, _frames: *mut u32, _list: usize, _desc: usize) -> i32 {
    PARAM_ERR
}

macro_rules! table {
    ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    table! {
        "_AudioObjectHasProperty" => object_has_property, "_AudioObjectGetPropertyDataSize" => object_get_size,
        "_AudioObjectGetPropertyData" => object_get, "_AudioObjectIsPropertySettable" => object_settable,
        "_AudioObjectSetPropertyData" => object_set, "_AudioObjectAddPropertyListener" => object_listener,
        "_AudioObjectRemovePropertyListener" => object_listener,
        "_AudioComponentFindNext" => component_find_next, "_AudioComponentInstanceNew" => component_instance_new,
        "_AudioComponentInstanceDispose" => component_instance_dispose,
        "_AudioUnitGetProperty" => unit_get, "_AudioUnitSetProperty" => unit_set,
        "_AudioUnitInitialize" => unit_noop, "_AudioUnitUninitialize" => unit_noop, "_AudioUnitRender" => unit_render,
        "_AudioOutputUnitStart" => output_start, "_AudioOutputUnitStop" => output_stop,
        "_AudioGetCurrentHostTime" => host_time, "_AudioConvertHostTimeToNanos" => host_time_identity,
        "_AudioHardwareUnload" => hardware_unload,
        "_AudioDeviceCreateIOProcID" => io_proc_create, "_AudioDeviceDestroyIOProcID" => io_proc_other,
        "_AudioDeviceStart" => io_proc_other, "_AudioDeviceStop" => io_proc_other,
        "_AudioConverterNew" => converter_new, "_AudioConverterDispose" => converter_other,
        "_AudioConverterReset" => converter_other, "_AudioConverterFillComplexBuffer" => converter_fill,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_unit_closed_twice() {
        let mut u = std::ptr::null_mut();
        assert_eq!(component_instance_new(0, &mut u), 0);
        assert_eq!(output_stop(u), 0);
        assert_eq!(component_instance_dispose(u), 0);
        assert_eq!([output_stop(u), component_instance_dispose(u), component_instance_dispose(std::ptr::null_mut())], [PARAM_ERR; 3]);
    }

    #[test]
    fn hal_and_interleave() {
        let addr = Address { selector: fc(b"dOut"), scope: fc(b"glob"), element: 0 };
        let (mut out, mut size) = (0u32, 4u32);
        assert_eq!(object_get(SYSTEM, &addr, 0, std::ptr::null(), &mut size, (&mut out as *mut u32).cast()), 0);
        assert_eq!(out, OUTPUT);
        let slay = Address { selector: fc(b"slay"), scope: fc(b"inpt"), element: 0 };
        assert_eq!(stream_config(0).len(), 8);
        let mut n = 0u32;
        assert_eq!(object_get_size(OUTPUT, &slay, 0, std::ptr::null(), &mut n), 0);
        assert_eq!(n, 8); // no input channels on the output device
        let srnd = Address { selector: fc(b"srnd"), scope: fc(b"outp"), element: 0 };
        assert_eq!(object_get_size(OUTPUT, &srnd, 0, std::ptr::null(), &mut n), 0);
        assert_eq!(n, 12 + 2 * 20, "stereo AudioChannelLayout with two descriptions");
        assert_eq!(interleave(&[vec![1, 2], vec![3, 4]], 1, 2), vec![1, 3, 2, 4]);
        assert_eq!(size_of::<TimeStamp>(), 64);
        assert_eq!(size_of::<Asbd>(), 40);
    }
}
