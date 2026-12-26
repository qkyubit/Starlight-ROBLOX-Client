//! Carbon's pasteboards, which Qt uses for the clipboard and for drags, and the drags themselves. The clipboard is the
//! desktop's (SDL): what other programs offer appears as Mac flavours, and flavours only a Mac program knows go out under
//! names of our own, so that two Studio windows, each a process of its own, can copy from one another.

use super::desk::{next_event, override_methods, view_at};
use super::*;
use crate::objc::collections::{array, bytes_of, data, items};
use crate::objc::reflect::{get, set};
use std::ffi::{CStr, c_char, c_void};
use std::sync::Mutex;

/// Asks the program for something it promised: it answers with `put`.
type Keeper = extern "C" fn(Id, usize, Id, usize) -> i32;
struct Item {
    id: usize,
    /// No bytes: promised only, by the program or by the desktop.
    flavours: Vec<(String, Option<Vec<u8>>)>,
}
#[derive(Default)]
struct Board {
    name: String,
    items: Vec<Item>,
    keeper: Option<(Keeper, usize)>,
}
const CLIPBOARD: &str = "com.apple.pasteboard.clipboard";
const DRAG: &str = "NSPasteboardNameDrag";
const NO_FLAVOUR: i32 = -25133;
const NO_ITEM: i32 = -25132;

/// Whether the program itself filled the clipboard last, and whether the desktop has not heard of that yet.
static OURS: AtomicBool = AtomicBool::new(false);
static TO_OFFER: AtomicBool = AtomicBool::new(false);
/// Someone else filled it since the program last asked.
static CHANGED: AtomicBool = AtomicBool::new(true);

fn named(name: &str) -> Id {
    static BOARDS: Mutex<Vec<(String, Id)>> = Mutex::new(Vec::new());
    let mut all = BOARDS.lock().unwrap();
    if let Some(b) = all.iter().find(|b| b.0 == name) {
        return b.1;
    }
    let b = new_of("NSPasteboard");
    set_state(b, Board { name: name.to_owned(), ..Board::default() });
    all.push((name.to_owned(), b));
    b
}
fn board(b: Id) -> &'static mut Board {
    if state::<Board>(b).is_none() {
        set_state(b, Board::default());
    }
    state::<Board>(b).unwrap()
}
fn is_desktops(b: Id) -> bool {
    board(b).name == CLIPBOARD && !OURS.load(Acquire)
}

// ---- the desktop's clipboard ------------------------------------------------------------------------

const OWN: &str = "application/x-starlight.";
const TEXT: &str = "public.utf8-plain-text";
/// What Qt has when it copies text: two bytes a character, perhaps with a mark for their order.
const WIDE_TEXT: &str = "public.utf16-plain-text";
const MIMES: [(&str, &str); 5] = [(TEXT, "text/plain;charset=utf-8"), (TEXT, "text/plain"), (TEXT, "UTF8_STRING"), (TEXT, "STRING"), ("public.html", "text/html")];

