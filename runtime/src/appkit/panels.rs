//! Dialogs that macOS brings along: alerts and the colour panel (drawn here), and the file panels, which are the desktop's own
//! (SDL asks its portal, or zenity).

use super::desk::modal_while;
use super::*;
use crate::objc::collections::{array, items};
use crate::objc::reflect::{get, set, set_object};
use crate::overlay::{self, Brush, Rgba};
use std::ffi::{c_char, c_void};

const TEXT: f64 = 13.0;
const PAD: f64 = 20.0;
const BUTTON: f64 = 30.0;

struct Button {
    text: String,
    x: f64,
    wide: f64,
}
enum Kind {
    /// The message, then the explanation, broken into lines.
    Alert(Vec<String>, Vec<String>),
    Colour(Picker),
}
struct Dialog {
    owner: Id,
    sdl: *mut sdl::Window,
    number: u32,
    wide: f64,
    high: f64,
    kind: Kind,
    /// From the right to the left: the first is the usual answer.
    buttons: Vec<Button>,
    /// The button that Esc presses.
    escape: Option<usize>,
    lit: Option<usize>,
    focus: usize,
    answer: Option<usize>,
}
/// Main thread only, like all of AppKit.
fn dialogs() -> &'static mut Vec<Dialog> {
    static mut DIALOGS: Vec<Dialog> = Vec::new();
    #[allow(static_mut_refs)]
    unsafe {
        &mut DIALOGS
    }
}
fn of(owner: Id) -> Option<&'static mut Dialog> {
    dialogs().iter_mut().find(|d| d.owner == owner)
}

/// Ground, text, dim text, plain button, marked button.
fn colours() -> [Rgba; 5] {
    let blue = [0.21, 0.45, 0.84, 1.0];
    if dark_mode() {
        [[0.16, 0.16, 0.17, 1.0], [0.95, 0.95, 0.95, 1.0], [0.95, 0.95, 0.95, 0.72], [1.0, 1.0, 1.0, 0.12], blue]
    } else {
        [[0.96, 0.96, 0.97, 1.0], [0.08, 0.08, 0.08, 1.0], [0.08, 0.08, 0.08, 0.72], [0.0, 0.0, 0.0, 0.10], blue]
    }
}
/// Breaks a text into lines no wider than `wide`.
fn wrap(brush: &Brush, text: &str, wide: f64) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let mut line = String::new();
        for word in paragraph.split(' ') {
            let longer = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
            if !line.is_empty() && brush.width(&longer) > wide {
                lines.push(std::mem::replace(&mut line, word.to_owned()));
            } else {
                line = longer;
            }
            // A word (a path, a link) that is too long by itself.
            while brush.width(&line) > wide {
                let mut cut = line.len();
                while cut > 1 && (!line.is_char_boundary(cut) || brush.width(&line[..cut]) > wide) {
                    cut -= 1;
                }
                let rest = line.split_off(cut);
                lines.push(std::mem::replace(&mut line, rest));
            }
        }
        lines.push(line);
    }
    lines
}

fn open(owner: Id, title: &str, kind: Kind, wide: f64, buttons: &[String], escape: Option<usize>) {
    msg0(class_named("NSApplication").unwrap() as Id, sel("sharedApplication")); // a small helper program may have none yet
    let high = PAD * 2.0 + BUTTON + match &kind {
        Kind::Alert(message, info) => (message.len() + info.len()) as f64 * 19.0 + if info.is_empty() { 14.0 } else { 24.0 },
        Kind::Colour(_) => SQUARE.3 + 62.0,
    };
    let mut right = wide - PAD;
    let buttons = overlay::draw(1, 1, 1.0, TEXT, |brush| buttons.iter().map(|text| {
        let w = (brush.width(text) + 32.0).max(84.0).ceil();
        right -= w + 10.0;
        Button { text: text.clone(), x: right + 10.0, wide: w }
    }).collect::<Vec<_>>()).map_or(Vec::new(), |d| d.1);
    let k = point_scale();
    let name = CString::new(title.replace('\0', "")).unwrap();
    unsafe {
        let win = sdl::SDL_CreateWindow(name.as_ptr(), (wide * k) as i32, (high * k) as i32, sdl::WINDOW_HIGH_PIXEL_DENSITY);
        if win.is_null() {
            eprintln!("starlight-rt: dialog: {}", sdl::error());
            return;
        }
        set_icon(win);
        let parent = app().key_window;
        if parent != 0 && !w(parent).sdl.is_null() {
            sdl::SDL_SetWindowParent(win, w(parent).sdl);
        }
        let number = sdl::SDL_GetWindowID(win);
        dialogs().push(Dialog { owner, sdl: win, number, wide, high, kind, buttons, escape, lit: None, focus: 0, answer: None });
    }
    paint(dialogs().last().unwrap());
}
fn close(owner: Id) {
    if let Some(i) = dialogs().iter().position(|d| d.owner == owner) {
        unsafe { sdl::SDL_DestroyWindow(dialogs().remove(i).sdl) };
    }
}

