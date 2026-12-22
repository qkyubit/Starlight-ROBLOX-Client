//! NSTextView as a field editor, enough for Roblox's InputMethodHandler: it subclasses
//! NSTextView, makes itself the delegate, and turns the text system's callbacks into engine
//! text-input events. Key events become insertText: or editing commands (deleteBackward:,
//! insertNewline:, ...); the delegate may veto a change (textView:shouldChangeTextInRange:
//! replacementString:) or take a command (textView:doCommandBySelector:), and hears
//! textDidChange: after every edit. No marked text: composition (IME) arrives committed.

use super::*;

#[derive(Default)]
struct Text {
    chars: Vec<char>,
    delegate: Id,
}
// NSView owns the object's state slot, so text views keep a side table (removed in dealloc).
static TEXTS: Mutex<Vec<(Id, usize)>> = Mutex::new(Vec::new());
fn state_text(this: Id) -> Option<&'static mut Text> {
    TEXTS.lock().unwrap().iter().find(|t| t.0 == this).map(|t| unsafe { &mut *(t.1 as *mut Text) })
}
fn t(this: Id) -> &'static mut Text {
    match state_text(this) {
        Some(t) => t,
        None => {
            TEXTS.lock().unwrap().push((this, Box::into_raw(Box::<Text>::default()) as usize));
            state_text(this).unwrap()
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NsRange {
    location: usize,
    length: usize,
}

fn delegate_responds(this: Id, selector: &str) -> Option<Id> {
    let d = t(this).delegate;
    (d != 0 && responds(isa(d), sel(selector))).then_some(d)
}
fn notify(this: Id, name: &str, method: &str) {
    if let Some(d) = delegate_responds(this, method) {
        let note = msg_n(class_named("NSNotification").unwrap() as Id, sel("notificationWithName:object:userInfo:"), &[s(name), this, 0]);
        msg1(d, sel(method), note);
    }
}
/// After an edit, as NSTextView does: the caret moves (will/did change selection, which is what
/// Roblox's InputMethodHandler listens to) and the text changed.
fn did_change(this: Id, old_caret: usize) {
    let caret = NsRange { location: t(this).chars.len(), length: 0 };
    if let Some(d) = delegate_responds(this, "textView:willChangeSelectionFromCharacterRange:toCharacterRange:") {
        let f: extern "C" fn(Id, Sel, Id, NsRange, NsRange) -> NsRange = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
        f(d, sel("textView:willChangeSelectionFromCharacterRange:toCharacterRange:"), this, NsRange { location: old_caret, length: 0 }, caret);
    }
    notify(this, "NSTextViewDidChangeSelectionNotification", "textViewDidChangeSelection:");
    notify(this, "NSTextDidChangeNotification", "textDidChange:");
}
/// Replaces `range` with `new`, after asking the delegate; tells it about the change.
fn replace(this: Id, range: NsRange, new: &str) {
    if let Some(d) = delegate_responds(this, "textView:shouldChangeTextInRange:replacementString:") {
        let f: extern "C" fn(Id, Sel, Id, NsRange, Id) -> bool = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
        if !f(d, sel("textView:shouldChangeTextInRange:replacementString:"), this, range, s(new)) {
            return;
        }
    }
    let chars = &mut t(this).chars;
    let old_caret = chars.len();
    let start = range.location.min(chars.len());
    let end = (start + range.length).min(chars.len());
    chars.splice(start..end, new.chars());
    did_change(this, old_caret);
}
fn end(this: Id) -> NsRange {
    NsRange { location: t(this).chars.len(), length: 0 }
}

extern "C" fn tv_insert(this: Id, _: Sel, value: Id) {
    let r = end(this);
    replace(this, r, &string(value));
}
extern "C" fn tv_insert_range(this: Id, s_: Sel, value: Id, _range: NsRange) {
    tv_insert(this, s_, value);
}
/// Editing commands: the delegate gets the first say (textView:doCommandBySelector:), then the
/// default behaviour for the few that change a single-line field.
fn command(this: Id, name: &str) {
    if let Some(d) = delegate_responds(this, "textView:doCommandBySelector:") {
        let f: extern "C" fn(Id, Sel, Id, Sel) -> bool = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
        if f(d, sel("textView:doCommandBySelector:"), this, sel(name)) {
            return;
        }
    }
    match name {
        "deleteBackward:" => {
            let n = t(this).chars.len();
            if n > 0 {
                replace(this, NsRange { location: n - 1, length: 1 }, "");
            }
        }
        "selectAll:" | "moveLeft:" | "moveRight:" | "moveUp:" | "moveDown:" | "insertNewline:" | "insertTab:" | "cancelOperation:" => {}
        _ => {}
    }
}
extern "C" fn tv_do_command(this: Id, _: Sel, selector: Sel) {
    command(this, &sel_name(selector));
}
extern "C" fn tv_delete_backward(this: Id, _: Sel, _sender: Id) {
    command(this, "deleteBackward:");
}

/// macOS virtual key codes of the editing keys, and the command each one sends.
fn key_command(code: u16) -> Option<&'static str> {
    Some(match code {
        51 => "deleteBackward:",
        117 => "deleteForward:",
        36 | 76 => "insertNewline:",
        48 => "insertTab:",
        53 => "cancelOperation:",
        123 => "moveLeft:",
        124 => "moveRight:",
        125 => "moveDown:",
        126 => "moveUp:",
        115 => "moveToBeginningOfLine:",
        119 => "moveToEndOfLine:",
        _ => return None,
    })
}
/// -interpretKeyEvents: / -keyDown:, as the text system does it.
fn interpret(this: Id, event: Id) {
    let Some(e) = event_state(event) else { return };
    if e.kind != 10 {
        return;
    }
    // Through objc_msgSend, as AppKit does, so a subclass's overrides run.
    if let Some(cmd) = key_command(e.key_code) {
        msg1(this, sel("doCommandBySelector:"), sel(cmd));
        return;
    }
    // Command-key shortcuts (copy, paste, select all) go to the menu in AppKit, not the text.
    if e.modifiers & (1 << 20) != 0 {
        if e.chars_plain == "a" {
            msg1(this, sel("doCommandBySelector:"), sel("selectAll:"));
        }
        return;
    }
    let chars: String = e.chars.chars().filter(|c| !c.is_control() && (*c as u32) < 0xF700).collect();
    if !chars.is_empty() {
        let f: extern "C" fn(Id, Sel, Id, NsRange) = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
        f(this, sel("insertText:replacementRange:"), s(&chars), NsRange { location: isize::MAX as usize, length: 0 });
    }
}
extern "C" fn tv_key_down(this: Id, _: Sel, event: Id) {
    interpret(this, event);
}
/// Ctrl+V or Cmd+V: does what the Mac's Edit > Paste does, if `focus` is Roblox's input view and one of its text boxes is
/// being edited. (The view keeps the focus in games too, where Ctrl+V is the game's.) Roblox handles Ctrl+A, C and X itself.
pub fn paste_shortcut(focus: Id, modifiers: usize, key: &str) -> bool {
    const CTRL_OR_CMD: usize = 1 << 18 | 1 << 20;
    const ALT: usize = 1 << 19;
    if key != "v" || modifiers & CTRL_OR_CMD == 0 || modifiers & ALT != 0 || focus == 0 {
        return false;
    }
    let editing = ivar_offset(isa(focus), "_hasFocusedTextbox").is_some_and(|at| unsafe { *((focus as isize + at) as *const u8) != 0 });
    if editing {
        msg1(focus, sel("paste:"), 0);
    }
    editing
}
/// -paste:: the clipboard's text goes in as if typed.
extern "C" fn tv_paste(this: Id, _: Sel, _sender: Id) {
    let text = clipboard_text();
    if !text.is_empty() {
        let f: extern "C" fn(Id, Sel, Id, NsRange) = unsafe { std::mem::transmute(msgsend::objc_msgSend as *const ()) };
        f(this, sel("insertText:replacementRange:"), s(&text), NsRange { location: isize::MAX as usize, length: 0 });
    }
}
extern "C" fn tv_interpret(this: Id, _: Sel, events: Id) {
    for &e in crate::objc::collections::items(events).clone().iter() {
        interpret(this, e);
    }
}
extern "C" fn tv_string(this: Id, _: Sel) -> Id {
    s(&t(this).chars.iter().collect::<String>())
}
extern "C" fn tv_set_string(this: Id, _: Sel, value: Id) {
    t(this).chars = string(value).chars().collect();
}
/// -replaceCharactersInRange:withString: (NSText): a programmatic edit, so no delegate calls.
/// InputMethodHandler empties the buffer with it after committing text to the engine.
extern "C" fn tv_replace_chars(this: Id, _: Sel, range: NsRange, value: Id) {
    let chars = &mut t(this).chars;
    let start = range.location.min(chars.len());
    let end = start.saturating_add(range.length).min(chars.len());
    chars.splice(start..end, string(value).chars());
}
extern "C" fn tv_delegate(this: Id, _: Sel) -> Id {
    t(this).delegate
}
extern "C" fn tv_set_delegate(this: Id, _: Sel, d: Id) {
    t(this).delegate = d;
}
extern "C" fn tv_selected_range(this: Id, _: Sel) -> NsRange {
    end(this)
}
/// NSRange {NSNotFound, 0}: never any marked (composing) text.
extern "C" fn tv_marked_range(_this: Id, _: Sel) -> NsRange {
    NsRange { location: isize::MAX as usize, length: 0 }
}
extern "C" fn tv_no(_this: Id, _: Sel) -> bool {
    false
}
extern "C" fn tv_yes(_this: Id, _: Sel) -> bool {
    true
}
extern "C" fn tv_dealloc(this: Id, _: Sel) {
    let entry = {
        let mut texts = TEXTS.lock().unwrap();
        texts.iter().position(|t| t.0 == this).map(|i| texts.remove(i))
    };
    if let Some((_, p)) = entry {
        drop(unsafe { Box::from_raw(p as *mut Text) });
    }
    dispose(this);
}
extern "C" fn tv_ignore(_this: Id, _: Sel) {}
extern "C" fn tv_ignore1(_this: Id, _: Sel, _a: usize) {}
extern "C" fn tv_no_attributes(_this: Id, _: Sel) -> Id {
    autorelease(crate::objc::collections::array(Vec::new()))
}

// ---- NSPasteboard: the desktop's clipboard, text only ----------------------------------------

/// SDL's clipboard belongs to the main thread; Roblox may ask from any.
pub fn clipboard_text() -> String {
    if std::env::var_os("STARLIGHT_DEBUG_INPUT").is_some() {
        eprintln!("starlight-rt: clipboard read, main thread: {}", runloop::is_main_thread());
    }
    let (tx, rx) = std::sync::mpsc::channel();
    runloop::run_on_main_sync(move || unsafe {
        let p = sdl::SDL_GetClipboardText();
        let _ = tx.send(if p.is_null() { String::new() } else { std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned() });
        sdl::SDL_free(p.cast());
    });
    rx.recv().unwrap_or_default()
}
pub fn set_clipboard_text(text: &str) -> bool {
    if std::env::var_os("STARLIGHT_DEBUG_INPUT").is_some() {
        eprintln!("starlight-rt: clipboard write of {} bytes, main thread: {}", text.len(), runloop::is_main_thread());
    }
    let Ok(text) = std::ffi::CString::new(text) else { return false };
    let set = move || {
        unsafe { sdl::SDL_SetClipboardText(text.as_ptr()) };
    };
    if runloop::is_main_thread() { set() } else { runloop::run_on_main(set) }
    true
}
extern "C" fn pasteboard_general(_cls: Id, _: Sel) -> Id {
    static GENERAL: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *GENERAL.get_or_init(|| new_of("NSPasteboard"))
}
extern "C" fn pasteboard_string(_this: Id, _: Sel, _type: Id) -> Id {
    match clipboard_text() {
        t if t.is_empty() => 0,
        t => s(&t),
    }
}
extern "C" fn pasteboard_set_string(_this: Id, _: Sel, text: Id, _type: Id) -> bool {
    text != 0 && set_clipboard_text(&string(text))
}
extern "C" fn pasteboard_write(_this: Id, _: Sel, objects: Id) -> bool {
    items(objects).iter().copied().find(|&o| responds(isa(o), sel("UTF8String"))).is_some_and(|o| set_clipboard_text(&string(o)))
}
/// Called before every write; the write itself replaces what was there.
extern "C" fn pasteboard_clear(_this: Id, _: Sel) -> isize {
    0
}

macro_rules! m {
    ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] };
}

