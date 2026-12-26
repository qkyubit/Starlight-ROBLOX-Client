//! The slice of SDL3 the AppKit layer uses: windows, EGL-backed GL contexts, events.

use std::ffi::{c_char, c_int, c_void};

pub type Window = c_void;
pub type GlContext = *mut c_void;
pub type Cursor = c_void;
pub type Surface = c_void;
pub const PIXELFORMAT_ABGR8888: u32 = 0x1676_2004; // bytes R, G, B, A in memory

pub const INIT_VIDEO: u32 = 0x20;
pub const INIT_AUDIO: u32 = 0x10;
pub const INIT_GAMEPAD: u32 = 0x2000;
pub const AUDIO_DEVICE_DEFAULT_PLAYBACK: u32 = 0xFFFF_FFFF;
pub const AUDIO_DEVICE_DEFAULT_RECORDING: u32 = 0xFFFF_FFFE;

#[repr(C)]
pub struct AudioSpec {
    pub format: u32,
    pub channels: c_int,
    pub freq: c_int,
}
pub type AudioCallback = extern "C" fn(user: *mut c_void, stream: *mut c_void, additional: c_int, total: c_int);
pub const WINDOW_OPENGL: u64 = 0x2;
pub const WINDOW_VULKAN: u64 = 0x1000_0000;
pub const WINDOW_HIDDEN: u64 = 0x8;
pub const WINDOW_RESIZABLE: u64 = 0x20;
pub const WINDOW_HIGH_PIXEL_DENSITY: u64 = 0x2000;
pub const WINDOW_BORDERLESS: u64 = 0x10;
pub const WINDOW_MAXIMIZED: u64 = 0x80;
pub const WINDOW_MINIMIZED: u64 = 0x40;
pub const WINDOW_TOOLTIP: u64 = 0x4_0000;
pub const WINDOW_POPUP_MENU: u64 = 0x8_0000;
pub const WINDOW_TRANSPARENT: u64 = 0x4000_0000;
pub const WINDOW_NOT_FOCUSABLE: u64 = 0x8000_0000;
pub const PIXELFORMAT_XRGB8888: u32 = 0x1616_1804;
pub const PIXELFORMAT_ARGB8888: u32 = 0x1636_2004; // bytes B, G, R, A in memory
pub const SCALEMODE_LINEAR: c_int = 1;

pub const SYSTEM_CURSOR_DEFAULT: u32 = 0;
pub const SYSTEM_CURSOR_TEXT: u32 = 1;
pub const SYSTEM_CURSOR_POINTER: u32 = 11;

pub const GL_RED_SIZE: c_int = 0;
pub const GL_GREEN_SIZE: c_int = 1;
pub const GL_BLUE_SIZE: c_int = 2;
pub const GL_ALPHA_SIZE: c_int = 3;
pub const GL_DOUBLEBUFFER: c_int = 5;
pub const GL_DEPTH_SIZE: c_int = 6;
pub const GL_STENCIL_SIZE: c_int = 7;
pub const GL_MULTISAMPLEBUFFERS: c_int = 13;
pub const GL_MULTISAMPLESAMPLES: c_int = 14;
pub const GL_CONTEXT_MAJOR_VERSION: c_int = 17;
pub const GL_CONTEXT_MINOR_VERSION: c_int = 18;
pub const GL_CONTEXT_FLAGS: c_int = 19;
pub const GL_CONTEXT_PROFILE_MASK: c_int = 20;
pub const GL_SHARE_WITH_CURRENT_CONTEXT: c_int = 21;
pub const GL_CONTEXT_PROFILE_CORE: c_int = 1;
pub const GL_CONTEXT_PROFILE_COMPATIBILITY: c_int = 2;
pub const GL_CONTEXT_FORWARD_COMPATIBLE_FLAG: c_int = 2;