/// What a list of MIME types is on a Mac.
fn flavours(mimes: &[String]) -> Vec<String> {
    let mut all: Vec<String> = mimes.iter().filter_map(|m| m.strip_prefix(OWN)).map(str::to_owned).collect();
    for (flavour, mime) in MIMES {
        if mimes.iter().any(|m| m == mime) && !all.iter().any(|f| f == flavour) {
            all.push(flavour.to_owned());
        }
    }
    all
}
fn mimes(flavours: &[String]) -> Vec<String> {
    let there = |name: &str| flavours.iter().any(|f| f == name || name == TEXT && f == WIDE_TEXT);
    let mut all: Vec<String> = MIMES.iter().filter(|m| there(m.0)).map(|m| m.1.to_owned()).collect();
    all.extend(flavours.iter().map(|f| format!("{OWN}{f}")));
    all
}
fn flavour_of(mime: &str) -> &str {
    mime.strip_prefix(OWN).or_else(|| MIMES.iter().find(|m| m.1 == mime).map(|m| m.0)).unwrap_or("")
}
fn offered() -> Vec<String> {
    unsafe {
        let mut n = 0;
        let list = sdl::SDL_GetClipboardMimeTypes(&mut n);
        if list.is_null() {
            return Vec::new();
        }
        let all = (0..n).map(|i| CStr::from_ptr(*list.add(i)).to_string_lossy().into_owned()).collect();
        sdl::SDL_free(list.cast());
        all
    }
}
fn fetch(flavour: &str) -> Option<Vec<u8>> {
    let there = offered();
    let mime = std::iter::once(format!("{OWN}{flavour}")).chain(MIMES.iter().filter(|m| m.0 == flavour).map(|m| m.1.to_owned())).find(|m| there.contains(m))?;
    let mime = CString::new(mime).ok()?;
    unsafe {
        let mut n = 0;
        let p = sdl::SDL_GetClipboardData(mime.as_ptr(), &mut n);
        if p.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(p.cast::<u8>(), n).to_vec();
        sdl::SDL_free(p);
        Some(bytes)
    }
}
/// SDL asks for the bytes when another program pastes.
extern "C" fn wanted(_data: *mut c_void, mime: *const c_char, size: *mut usize) -> *const c_void {
    static LAST: Mutex<Vec<u8>> = Mutex::new(Vec::new()); // SDL reads them after this returns
    unsafe { *size = 0 };
    if mime.is_null() {
        return std::ptr::null();
    }
    let b = named(CLIPBOARD);
    let flavour = flavour_of(&unsafe { CStr::from_ptr(mime) }.to_string_lossy()).to_owned();
    let item = board(b).items.first().map(|i| i.id);
    let narrow = |wide: Vec<u8>| {
        let units: Vec<u16> = wide.as_chunks().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        String::from_utf16_lossy(units.strip_prefix(&[0xFEFF]).unwrap_or(&units)).into_bytes()
    };
    let found = item.and_then(|id| bytes(b, id, &flavour).or_else(|| (flavour == TEXT).then(|| bytes(b, id, WIDE_TEXT)).flatten().map(narrow)));
    let Some(bytes) = found else { return std::ptr::null() };
    let mut last = LAST.lock().unwrap();
    *last = bytes;
    unsafe { *size = last.len() };
    last.as_ptr().cast()
}
/// The desktop took something else: the program's promises are void.
extern "C" fn replaced(_data: *mut c_void) {
    if !TO_OFFER.load(Acquire) {
        OURS.store(false, Release);
        CHANGED.store(true, Release);
    }
}
/// Tells the desktop what the program put on the clipboard, once it is done putting.
/// ponytail: only the first item of several; Qt makes more than one only for lists of files.
fn offer() {
    if TO_OFFER.swap(true, AcqRel) {
        return;
    }
    runloop::run_on_main(|| {
        let all: Vec<String> = board(named(CLIPBOARD)).items.first().map_or(Vec::new(), |i| i.flavours.iter().map(|f| f.0.clone()).collect());
        let names: Vec<CString> = mimes(&all).into_iter().filter_map(|m| CString::new(m).ok()).collect();
        let list: Vec<*const c_char> = names.iter().map(|n| n.as_ptr()).collect();
        unsafe {
            if list.is_empty() {
                sdl::SDL_ClearClipboardData();
            } else {
                sdl::SDL_SetClipboardData(wanted, replaced, std::ptr::null_mut(), list.as_ptr(), list.len());
            }
        }
        TO_OFFER.store(false, Release);
    });
}
/// SDL: the clipboard has something new.
pub fn changed() {
    if !OURS.load(Acquire) {
        CHANGED.store(true, Release);
    }
}
/// The desktop's offer, as one item of promises.
fn refresh(b: Id) {
    if is_desktops(b) {
        let all = flavours(&offered());
        board(b).items = if all.is_empty() { Vec::new() } else { vec![Item { id: 1, flavours: all.into_iter().map(|f| (f, None)).collect() }] };
    }
}