pub fn install() {
    define_class(
        "NSPasteboard",
        class_named("NSObject"),
        8,
        m! {
            "stringForType:" => pasteboard_string, "setString:forType:" => pasteboard_set_string,
            "writeObjects:" => pasteboard_write, "clearContents" => pasteboard_clear,
        },
        m! { "generalPasteboard" => pasteboard_general },
    );
    define_class(
        "NSTextView",
        class_named("NSView"),
        8,
        m! {
            "dealloc" => tv_dealloc, "keyDown:" => tv_key_down, "interpretKeyEvents:" => tv_interpret, "insertText:" => tv_insert,
            "insertText:replacementRange:" => tv_insert_range, "doCommandBySelector:" => tv_do_command,
            "deleteBackward:" => tv_delete_backward, "string" => tv_string, "setString:" => tv_set_string,
            "replaceCharactersInRange:withString:" => tv_replace_chars,
            "delegate" => tv_delegate, "setDelegate:" => tv_set_delegate, "selectedRange" => tv_selected_range,
            "markedRange" => tv_marked_range, "paste:" => tv_paste, "hasMarkedText" => tv_no, "unmarkText" => tv_ignore,
            "validAttributesForMarkedText" => tv_no_attributes, "acceptsFirstResponder" => tv_yes,
            "setFieldEditor:" => tv_ignore1, "setEditable:" => tv_ignore1, "setSelectable:" => tv_ignore1,
            "setRichText:" => tv_ignore1, "setDrawsBackground:" => tv_ignore1, "setSelectedRange:" => tv_ignore1,
        },
        &[],
    );
}

#[cfg(test)]
mod tests {
    #[test]
    fn editing_keys() {
        assert_eq!(super::key_command(51), Some("deleteBackward:"));
        assert_eq!(super::key_command(0), None);
    }
}