pub const EVENT_QUIT: u32 = 0x100;
pub const EVENT_SYSTEM_THEME_CHANGED: u32 = 0x108;
pub const EVENT_WINDOW_EXPOSED: u32 = 0x204;
pub const EVENT_WINDOW_MINIMIZED: u32 = 0x209;
pub const EVENT_WINDOW_RESTORED: u32 = 0x20B;
pub const EVENT_WINDOW_MOVED: u32 = 0x205;
pub const EVENT_WINDOW_RESIZED: u32 = 0x206;
pub const EVENT_WINDOW_PIXEL_SIZE_CHANGED: u32 = 0x207;
pub const EVENT_WINDOW_MOUSE_ENTER: u32 = 0x20C;
pub const EVENT_WINDOW_MOUSE_LEAVE: u32 = 0x20D;
pub const EVENT_WINDOW_FOCUS_GAINED: u32 = 0x20E;
pub const EVENT_WINDOW_FOCUS_LOST: u32 = 0x20F;
pub const EVENT_WINDOW_CLOSE_REQUESTED: u32 = 0x210;
pub const EVENT_WINDOW_DISPLAY_SCALE_CHANGED: u32 = 0x214;
pub const EVENT_CLIPBOARD_UPDATE: u32 = 0x900;
pub const EVENT_DROP_FILE: u32 = 0x1000;
pub const EVENT_DROP_TEXT: u32 = 0x1001;
pub const EVENT_DROP_BEGIN: u32 = 0x1002;
pub const EVENT_DROP_COMPLETE: u32 = 0x1003;
pub const EVENT_DROP_POSITION: u32 = 0x1004;
pub const EVENT_KEY_DOWN: u32 = 0x300;
pub const EVENT_KEY_UP: u32 = 0x301;
pub const EVENT_TEXT_INPUT: u32 = 0x303;
pub const EVENT_MOUSE_MOTION: u32 = 0x400;
pub const EVENT_MOUSE_BUTTON_DOWN: u32 = 0x401;
pub const EVENT_MOUSE_BUTTON_UP: u32 = 0x402;
pub const EVENT_MOUSE_WHEEL: u32 = 0x403;
pub const EVENT_USER: u32 = 0x8000;

/// SDL_Event: a 128-byte union; fields are read by offset per event type.
#[repr(C, align(8))]
pub struct Event(pub [u8; 128]);

impl Event {
    pub fn kind(&self) -> u32 {
        self.u32(0)
    }
    pub fn u32(&self, off: usize) -> u32 {
        u32::from_le_bytes(self.0[off..off + 4].try_into().unwrap())
    }
    pub fn i32(&self, off: usize) -> i32 {
        self.u32(off) as i32
    }
    pub fn u16(&self, off: usize) -> u16 {
        u16::from_le_bytes(self.0[off..off + 2].try_into().unwrap())
    }
    pub fn f32(&self, off: usize) -> f32 {
        f32::from_bits(self.u32(off))
    }
    pub fn u64(&self, off: usize) -> u64 {
        u64::from_le_bytes(self.0[off..off + 8].try_into().unwrap())
    }
}

#[repr(C)]
pub struct Rect {
    pub x: c_int,
    pub y: c_int,
    pub w: c_int,
    pub h: c_int,
}