fn paint(d: &Dialog) {
    let [ground, ink, dim, plain, mark] = colours();
    desk::paint_popup(d.sdl, d.wide, TEXT, |brush| {
        brush.block(0.0, 0.0, d.wide, d.high, 0.0, ground);
        match &d.kind {
            Kind::Alert(message, info) => {
                let mut y = PAD + TEXT;
                for (i, line) in message.iter().chain(info).enumerate() {
                    if i == message.len() {
                        y += 10.0;
                    }
                    if i < message.len() {
                        brush.text(PAD + 0.4, y, line, ink); // twice, a little apart: bold
                    }
                    brush.text(PAD, y, line, if i < message.len() { ink } else { dim });
                    y += 19.0;
                }
            }
            Kind::Colour(p) => p.paint(brush, ink, plain),
        }
        let top = d.high - PAD - BUTTON;
        for (i, b) in d.buttons.iter().enumerate() {
            let main = i == d.focus;
            brush.block(b.x, top, b.wide, BUTTON, 6.0, if main { mark } else { plain });
            if d.lit == Some(i) {
                brush.block(b.x, top, b.wide, BUTTON, 6.0, plain);
            }
            brush.text(b.x + (b.wide - brush.width(&b.text)) / 2.0, top + BUTTON / 2.0 + TEXT * 0.34, &b.text, if main { [1.0; 4] } else { ink });
        }
    });
}

/// Input for a dialog of ours.
pub fn handle(e: &sdl::Event) -> bool {
    let Some(d) = dialogs().iter_mut().find(|d| d.number == e.u32(16)) else { return false };
    let k = point_scale();
    let (x, y) = (f64::from(e.f32(28)) / k, f64::from(e.f32(32)) / k);
    let button_at = |d: &Dialog| {
        let top = d.high - PAD - BUTTON;
        (y >= top && y < top + BUTTON).then(|| d.buttons.iter().position(|b| x >= b.x && x < b.x + b.wide)).flatten()
    };
    let mut pressed = None;
    match e.kind() {
        sdl::EVENT_MOUSE_MOTION => {
            d.lit = button_at(d);
            if let Kind::Colour(p) = &mut d.kind
                && p.drag(x, y)
            {
                tell_colour(d.owner);
            }
        }
        sdl::EVENT_MOUSE_BUTTON_DOWN => {
            if let Kind::Colour(p) = &mut d.kind {
                p.held = Picker::part(x, y, p.alpha_shown);
                if p.drag(x, y) {
                    tell_colour(d.owner);
                }
            }
        }
        sdl::EVENT_MOUSE_BUTTON_UP => {
            if let Kind::Colour(p) = &mut d.kind
                && p.held.take().is_some()
            {
                return true;
            }
            pressed = button_at(d);
        }
        sdl::EVENT_KEY_DOWN => match e.u32(24) {
            40 | 88 | 44 => pressed = Some(d.focus),
            41 => pressed = d.escape,
            43 | 80 => d.focus = (d.focus + 1) % d.buttons.len().max(1),
            79 => d.focus = (d.focus + d.buttons.len() - 1) % d.buttons.len().max(1),
            code => {
                if let Kind::Colour(p) = &mut d.kind
                    && p.typed(code)
                {
                    tell_colour(d.owner);
                }
            }
        },
        sdl::EVENT_WINDOW_CLOSE_REQUESTED => pressed = d.escape,
        sdl::EVENT_WINDOW_FOCUS_LOST | sdl::EVENT_WINDOW_FOCUS_GAINED => return false,
        _ => (),
    }
    let (owner, picker) = (d.owner, matches!(d.kind, Kind::Colour(_)));
    if pressed.is_some() {
        d.answer = pressed;
    } else {
        paint(d);
    }
    if let Some(i) = pressed.filter(|_| picker) {
        colour_done(owner, i == 0);
    }
    true
}

// ---- alerts --------------------------------------------------------------------------------------