// ---- Carbon's functions -----------------------------------------------------------------------------

/// The bytes of a flavour, asked for if they are only promised.
fn bytes(b: Id, id: usize, flavour: &str) -> Option<Vec<u8>> {
    let find = || board(b).items.iter().find(|i| i.id == id).and_then(|i| i.flavours.iter().find(|f| f.0 == flavour)).map(|f| f.1.clone());
    if let Some(there) = find()? {
        return Some(there);
    }
    if is_desktops(b) {
        return fetch(flavour);
    }
    let (keeper, context) = board(b).keeper?;
    keeper(b, id, s(flavour), context);
    find()?
}
extern "C" fn create(name: Id, out: *mut Id) -> i32 {
    let name = if name == 0 { String::new() } else { string(name) };
    unsafe { *out = if name.is_empty() { new_of("NSPasteboard") } else { retain(named(&name)) } };
    0
}
extern "C" fn copy_name(b: Id, out: *mut Id) -> i32 {
    unsafe { *out = nsstring(&board(b).name) };
    0
}
extern "C" fn set_keeper(b: Id, keeper: Option<Keeper>, context: usize) -> i32 {
    board(b).keeper = keeper.map(|k| (k, context));
    0
}
/// kPasteboardModified is 1, kPasteboardClientIsOwner 2.
extern "C" fn synchronize(b: Id) -> u32 {
    if !is_desktops(b) {
        return 2;
    }
    refresh(b);
    CHANGED.swap(false, AcqRel) as u32
}
extern "C" fn clear(b: Id) -> i32 {
    board(b).items.clear();
    if board(b).name == CLIPBOARD {
        OURS.store(true, Release);
        offer();
    }
    0
}
extern "C" fn put(b: Id, id: usize, flavour: Id, bytes: Id, _flags: u32) -> i32 {
    let (flavour, bytes) = (string(flavour), (bytes != 0).then(|| bytes_of(bytes).to_vec()));
    let all = &mut board(b).items;
    let i = all.iter().position(|i| i.id == id).unwrap_or_else(|| {
        all.push(Item { id, flavours: Vec::new() });
        all.len() - 1
    });
    match all[i].flavours.iter_mut().find(|f| f.0 == flavour) {
        Some(f) => f.1 = bytes, // a promise kept
        None => {
            all[i].flavours.push((flavour, bytes));
            if board(b).name == CLIPBOARD {
                offer();
            }
        }
    }
    0
}
extern "C" fn count(b: Id, out: *mut usize) -> i32 {
    refresh(b);
    unsafe { *out = board(b).items.len() };
    0
}
/// `index` counts from 1.
extern "C" fn identifier(b: Id, index: usize, out: *mut usize) -> i32 {
    let Some(item) = board(b).items.get(index.wrapping_sub(1)) else { return NO_ITEM };
    unsafe { *out = item.id };
    0
}
extern "C" fn copy_flavours(b: Id, id: usize, out: *mut Id) -> i32 {
    let Some(item) = board(b).items.iter().find(|i| i.id == id) else { return NO_ITEM };
    unsafe { *out = array(item.flavours.iter().map(|f| nsstring(&f.0)).collect()) };
    0
}
extern "C" fn flavour_flags(b: Id, id: usize, flavour: Id, out: *mut u32) -> i32 {
    let flavour = string(flavour);
    unsafe { *out = 0 };
    if board(b).items.iter().any(|i| i.id == id && i.flavours.iter().any(|f| f.0 == flavour)) { 0 } else { NO_FLAVOUR }
}
extern "C" fn copy_data(b: Id, id: usize, flavour: Id, out: *mut Id) -> i32 {
    let Some(found) = bytes(b, id, &string(flavour)) else { return NO_FLAVOUR };
    unsafe { *out = data(found) };
    0
}
/// The program is about to go: what it promised is asked for now.
extern "C" fn resolve(b: Id) -> i32 {
    if !is_desktops(b) {
        let open: Vec<(usize, String)> = board(b).items.iter().flat_map(|i| i.flavours.iter().filter(|f| f.1.is_none()).map(|f| (i.id, f.0.clone()))).collect();
        open.iter().for_each(|(id, f)| { bytes(b, *id, f); });
    }
    0
}