#[link(name = "SDL3")]
unsafe extern "C" {
    pub fn SDL_GetScancodeFromName(name: *const c_char) -> u32;
    pub fn SDL_Init(flags: u32) -> bool;
    pub fn SDL_InitSubSystem(flags: u32) -> bool;
    pub fn SDL_OpenGamepad(id: u32) -> *mut c_void;
    pub fn SDL_CloseGamepad(gamepad: *mut c_void);
    pub fn SDL_GetGamepadName(gamepad: *mut c_void) -> *const c_char;
    pub fn SDL_GetGamepadType(gamepad: *mut c_void) -> c_int;
    pub fn SDL_GetGamepadButton(gamepad: *mut c_void, button: c_int) -> bool;
    pub fn SDL_SetGamepadPlayerIndex(gamepad: *mut c_void, index: c_int) -> bool;
    pub fn SDL_OpenAudioDeviceStream(dev: u32, spec: *const AudioSpec, cb: AudioCallback, user: *mut c_void) -> *mut c_void;
    pub fn SDL_ResumeAudioStreamDevice(stream: *mut c_void) -> bool;
    pub fn SDL_PauseAudioStreamDevice(stream: *mut c_void) -> bool;
    pub fn SDL_DestroyAudioStream(stream: *mut c_void);
    pub fn SDL_GetAudioPlaybackDevices(count: *mut c_int) -> *mut u32;
    pub fn SDL_GetAudioRecordingDevices(count: *mut c_int) -> *mut u32;
    pub fn SDL_GetAudioDeviceName(dev: u32) -> *const c_char;
    pub fn SDL_SetAudioStreamGain(stream: *mut c_void, gain: f32) -> bool;
    pub fn SDL_GetAudioStreamData(stream: *mut c_void, buf: *mut c_void, len: c_int) -> c_int;
    pub fn SDL_GetAudioStreamAvailable(stream: *mut c_void) -> c_int;
    pub fn SDL_free(p: *mut c_void);
    pub fn SDL_SetClipboardData(
        wanted: extern "C" fn(*mut c_void, *const c_char, *mut usize) -> *const c_void, replaced: extern "C" fn(*mut c_void), data: *mut c_void,
        mimes: *const *const c_char, count: usize,
    ) -> bool;
    pub fn SDL_ClearClipboardData() -> bool;
    pub fn SDL_GetClipboardData(mime: *const c_char, size: *mut usize) -> *mut c_void;
    pub fn SDL_GetClipboardMimeTypes(count: *mut usize) -> *mut *mut c_char;
    pub fn SDL_CreateProperties() -> u32;
    pub fn SDL_GetWindowProperties(w: *mut Window) -> u32;
    pub fn SDL_GetPointerProperty(props: u32, name: *const c_char, default: *mut c_void) -> *mut c_void;
    pub fn SDL_GetNumberProperty(props: u32, name: *const c_char, default: i64) -> i64;
    pub fn SDL_FillSurfaceRect(s: *mut Surface, r: *const Rect, colour: u32) -> bool;
    pub fn SDL_DestroyProperties(props: u32);
    pub fn SDL_SetPointerProperty(props: u32, name: *const c_char, value: *mut c_void) -> bool;
    pub fn SDL_SetStringProperty(props: u32, name: *const c_char, value: *const c_char) -> bool;
    pub fn SDL_SetNumberProperty(props: u32, name: *const c_char, value: i64) -> bool;
    pub fn SDL_SetBooleanProperty(props: u32, name: *const c_char, value: bool) -> bool;
    /// 0 opens files, 1 saves one, 2 opens folders. The callback comes later, on any thread; no list is a failure.
    pub fn SDL_ShowFileDialogWithProperties(kind: c_int, callback: extern "C" fn(*mut c_void, *const *const c_char, c_int), data: *mut c_void, props: u32);
    pub fn SDL_PutAudioStreamData(stream: *mut c_void, buf: *const c_void, len: c_int) -> bool;
    pub fn SDL_GetError() -> *const c_char;
    pub fn SDL_SetHint(name: *const c_char, value: *const c_char) -> bool;
    pub fn SDL_CreateWindow(title: *const c_char, w: c_int, h: c_int, flags: u64) -> *mut Window;
    pub fn SDL_GetWindowID(w: *mut Window) -> u32;
    pub fn SDL_SetWindowTitle(w: *mut Window, title: *const c_char) -> bool;
    pub fn SDL_SetWindowIcon(w: *mut Window, icon: *mut Surface) -> bool;
    pub fn SDL_IOFromConstMem(mem: *const c_void, size: usize) -> *mut c_void;
    pub fn SDL_LoadPNG(file: *const c_char) -> *mut Surface;
    pub fn SDL_LoadPNG_IO(src: *mut c_void, close: bool) -> *mut Surface;
    pub fn SDL_SetWindowSize(w: *mut Window, width: c_int, height: c_int) -> bool;
    pub fn SDL_SetWindowMinimumSize(w: *mut Window, width: c_int, height: c_int) -> bool;
    pub fn SDL_GetWindowSize(w: *mut Window, width: *mut c_int, height: *mut c_int) -> bool;
    pub fn SDL_GetWindowSizeInPixels(w: *mut Window, width: *mut c_int, height: *mut c_int) -> bool;
    pub fn SDL_GetWindowDisplayScale(w: *mut Window) -> f32;
    pub fn SDL_ShowWindow(w: *mut Window) -> bool;
    pub fn SDL_HideWindow(w: *mut Window) -> bool;
    pub fn SDL_RaiseWindow(w: *mut Window) -> bool;
    pub fn SDL_SetWindowFullscreen(w: *mut Window, fullscreen: bool) -> bool;
    pub fn SDL_GetPrimaryDisplay() -> u32;
    pub fn SDL_GetCurrentDisplayMode(display: u32) -> *const u8;
    pub fn SDL_GetDisplayBounds(display: u32, rect: *mut Rect) -> bool;
    pub fn SDL_GetDisplayUsableBounds(display: u32, rect: *mut Rect) -> bool;
    pub fn SDL_GetDisplayContentScale(display: u32) -> f32;
    pub fn SDL_PollEvent(e: *mut Event) -> bool;
    pub fn SDL_GetTicksNS() -> u64;
    pub fn SDL_WaitEventTimeout(e: *mut Event, ms: i32) -> bool;
    pub fn SDL_PushEvent(e: *mut Event) -> bool;
    pub fn SDL_SetWindowRelativeMouseMode(w: *mut Window, enabled: bool) -> bool;
    pub fn SDL_SetWindowMouseRect(w: *mut Window, rect: *const Rect) -> bool;
    pub fn SDL_GetCurrentVideoDriver() -> *const c_char;
    pub fn SDL_WarpMouseInWindow(w: *mut Window, x: f32, y: f32);
    pub fn SDL_ShowCursor() -> bool;
    pub fn SDL_HideCursor() -> bool;
    pub fn SDL_CreateSurfaceFrom(w: c_int, h: c_int, format: u32, pixels: *mut c_void, pitch: c_int) -> *mut Surface;
    pub fn SDL_DestroySurface(s: *mut Surface);
    pub fn SDL_CreateColorCursor(s: *mut Surface, hot_x: c_int, hot_y: c_int) -> *mut Cursor;
    pub fn SDL_SetCursor(c: *mut Cursor) -> bool;
    pub fn SDL_GetDefaultCursor() -> *mut Cursor;
    pub fn SDL_DestroyCursor(c: *mut Cursor);
    pub fn SDL_GetCursor() -> *mut Cursor;
    pub fn SDL_CreateSystemCursor(shape: u32) -> *mut Cursor;
    pub fn SDL_CursorVisible() -> bool;
    pub fn SDL_GetClipboardText() -> *mut c_char;
    pub fn SDL_SetClipboardText(text: *const c_char) -> bool;
    pub fn SDL_GetKeyFromScancode(scancode: u32, mods: u16, key_event: bool) -> u32;
    pub fn SDL_GetSystemTheme() -> u32;
    pub fn SDL_StartTextInput(w: *mut Window) -> bool;
    pub fn SDL_GetModState() -> u16;
    pub fn SDL_SetModState(mods: u16);
    pub fn SDL_CreatePopupWindow(parent: *mut Window, x: c_int, y: c_int, w: c_int, h: c_int, flags: u64) -> *mut Window;
    pub fn SDL_DestroyWindow(w: *mut Window);
    pub fn SDL_SetWindowPosition(w: *mut Window, x: c_int, y: c_int) -> bool;
    pub fn SDL_SetWindowMaximumSize(w: *mut Window, width: c_int, height: c_int) -> bool;
    pub fn SDL_SetWindowParent(w: *mut Window, parent: *mut Window) -> bool;
    pub fn SDL_SetWindowModal(w: *mut Window, modal: bool) -> bool;
    pub fn SDL_SetWindowBordered(w: *mut Window, bordered: bool) -> bool;
    pub fn SDL_SetWindowResizable(w: *mut Window, resizable: bool) -> bool;
    pub fn SDL_SetWindowShape(w: *mut Window, shape: *mut Surface) -> bool;
    pub fn SDL_SetWindowOpacity(w: *mut Window, opacity: f32) -> bool;
    pub fn SDL_GetWindowFlags(w: *mut Window) -> u64;
    pub fn SDL_MaximizeWindow(w: *mut Window) -> bool;
    pub fn SDL_MinimizeWindow(w: *mut Window) -> bool;
    pub fn SDL_RestoreWindow(w: *mut Window) -> bool;
    pub fn SDL_GetKeyboardFocus() -> *mut Window;
    pub fn SDL_GetWindowSurface(w: *mut Window) -> *mut Surface;
    pub fn SDL_UpdateWindowSurfaceRects(w: *mut Window, rects: *const Rect, n: i32) -> bool;
    pub fn SDL_SetSurfaceClipRect(s: *mut Surface, r: *const Rect) -> bool;
    pub fn SDL_ClearSurface(s: *mut Surface, r: f32, g: f32, b: f32, a: f32) -> bool;
    pub fn SDL_SetSurfaceBlendMode(s: *mut Surface, mode: u32) -> bool;
    pub fn SDL_BlitSurface(src: *mut Surface, from: *const Rect, dst: *mut Surface, to: *const Rect) -> bool;
    pub fn SDL_BlitSurfaceScaled(src: *mut Surface, from: *const Rect, dst: *mut Surface, to: *const Rect, mode: c_int) -> bool;
    pub fn SDL_GL_SetAttribute(attr: c_int, value: c_int) -> bool;
    pub fn SDL_GL_ResetAttributes();
    pub fn SDL_GL_CreateContext(w: *mut Window) -> GlContext;
    pub fn SDL_GL_MakeCurrent(w: *mut Window, ctx: GlContext) -> bool;
    pub fn SDL_GL_GetCurrentContext() -> GlContext;
    pub fn SDL_EGL_GetCurrentDisplay() -> *mut c_void;
    pub fn SDL_EGL_GetProcAddress(name: *const c_char) -> *mut c_void;
    pub fn SDL_EGL_GetWindowSurface(w: *mut Window) -> *mut c_void;
    pub fn SDL_GL_SetSwapInterval(interval: c_int) -> bool;
    pub fn SDL_GL_SwapWindow(w: *mut Window) -> bool;
    pub fn SDL_GL_GetProcAddress(name: *const c_char) -> *mut c_void;
}

pub fn error() -> String {
    unsafe { std::ffi::CStr::from_ptr(SDL_GetError()) }.to_string_lossy().into_owned()
}