/// Shows a question and waits for the answer: the number of the button.
fn ask(owner: Id, message: &str, info: &str, buttons: &[String], escape: Option<usize>) -> usize {
    let wide = 440.0;
    let lines = overlay::draw(1, 1, 1.0, TEXT, |brush| (wrap(brush, message, wide - 2.0 * PAD), wrap(brush, info, wide - 2.0 * PAD)));
    let (message, info) = lines.map_or((Vec::new(), Vec::new()), |l| l.1);
    open(owner, &menubar::program_name(), Kind::Alert(message, info), wide, buttons, escape);
    modal_while(owner, || of(owner).is_some_and(|d| d.answer.is_none()));
    let answer = of(owner).and_then(|d| d.answer).unwrap_or(0);
    close(owner);
    answer
}
fn text(this: Id, name: &str) -> String {
    let t = get(this, sel(name));
    if t == 0 { String::new() } else { string(t) }
}
fn alert_buttons(this: Id) -> Vec<Id> {
    let list = get(this, sel("buttons"));
    if list == 0 { Vec::new() } else { items(list).clone() }
}
extern "C" fn alert_add_button(this: Id, _: Sel, title: Id) -> Id {
    let button = new_of("NSButton");
    set_object(button, sel("setTitle:"), title);
    let mut all = alert_buttons(this);
    all.iter().for_each(|&b| { retain(b); });
    all.push(button);
    let list = array(all);
    set_object(this, sel("setButtons:"), list);
    release(list);
    button
}
/// NSAlertFirstButtonReturn (1000) and on, or the tag that a button was given.
extern "C" fn alert_run(this: Id, _: Sel) -> isize {
    let buttons = alert_buttons(this);
    let names: Vec<String> = if buttons.is_empty() { vec!["OK".into()] } else { buttons.iter().map(|&b| text(b, "title")).collect() };
    let escape = buttons.iter().position(|&b| text(b, "keyEquivalent") == "\u{1b}")
        .or_else(|| names.iter().position(|n| n == "Cancel")).or((names.len() == 1).then_some(0));
    let answer = ask(this, &text(this, "messageText"), &text(this, "informativeText"), &names, escape);
    let tag = buttons.get(answer).map_or(0, |&b| get(b, sel("tag")));
    if tag != 0 { tag as isize } else { 1000 + answer as isize }
}
/// A sheet: here the answer is waited for like that of any other alert, and told afterwards.
extern "C" fn alert_sheet(this: Id, cmd: Sel, _window: Id, block: Id) {
    let answer = alert_run(this, cmd);
    call(block, answer);
}
fn call(block: Id, answer: isize) {
    if block != 0 {
        let f: extern "C" fn(Id, isize) = unsafe { std::mem::transmute(*((block + 16) as *const usize)) };
        f(block, answer);
    }
}
extern "C" fn alert_with_error(cls: Id, _: Sel, error: Id) -> Id {
    let alert = autorelease(msg0(msg0(cls, sel("alloc")), sel("init")));
    set_object(alert, sel("setMessageText:"), msg0(error, sel("localizedDescription")));
    alert
}

// ---- file panels ---------------------------------------------------------------------------------

/// A file panel while the desktop shows it, and what was chosen.
#[derive(Default)]
struct Files {
    /// Counts the times it was shown: an answer to an earlier showing is dropped.
    turn: usize,
    pending: bool,
    chosen: Vec<String>,
    /// The completion handler, when nobody waits.
    block: Id,
    /// Names and patterns, kept until the answer because SDL only borrows them.
    names: Vec<(CString, CString)>,
    list: Vec<[*const c_char; 2]>,
}
fn files(this: Id) -> &'static mut Files {
    if state::<Files>(this).is_none() {
        set_state(this, Files::default());
    }
    state::<Files>(this).unwrap()
}
struct Answer {
    panel: Id,
    turn: usize,
    files: Option<Vec<String>>,
    filter: i32,
}
/// SDL's callback, on any thread.
extern "C" fn answered(answer: *mut c_void, list: *const *const c_char, filter: i32) {
    let mut a = unsafe { Box::from_raw(answer.cast::<Answer>()) };
    a.filter = filter;
    a.files = (!list.is_null()).then(|| unsafe {
        (0..).map(|i| *list.add(i)).take_while(|p| !p.is_null()).map(|p| std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()).collect()
    });
    if a.files.is_none() {
        eprintln!("starlight-rt: file dialog: {}", sdl::error());
    }
    crate::shims::dispatch::submit(crate::shims::dispatch::main_queue(), (Box::into_raw(a) as usize, take_answer));
    runloop::wake_main();
}
/// The name filters: Qt's own list in the accessory view ("Places (*.rbxl *.rbxlx)"), else the allowed types.
fn filters(this: Id) -> (Vec<(String, String)>, Id) {
    let accessory = get(this, sel("accessoryView"));
    let popup = if accessory == 0 { 0 } else {
        v(accessory).subviews.iter().copied().find(|&x| crate::objc::class_name(isa(x)).contains("PopUpButton")).unwrap_or(0)
    };
    if popup != 0 {
        return (titles(popup).iter().map(|&t| name_filter(&string(t))).collect(), popup);
    }
    let types = [get(this, sel("allowedFileTypes")), get(this, sel("allowedContentTypes"))].into_iter().filter(|&l| l != 0).flat_map(|l| items(l).clone());
    let patterns: Vec<String> = types.map(|t| pattern(&string(t))).filter(|p| !p.is_empty()).collect();
    (if patterns.is_empty() { Vec::new() } else { vec![(patterns.join(", ").replace(';', ", "), patterns.join(";"))] }, 0)
}
/// The file name extensions of a type: an extension already, or one of Apple's names for a family of them.
fn pattern(kind: &str) -> String {
    match kind {
        k if k.contains("Movie") || k == "public.movie" => "mp4;mov;m4v;webm;mkv;avi".into(),
        k if k.contains("Image") || k == "public.image" => "png;jpg;jpeg;bmp;tga;gif;webp".into(),
        k if k.contains("Audio") || k == "public.audio" => "mp3;ogg;wav;flac;m4a".into(),
        k if k.starts_with("UTType") || k.starts_with("kUTType") || k.contains("Data") => String::new(),
        k => k.rsplit('.').next().unwrap_or(k).to_owned(),
    }
}
/// "Places (*.rbxl *.rbxlx)" as SDL wants it: the name, and "rbxl;rbxlx" ("*" for everything).
fn name_filter(text: &str) -> (String, String) {
    let inside = text.rsplit_once('(').and_then(|(_, rest)| rest.split_once(')')).map_or(text, |x| x.0);
    let all: Vec<&str> = inside.split([' ', ';']).filter_map(|p| p.strip_prefix("*.")).collect();
    let usable = !all.is_empty() && all.iter().all(|p| p.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)));
    (text.to_owned(), if usable { all.join(";") } else { "*".into() })
}