pub fn symbols() -> Vec<(&'static str, usize)> {
    macro_rules! table {
        ($($name:literal => $f:expr),* $(,)?) => { vec![$(($name, $f as *const () as usize)),*] };
    }
    table! {
        "_PasteboardCreate" => create, "_PasteboardSetPromiseKeeper" => set_keeper, "_PasteboardSynchronize" => synchronize, "_PasteboardClear" => clear,
        "_PasteboardPutItemFlavor" => put, "_PasteboardGetItemCount" => count, "_PasteboardGetItemIdentifier" => identifier,
        "_PasteboardCopyItemFlavors" => copy_flavours, "_PasteboardGetItemFlavorFlags" => flavour_flags, "_PasteboardCopyItemFlavorData" => copy_data,
        "_PasteboardResolvePromises" => resolve, "_PasteboardCopyName" => copy_name,
    }
}

// ---- drags --------------------------------------------------------------------------------------------

/// What a view under the pointer asks about a drag (NSDraggingInfo).
struct Info {
    at: Point,
    window: Id,
    mask: usize,
    source: Id,
    board: Id,
}
fn info(this: Id) -> &'static mut Info {
    state::<Info>(this).unwrap()
}
extern "C" fn info_at(this: Id, _: Sel) -> Point {
    info(this).at
}
extern "C" fn info_window(this: Id, _: Sel) -> Id {
    info(this).window
}
extern "C" fn info_mask(this: Id, _: Sel) -> usize {
    info(this).mask
}
extern "C" fn info_source(this: Id, _: Sel) -> Id {
    info(this).source
}
extern "C" fn info_board(this: Id, _: Sel) -> Id {
    info(this).board
}
extern "C" fn info_number(this: Id, _: Sel) -> isize {
    this as isize
}
/// The view that takes drags at this place, if any.
fn target(window: Id, at: Point) -> Id {
    let mut view = if window == 0 { 0 } else { view_at(w(window).content, at) };
    while view != 0 && get(view, sel("draggedTypes")) == 0 {
        view = v(view).superview;
    }
    view
}
extern "C" fn takes_drags(this: Id, _: Sel, _types: Id) {
    set(this, sel("draggedTypes"), 1);
}
extern "C" fn takes_none(this: Id, _: Sel) {
    set(this, sel("draggedTypes"), 0);
}
/// Lets go over a view that agreed to `action`; what became of it.
fn let_go(view: Id, info: Id, action: usize) -> usize {
    let does = |name: &str| !responds(isa(view), sel(name)) || msg1(view, sel(name), info) & 0xFF != 0;
    if view == 0 {
        return 0;
    }
    if action == 0 {
        msg1(view, sel("draggingExited:"), info);
        return 0;
    }
    if !does("prepareForDragOperation:") || !does("performDragOperation:") {
        return 0;
    }
    if responds(isa(view), sel("concludeDragOperation:")) {
        msg1(view, sel("concludeDragOperation:"), info);
    }
    action
}