fn show(this: Id, block: Id) {
    let is_open = crate::objc::class_name(isa(this)).contains("Open");
    let yes = |name: &str| get(this, sel(name)) & 0xFF != 0;
    let kind = if !is_open { 1 } else if yes("canChooseDirectories") && !yes("canChooseFiles") { 2 } else { 0 };
    let folder = get(this, sel("directoryURL"));
    let folder = if folder == 0 { std::env::var("HOME").unwrap_or_default() } else { string(msg0(folder, sel("path"))) };
    let name = text(this, "nameFieldStringValue");
    let place = if name.is_empty() || kind != 1 { format!("{}/", folder.trim_end_matches('/')) } else { format!("{}/{name}", folder.trim_end_matches('/')) };
    let f = files(this);
    f.turn += 1;
    f.pending = true;
    f.block = if block == 0 { 0 } else { crate::objc::foundation::block_copy(block) };
    let c = |s: String| CString::new(s.replace('\0', "")).unwrap();
    f.names = filters(this).0.into_iter().map(|(n, p)| (c(n), c(p))).collect();
    f.list = f.names.iter().map(|(n, p)| [n.as_ptr(), p.as_ptr()]).collect();
    let answer = Box::into_raw(Box::new(Answer { panel: retain(this), turn: f.turn, files: None, filter: -1 }));
    let parent = app().key_window;
    unsafe {
        let props = sdl::SDL_CreateProperties();
        if !f.list.is_empty() && kind != 2 {
            sdl::SDL_SetPointerProperty(props, c"SDL.filedialog.filters".as_ptr(), f.list.as_ptr() as *mut c_void);
            sdl::SDL_SetNumberProperty(props, c"SDL.filedialog.nfilters".as_ptr(), f.list.len() as i64);
        }
        if parent != 0 {
            sdl::SDL_SetPointerProperty(props, c"SDL.filedialog.window".as_ptr(), w(parent).sdl.cast());
        }
        sdl::SDL_SetStringProperty(props, c"SDL.filedialog.location".as_ptr(), c(place).as_ptr());
        sdl::SDL_SetBooleanProperty(props, c"SDL.filedialog.many".as_ptr(), yes("allowsMultipleSelection"));
        for (key, name) in [(c"SDL.filedialog.title", "title"), (c"SDL.filedialog.accept", "prompt")] {
            let t = text(this, name);
            if !t.is_empty() {
                sdl::SDL_SetStringProperty(props, key.as_ptr(), c(t).as_ptr());
            }
        }
        sdl::SDL_ShowFileDialogWithProperties(kind, answered, answer.cast(), props);
        sdl::SDL_DestroyProperties(props);
    }
}
/// The answer, on the main thread.
extern "C" fn take_answer(answer: usize) {
    let a = unsafe { Box::from_raw(answer as *mut Answer) };
    let this = a.panel;
    let f = files(this);
    if a.turn == f.turn && f.pending {
        if a.files.is_none() {
            ask(new_of("NSObject"), "The file dialog did not open.", "Starlight uses your desktop's own file dialog. It needs xdg-desktop-portal with a backend for your desktop, or zenity.", &["OK".into()], Some(0));
        }
        let mut chosen = a.files.unwrap_or_default();
        let (all, popup) = filters(this);
        if popup != 0 && a.filter >= 0 && (a.filter as usize) < all.len() {
            msg1(popup, sel("selectItemAtIndex:"), a.filter as usize);
            let (target, action) = (get(popup, sel("target")), get(popup, sel("action")));
            if target != 0 && action != 0 {
                msg1(target, action, popup);
            }
        }
        if !crate::objc::class_name(isa(this)).contains("Open")
            && let Some(path) = chosen.first_mut()
        {
            // macOS adds the extension; the desktop's dialog asked about the name as it was typed only.
            let allowed = all.get(a.filter.max(0) as usize).map_or("*", |f| f.1.as_str());
            if let Some(longer) = with_extension(path, allowed) {
                let exists = std::path::Path::new(&longer).exists();
                *path = longer;
                if exists {
                    let name = path.rsplit('/').next().unwrap_or(path);
                    let question = format!("\u{201c}{name}\u{201d} already exists. Do you want to replace it?");
                    if ask(new_of("NSObject"), &question, "", &["Replace".into(), "Cancel".into()], Some(1)) != 0 {
                        let block = std::mem::take(&mut f.block);
                        show(this, block);
                        return release(this);
                    }
                }
            }
        }
        f.chosen = chosen;
        f.pending = false;
        let block = std::mem::take(&mut f.block);
        call(block, !files(this).chosen.is_empty() as isize);
        if block != 0 {
            crate::objc::foundation::block_release(block);
        }
    }
    release(this);
}
/// The path with the first allowed extension, when it has none of them.
fn with_extension(path: &str, allowed: &str) -> Option<String> {
    let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    let fits = allowed == "*" || allowed.is_empty() || allowed.split(';').any(|e| name.ends_with(&format!(".{}", e.to_lowercase())));
    (!fits).then(|| format!("{path}.{}", allowed.split(';').next().unwrap_or_default()))
}
extern "C" fn panel_new(cls: Id, _: Sel) -> Id {
    let p = autorelease(msg0(msg0(cls, sel("alloc")), sel("init")));
    set(p, sel("canChooseFiles"), 1);
    set(p, sel("canCreateDirectories"), 1);
    p
}
extern "C" fn panel_run(this: Id, _: Sel) -> isize {
    retain(this);
    show(this, 0);
    modal_while(this, || files(this).pending);
    let f = files(this);
    f.pending = false;
    let ok = !f.chosen.is_empty();
    release(this);
    ok as isize
}
extern "C" fn panel_begin(this: Id, _: Sel, block: Id) {
    show(this, block);
}
extern "C" fn panel_sheet(this: Id, _: Sel, _window: Id, block: Id) {
    show(this, block);
}
extern "C" fn panel_close(this: Id, _: Sel) {
    files(this).pending = false;
}
extern "C" fn panel_visible(this: Id, _: Sel) -> bool {
    files(this).pending
}
extern "C" fn panel_url(this: Id, _: Sel) -> Id {
    files(this).chosen.first().map_or(0, |p| autorelease(crate::objc::system::file_url(p)))
}
extern "C" fn panel_urls(this: Id, _: Sel) -> Id {
    autorelease(array(files(this).chosen.iter().map(|p| crate::objc::system::file_url(p)).collect()))
}
extern "C" fn nothing(_this: Id, _: Sel) {}
/// Also what the controls hear that nobody draws (the labels in a file panel).
extern "C" fn font_size(_this: Id, _: Sel) -> f64 {
    TEXT
}
extern "C" fn nil(_this: Id, _: Sel) -> Id {
    0
}

// ---- a list of choices (Qt's filter list in the file panel) ------------------------------------------

fn titles(popup: Id) -> Vec<Id> {
    let list = get(popup, sel("itemTitles"));
    if list == 0 { Vec::new() } else { items(list).clone() }
}
extern "C" fn popup_add(this: Id, _: Sel, title: Id) {
    let mut all = titles(this);
    all.push(title);
    all.iter().for_each(|&t| { retain(t); });
    let list = array(all);
    set_object(this, sel("setItemTitles:"), list);
    release(list);
}
extern "C" fn popup_clear(this: Id, _: Sel) {
    set_object(this, sel("setItemTitles:"), 0);
    set(this, sel("indexOfSelectedItem"), 0);
}
extern "C" fn popup_select(this: Id, _: Sel, at: usize) {
    set(this, sel("indexOfSelectedItem"), at);
}
extern "C" fn popup_selected(this: Id, _: Sel) -> isize {
    if titles(this).is_empty() { -1 } else { get(this, sel("indexOfSelectedItem")) as isize }
}
extern "C" fn popup_init(this: Id, _: Sel, frame: Rect, _pulls_down: bool) -> Id {
    view_init_frame(this, sel("initWithFrame:"), frame)
}

// ---- the colour panel ------------------------------------------------------------------------------