/// A drag that the program began: it lasts until the button comes up.
/// ponytail: it stays inside the program's windows, SDL has no way to hand a drag to other programs. On Wayland it stays
/// inside one window, because only that one hears of the pointer while the button is down.
fn drag(source: Id, window: Id, picture: Id, grip: Point) {
    let modern = sel("draggingSession:sourceOperationMaskForDraggingContext:");
    let mask = if responds(isa(source), modern) { msg_n(source, modern, &[0, 1]) } else { 0xFFFF };
    let session = new_of("NSDraggingSession");
    let this = new_of("StarlightDragInfo");
    set_state(this, Info { at: *MOUSE.lock().unwrap(), window, mask, source, board: named(DRAG) });
    let start: extern "C" fn(Id, Sel, Id, Point) -> Id = unsafe { std::mem::transmute(crate::objc::msgsend::objc_msgSend as *const ()) };
    let cursor = start(msg0(class_named("NSCursor").unwrap() as Id, sel("alloc")), sel("initWithImage:hotSpot:"), picture, grip);
    let (mut over, mut action) = (0, 0);
    let mut moved = true;
    let action = loop {
        if moved {
            let view = target(info(this).window, info(this).at);
            if view != over && over != 0 {
                msg1(over, sel("draggingExited:"), this);
            }
            action = if view == 0 { 0 } else { msg1(view, sel(if view == over { "draggingUpdated:" } else { "draggingEntered:" }), this) };
            over = view;
            msg0(cursor, sel("set"));
        }
        moved = false;
        let pool = pool_push();
        let event = next_event(u64::MAX, runloop::now() + 0.5, true);
        let (kind, key) = if event == 0 { (0, 0) } else { (ev(event).kind, ev(event).key_code) };
        match kind {
            2 | 5 | 6 => {
                (info(this).window, info(this).at) = (ev(event).window, ev(event).location);
                moved = kind != 2;
            }
            13..=15 => { msg1(NSAPP.load(Acquire), sel("sendEvent:"), event); }
            _ => (),
        }
        pool_pop(pool);
        if kind == 2 {
            break let_go(over, this, action);
        }
        if kind == 10 && key == 53 {
            break let_go(over, this, 0);
        }
    };
    msg0(msg0(class_named("NSCursor").unwrap() as Id, sel("arrowCursor")), sel("set"));
    let (at, frame) = (info(this).at, w(info(this).window).frame);
    let place = Point { x: frame.origin.x + at.x, y: frame.origin.y + at.y };
    let ended = sel("draggingSession:endedAtPoint:operation:");
    if responds(isa(source), ended) {
        let f: extern "C" fn(Id, Sel, Id, Point, usize) = unsafe { std::mem::transmute(crate::objc::msgsend::objc_msgSend as *const ()) };
        f(source, ended, session, place, action);
    }
    [session, this, cursor].into_iter().for_each(|o| release(o));
}
/// The pointer holds the picture where it was taken: `at` is the picture's lower left corner in the window.
extern "C" fn drag_image(window: Id, _: Sel, picture: Id, at: Point, _offset: Size, event: Id, _board: Id, source: Id, _back: bool) {
    let (mouse, size) = (ev(event).location, image::size_of(picture));
    drag(source, window, picture, Point { x: mouse.x - at.x, y: size.h - (mouse.y - at.y) });
}
/// The newer way returns at once; the drag begins when the program is back in its loop.
extern "C" fn drag_items(view: Id, _: Sel, list: Id, event: Id, source: Id) -> Id {
    let picture = items(list).first().map_or(0, |&i| get(i, sel("picture")));
    let window = ev(event).window;
    retain(source);
    retain(picture);
    let _ = view;
    runloop::run_on_main(move || {
        drag(source, window, picture, Point::default());
        release(source);
        release(picture);
    });
    autorelease(new_of("NSDraggingSession"))
}
extern "C" fn item_with(this: Id, _: Sel, _writer: Id) -> Id {
    this
}
extern "C" fn item_picture(this: Id, _: Sel, _frame: Rect, picture: Id) {
    crate::objc::reflect::set_object(this, sel("setPicture:"), picture);
}