/// The square of saturation and brightness: x, y, width, height. The hue and the opacity stand to the right of it.
const SQUARE: (f64, f64, f64, f64) = (PAD, PAD, 250.0, 180.0);
const HUE_X: f64 = 286.0;
const ALPHA_X: f64 = 318.0;
const BAR: f64 = 20.0;

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Square,
    Hue,
    Alpha,
}
struct Picker {
    /// Hue, saturation, brightness and opacity, 0 to 1.
    hsva: [f64; 4],
    alpha_shown: bool,
    held: Option<Part>,
    hex: String,
}
fn rgb_of([h, s, v, a]: [f64; 4]) -> [f64; 4] {
    let part = |n: f64| {
        let k = (n + h * 6.0) % 6.0;
        v - v * s * k.min(4.0 - k).clamp(0.0, 1.0)
    };
    [part(5.0), part(3.0), part(1.0), a]
}
fn hsv_of([r, g, b, a]: [f64; 4]) -> [f64; 4] {
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    let h = if d == 0.0 { 0.0 } else if max == r { ((g - b) / d).rem_euclid(6.0) } else if max == g { (b - r) / d + 2.0 } else { (r - g) / d + 4.0 };
    [h / 6.0, if max == 0.0 { 0.0 } else { d / max }, max, a]
}
fn hex_of(rgb: [f64; 4]) -> String {
    rgb[..3].iter().map(|v| format!("{:02X}", (v * 255.0).round() as u8)).collect()
}
impl Picker {
    fn part(x: f64, y: f64, alpha: bool) -> Option<Part> {
        let (left, top, wide, high) = SQUARE;
        let inside = |x0: f64, w: f64| x >= x0 && x <= x0 + w && y >= top && y <= top + high;
        if inside(left, wide) { Some(Part::Square) } else if inside(HUE_X, BAR) { Some(Part::Hue) } else if alpha && inside(ALPHA_X, BAR) { Some(Part::Alpha) } else { None }
    }
    /// The pointer moved while a part is held; whether the colour changed.
    fn drag(&mut self, x: f64, y: f64) -> bool {
        let (left, top, wide, high) = SQUARE;
        let (across, down) = (((x - left) / wide).clamp(0.0, 1.0), ((y - top) / high).clamp(0.0, 1.0));
        match self.held {
            Some(Part::Square) => (self.hsva[1], self.hsva[2]) = (across, 1.0 - down),
            Some(Part::Hue) => self.hsva[0] = down.min(0.9999),
            Some(Part::Alpha) => self.hsva[3] = 1.0 - down,
            None => return false,
        }
        self.hex = hex_of(rgb_of(self.hsva));
        true
    }
    /// Digits of the colour's number (USB codes of 0-9, a-f and Backspace).
    fn typed(&mut self, code: u32) -> bool {
        match code {
            42 => { self.hex.pop(); }
            4..=9 | 30..=39 | 89..=98 => {
                if self.hex.len() >= 6 {
                    self.hex.clear();
                }
                self.hex.push(match code { 4..=9 => b"ABCDEF"[code as usize - 4], 30..=39 => b"1234567890"[code as usize - 30], _ => b"1234567890"[code as usize - 89] } as char);
            }
            _ => return false,
        }
        let Some(rgb) = (self.hex.len() == 6).then(|| u32::from_str_radix(&self.hex, 16).ok()).flatten() else { return false };
        let part = |shift: u32| f64::from(rgb >> shift & 0xFF) / 255.0;
        self.hsva = hsv_of([part(16), part(8), part(0), self.hsva[3]]);
        true
    }
    fn paint(&self, brush: &Brush, ink: Rgba, plain: Rgba) {
        let (left, top, wide, high) = SQUARE;
        const CELL: f64 = 5.0;
        for row in 0..(high / CELL) as usize {
            for column in 0..(wide / CELL) as usize {
                let (x, y) = (column as f64 * CELL, row as f64 * CELL);
                brush.block(left + x, top + y, CELL, CELL, 0.0, rgb_of([self.hsva[0], x / (wide - CELL), 1.0 - y / (high - CELL), 1.0]));
            }
        }
        let now = rgb_of(self.hsva);
        for row in 0..(high / CELL) as usize {
            let y = row as f64 * CELL;
            brush.block(HUE_X, top + y, BAR, CELL, 0.0, rgb_of([y / high, 1.0, 1.0, 1.0]));
            if self.alpha_shown {
                brush.block(ALPHA_X, top + y, BAR, CELL, 0.0, [now[0], now[1], now[2], 1.0 - y / (high - CELL)]);
            }
        }
        let marks = [(HUE_X, self.hsva[0]), (ALPHA_X, 1.0 - self.hsva[3])];
        for (x, at) in &marks[..1 + self.alpha_shown as usize] {
            let y = top + at * high;
            brush.line(&[(x - 3.0, y), (x + BAR + 3.0, y)], 2.0, ink);
        }
        let (x, y) = (left + self.hsva[1] * wide, top + (1.0 - self.hsva[2]) * high);
        for (r, c) in [(6.0, [0.0, 0.0, 0.0, 1.0]), (5.0, [1.0; 4]), (3.5, [now[0], now[1], now[2], 1.0])] {
            brush.block(x - r, y - r, 2.0 * r, 2.0 * r, r, c);
        }
        let below = top + high + 16.0;
        brush.block(left, below, 60.0, 28.0, 5.0, now);
        brush.block(left + 72.0, below, 100.0, 28.0, 5.0, plain);
        brush.text(left + 82.0, below + 18.5, &format!("#{}", self.hex), ink);
    }
}
extern "C" fn colour_shared(_cls: Id, _: Sel) -> Id {
    static PANEL: AtomicUsize = AtomicUsize::new(0);
    if PANEL.load(Acquire) == 0 {
        PANEL.store(new_of("NSColorPanel"), Release);
    }
    PANEL.load(Acquire)
}
fn is_colour_panel(this: Id) -> bool {
    this != 0 && crate::objc::class_name(isa(this)) == "NSColorPanel"
}
fn colour_now(this: Id) -> [f64; 4] {
    let c = get(this, sel("color"));
    if c == 0 { [1.0; 4] } else { qt::rgba(c) }
}
extern "C" fn colour_get(this: Id, _: Sel) -> Id {
    let c = get(this, sel("color"));
    if c != 0 { c } else { qt::color([1.0; 4]) }
}
extern "C" fn colour_set(this: Id, cmd: Sel, colour: Id) {
    set_object(this, cmd, colour);
    if let Some(d) = of(this) {
        if let Kind::Colour(p) = &mut d.kind
            && hex_of(rgb_of(p.hsva)) != hex_of(colour_now(this))
        {
            p.hsva = hsv_of(colour_now(this));
            p.hex = hex_of(colour_now(this));
        }
        paint(d);
    }
}
/// The picker's colour is the panel's: whoever listens hears of it.
fn tell_colour(this: Id) {
    if let Some(Dialog { kind: Kind::Colour(p), .. }) = of(this) {
        set_object(this, sel("setColor:"), qt::color(rgb_of(p.hsva)));
        let note = msg_n(class_named("NSNotification").unwrap() as Id, sel("notificationWithName:object:userInfo:"), &[s("NSColorPanelColorDidChangeNotification"), this, 0]);
        msg1(msg0(class_named("NSNotificationCenter").unwrap() as Id, sel("defaultCenter")), sel("postNotification:"), note);
    }
}
extern "C" fn colour_show(this: Id, _: Sel, _sender: Id) {
    if of(this).is_none() {
        let (rgb, alpha_shown) = (colour_now(this), get(this, sel("showsAlpha")) & 0xFF != 0);
        let picker = Picker { hsva: hsv_of(rgb), alpha_shown, held: None, hex: hex_of(rgb) };
        open(this, "Colour", Kind::Colour(picker), if alpha_shown { 358.0 } else { 326.0 }, &["OK".into(), "Cancel".into()], Some(1));
    }
}
extern "C" fn colour_close(this: Id, _: Sel) {
    close(this);
}
extern "C" fn colour_visible(this: Id, _: Sel) -> bool {
    of(this).is_some()
}
/// Presses the button that the program put into the panel for this (Qt does), else just closes.
fn colour_done(this: Id, ok: bool) {
    let content = get(this, sel("contentView"));
    let name = sel(if ok { "okButton" } else { "cancelButton" });
    let button = if content != 0 && responds(isa(content), name) { msg0(content, name) } else { 0 };
    let (target, action) = if button != 0 { (get(button, sel("target")), get(button, sel("action"))) } else { (0, 0) };
    if target != 0 && action != 0 {
        msg0(target, action);
    }
    close(this);
}
/// runModalForWindow: with the colour panel, which is no window of AppKit's here.
pub fn run_modal(window: Id) -> Option<isize> {
    is_colour_panel(window).then(|| {
        colour_show(window, 0, 0);
        let answer = modal_while(window, || of(window).is_some());
        close(window);
        answer
    })
}