/// Files or text from another program: collected, then dropped all at once.
pub fn from_desktop(e: &sdl::Event, window: Id) -> bool {
    static NEW: Mutex<Vec<(&str, String)>> = Mutex::new(Vec::new());
    match e.kind() {
        sdl::EVENT_DROP_BEGIN => NEW.lock().unwrap().clear(),
        kind @ (sdl::EVENT_DROP_FILE | sdl::EVENT_DROP_TEXT) => {
            let p = e.u64(40) as *const c_char;
            if !p.is_null() {
                let text = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
                NEW.lock().unwrap().push(if kind == sdl::EVENT_DROP_TEXT { (TEXT, text) } else { ("public.file-url", string(msg0(crate::objc::system::file_url(&text), sel("absoluteString")))) });
            }
        }
        sdl::EVENT_DROP_COMPLETE => {
            let new = std::mem::take(&mut *NEW.lock().unwrap());
            if window != 0 && !new.is_empty() {
                let b = named(DRAG);
                board(b).items = new.into_iter().enumerate().map(|(i, (f, t))| Item { id: i + 1, flavours: vec![(f.to_owned(), Some(t.into_bytes()))] }).collect();
                let k = point_scale();
                let at = Point { x: f64::from(e.f32(20)) / k, y: w(window).frame.size.h - f64::from(e.f32(24)) / k };
                let this = new_of("StarlightDragInfo");
                set_state(this, Info { at, window, mask: 1 | 4, source: 0, board: b });
                let view = target(window, at);
                if view != 0 {
                    msg1(view, sel("draggingEntered:"), this);
                    let action = msg1(view, sel("draggingUpdated:"), this);
                    let_go(view, this, action);
                }
                release(this);
            }
        }
        sdl::EVENT_DROP_POSITION => (),
        _ => return false,
    }
    true
}

extern "C" fn with_name(_cls: Id, _: Sel, name: Id) -> Id {
    named(&string(name))
}
extern "C" fn board_name(this: Id, _: Sel) -> Id {
    s(&board(this).name)
}
extern "C" fn board_types(this: Id, _: Sel) -> Id {
    refresh(this);
    autorelease(array(board(this).items.first().map_or(Vec::new(), |i| i.flavours.iter().map(|f| nsstring(&f.0)).collect())))
}
extern "C" fn board_items(_this: Id, _: Sel) -> Id {
    autorelease(array(Vec::new()))
}

pub fn define() {
    macro_rules! m {
        ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] };
    }
    let object = class_named("NSObject");
    override_methods("NSPasteboard", m! { "name" => board_name, "types" => board_types, "pasteboardItems" => board_items }, m! { "pasteboardWithName:" => with_name });
    define_class("StarlightDragInfo", object, 8, m! {
        "draggingLocation" => info_at, "draggingSourceOperationMask" => info_mask, "draggingPasteboard" => info_board, "draggingSource" => info_source,
        "draggingDestinationWindow" => info_window, "draggingSequenceNumber" => info_number,
    }, &[]);
    define_class("NSDraggingSession", object, 8, &[], &[]);
    define_class("NSDraggingItem", object, 8, m! { "initWithPasteboardWriter:" => item_with, "setDraggingFrame:contents:" => item_picture }, &[]);
    override_methods("NSView", m! {
        "registerForDraggedTypes:" => takes_drags, "unregisterDraggedTypes" => takes_none, "beginDraggingSessionWithItems:event:source:" => drag_items,
    }, &[]);
    override_methods("NSWindow", m! { "dragImage:at:offset:event:pasteboard:source:slideBack:" => drag_image }, &[]);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What goes out under our own names comes back as the same flavours; plain text is offered to everyone.
    #[test]
    fn names_there_and_back() {
        let all: Vec<String> = [TEXT, "com.trolltech.anymime.application--x-roblox"].map(str::to_owned).to_vec();
        let out = mimes(&all);
        assert!(out.iter().any(|m| m == "text/plain;charset=utf-8"));
        let mut back = flavours(&out);
        back.sort();
        let mut all = all;
        all.sort();
        assert_eq!(back, all);
        assert_eq!(flavour_of("text/plain"), TEXT);
        assert_eq!(flavours(&["text/plain".into(), "image/png".into()]), [TEXT]);
    }
}