pub fn define() {
    let object = class_named("NSObject");
    macro_rules! m {
        ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] };
    }
    desk::override_methods("NSControl", m! { "cell" => nil }, &[]);
    define_class("NSFont", object, 8, &[], m! { "systemFontOfSize:" => nil, "systemFontSizeForControlSize:" => font_size, "systemFontSize" => font_size, "smallSystemFontSize" => font_size });
    define_class("NSTextInputContext", object, 8, &[], m! { "currentInputContext" => nil });
    define_class("NSAlert", object, 8, m! {
        "addButtonWithTitle:" => alert_add_button, "runModal" => alert_run, "beginSheetModalForWindow:completionHandler:" => alert_sheet,
        "layout" => nothing, "window" => nil,
    }, m! { "alertWithError:" => alert_with_error });
    desk::plain_objects("NSAlert", &["messageText", "informativeText", "icon", "accessoryView", "buttons", "delegate"]);
    desk::plain("NSAlert", &["alertStyle", "showsHelp", "showsSuppressionButton"]);
    let save = define_class("NSSavePanel", object, 8, m! {
        "runModal" => panel_run, "beginWithCompletionHandler:" => panel_begin, "beginSheetModalForWindow:completionHandler:" => panel_sheet,
        "URL" => panel_url, "close" => panel_close, "orderOut:" => panel_close, "cancel:" => panel_close, "isVisible" => panel_visible, "isSheet" => nil,
        "validateVisibleColumns" => nothing, "makeKeyAndOrderFront:" => nothing,
    }, m! { "savePanel" => panel_new });
    desk::plain_objects("NSSavePanel", &["directoryURL", "nameFieldStringValue", "nameFieldLabel", "title", "message", "prompt", "accessoryView", "allowedFileTypes", "allowedContentTypes", "delegate"]);
    desk::plain("NSSavePanel", &["level", "canCreateDirectories", "canSelectHiddenExtension", "extensionHidden", "treatsFilePackagesAsDirectories", "allowsOtherFileTypes", "showsHiddenFiles", "showsTagField"]);
    define_class("NSOpenPanel", Some(save), 8, m! { "URLs" => panel_urls }, m! { "openPanel" => panel_new });
    desk::plain("NSOpenPanel", &["canChooseFiles", "canChooseDirectories", "allowsMultipleSelection", "resolvesAliases", "accessoryViewDisclosed"]);
    define_class("NSPopUpButton", class_named("NSButton"), 8, m! {
        "initWithFrame:pullsDown:" => popup_init, "addItemWithTitle:" => popup_add, "removeAllItems" => popup_clear,
        "selectItemAtIndex:" => popup_select, "indexOfSelectedItem" => popup_selected,
    }, &[]);
    desk::plain_objects("NSPopUpButton", &["itemTitles"]);
    define_class("NSColorPanel", object, 8, m! {
        "color" => colour_get, "setColor:" => colour_set, "makeKeyAndOrderFront:" => colour_show, "orderFront:" => colour_show, "close" => colour_close,
        "orderOut:" => colour_close, "isVisible" => colour_visible,
    }, m! { "sharedColorPanel" => colour_shared });
    desk::plain_objects("NSColorPanel", &["contentView", "delegate", "accessoryView", "defaultButtonCell"]);
    desk::plain("NSColorPanel", &["showsAlpha", "restorable", "continuous", "level", "styleMask", "hidesOnDeactivate"]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_and_extensions() {
        assert_eq!(name_filter("Places (*.rbxl *.rbxlx)"), ("Places (*.rbxl *.rbxlx)".into(), "rbxl;rbxlx".into()));
        assert_eq!(name_filter("All files (*)").1, "*");
        assert_eq!(with_extension("/a/b", "rbxl;rbxlx").as_deref(), Some("/a/b.rbxl"));
        assert_eq!(with_extension("/a.x/b.RBXLX", "rbxl;rbxlx"), None);
        assert_eq!(with_extension("/a/b", "*"), None);
    }
    #[test]
    fn colours_there_and_back() {
        for hex in ["FF8000", "123456", "00FFAA", "808080", "000000", "FFFFFF", "0A0AFF"] {
            let n = u32::from_str_radix(hex, 16).unwrap();
            let rgb = [16, 8, 0].map(|s| f64::from(n >> s & 0xFF) / 255.0);
            assert_eq!(hex_of(rgb_of(hsv_of([rgb[0], rgb[1], rgb[2], 1.0]))), hex);
        }
    }
}
