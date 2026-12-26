//! The Mac's menus for desktop mode. macOS shows the main menu at the top of the screen, outside of every program; here a strip
//! at the top of each main window has it, and that strip is the difference between the window's frame and its content. Open
//! menus are popups of the desktop that never take the keyboard, so the program keeps its focus, as on macOS. All of it runs
//! on the main thread.

use super::*;
use crate::overlay::{self, Rgba};

const HEIGHT: f64 = 28.0;
const ROW: f64 = 26.0;
const GAP: f64 = 9.0;
/// The space above and below a menu's rows.
const EDGE: f64 = 5.0;
const TEXT: f64 = 13.0;

struct Title {
    item: Id,
    text: String,
    x: f64,
    wide: f64,
}
struct Row {
    item: Id,
    top: f64,
    high: f64,
}
/// A menu on the screen.
struct Open {
    menu: Id,
    sdl: *mut sdl::Window,
    number: u32,
    wide: f64,
    high: f64,
    rows: Vec<Row>,
    lit: Option<usize>,
}
#[derive(Default)]
struct Bar {
    titles: Vec<Title>,
    /// The title whose menu is open.
    at: Option<usize>,
    /// The title under the pointer.
    lit: Option<usize>,
    /// The window the open menus belong to.
    window: Id,
    open: Vec<Open>,
    /// The strip as last drawn, with its size in pixels.
    picture: Option<(Vec<u8>, u32, u32)>,
}
fn bar() -> &'static mut Bar {
    static mut BAR: Option<Bar> = None;
    #[allow(static_mut_refs)]
    unsafe {
        BAR.get_or_insert_with(Bar::default)
    }
}
fn colours() -> (Rgba, Rgba, Rgba, Rgba) {
    // The ground, the text, a border or a separator, the marked row.
    if dark_mode() {
        ([0.15, 0.15, 0.16, 1.0], [0.93, 0.93, 0.93, 1.0], [1.0, 1.0, 1.0, 0.14], [0.21, 0.45, 0.84, 1.0])
    } else {
        ([0.96, 0.96, 0.97, 1.0], [0.10, 0.10, 0.10, 1.0], [0.0, 0.0, 0.0, 0.16], [0.21, 0.45, 0.84, 1.0])
    }
}

// ---- what a menu holds -------------------------------------------------------------------------

fn items(menu: Id) -> Vec<Id> {
    (0..msg0(menu, sel("numberOfItems"))).map(|i| msg1(menu, sel("itemAtIndex:"), i)).collect()
}
fn flag(item: Id, name: &str) -> bool {
    msg0(item, sel(name)) & 0xFF != 0
}
/// A title without the mark of its access key ("&File", and "&&" for a real one).
fn text(item: Id) -> String {
    let title = msg0(item, sel("title"));
    if title == 0 { String::new() } else { string(title).replace("&&", "\u{1}").replace('&', "").replace('\u{1}', "&") }
}
/// Who acts on a selector nobody was named for: the view with the keyboard, what holds it, the window, the application.
fn target_for(action: Sel) -> Id {
    let mut chain = Vec::new();
    let key = app().key_window;
    if key != 0 {
        let mut at = w(key).first_responder;
        while view_state(at).is_some() {
            chain.push(at);
            at = v(at).superview;
        }
        chain.extend([w(key).content, key, w(key).delegate]);
    }
    chain.extend([NSAPP.load(Acquire), app().delegate]);
    chain.into_iter().find(|&x| x != 0 && action != 0 && responds_to(x, action)).unwrap_or(0)
}
fn responds_to(target: Id, action: Sel) -> bool {
    msg1(target, sel("respondsToSelector:"), action) & 0xFF != 0
}
fn target_of(item: Id) -> Id {
    let (target, action) = (msg0(item, sel("target")), msg0(item, sel("action")));
    if target == 0 { target_for(action) } else { target }
}
/// As macOS decides it: a menu that enables its items itself asks whoever would act on them.
fn enabled(menu: Id, item: Id) -> bool {
    if !flag(item, "isEnabled") || flag(item, "isSeparatorItem") {
        return false;
    }
    if msg0(item, sel("submenu")) != 0 || !flag(menu, "autoenablesItems") {
        return true;
    }
    let target = target_of(item);
    let check = sel("validateMenuItem:");
    target != 0 && responds_to(target, msg0(item, sel("action"))) && (!responds_to(target, check) || msg1(target, check, item) & 0xFF != 0)
}
/// Tells the delegate that its menu is about to show, so that it can fill it.
fn prepare(menu: Id) {
    let delegate = msg0(menu, sel("delegate"));
    if delegate == 0 {
        return;
    }
    let has = |name: &str| responds_to(delegate, sel(name));
    if has("menuNeedsUpdate:") {
        msg1(delegate, sel("menuNeedsUpdate:"), menu);
    } else if has("numberOfItemsInMenu:") && has("menu:updateItem:atIndex:shouldCancel:") {
        let wanted = msg1(delegate, sel("numberOfItemsInMenu:"), menu);
        for i in 0..wanted.min(msg0(menu, sel("numberOfItems"))) {
            msg_n(delegate, sel("menu:updateItem:atIndex:shouldCancel:"), &[menu, msg1(menu, sel("itemAtIndex:"), i), i, 0]);
        }
    }
    if has("menuWillOpen:") {
        msg1(delegate, sel("menuWillOpen:"), menu);
    }
}
fn told(menu: Id, name: &str, with: &[usize]) {
    let delegate = msg0(menu, sel("delegate"));
    if delegate != 0 && responds_to(delegate, sel(name)) {
        msg_n(delegate, sel(name), &[&[menu], with].concat());
    }
}
/// A shortcut as this keyboard has it: the Mac's Command is Ctrl here, its Control the Windows key.
fn shortcut(key: &str, modifiers: usize) -> String {
    let Some(c) = key.chars().next() else { return String::new() };
    let name = match c as u32 {
        0x3 | 0xD => "Enter".into(),
        0x8 | 0x7F => "Backspace".into(),
        0x9 | 0x19 => "Tab".into(),
        0x1B => "Esc".into(),
        0x20 => "Space".into(),
        n @ 0xF700..=0xF703 => ["Up", "Down", "Left", "Right"][n as usize - 0xF700].into(),
        n @ 0xF704..=0xF726 => format!("F{}", n - 0xF703),
        0xF727 => "Ins".into(),
        0xF728 => "Del".into(),
        0xF729 => "Home".into(),
        0xF72B => "End".into(),
        0xF72C => "PgUp".into(),
        0xF72D => "PgDown".into(),
        _ => c.to_uppercase().to_string(),
    };
    let shift = modifiers & 1 << 17 != 0 || c.is_uppercase();
    let held = [(modifiers & 1 << 20 != 0, "Ctrl+"), (modifiers & 1 << 18 != 0, "Meta+"), (modifiers & 1 << 19 != 0, "Alt+"), (shift, "Shift+")];
    held.iter().filter(|h| h.0).map(|h| h.1).collect::<String>() + &name
}

// ---- the strip ----------------------------------------------------------------------------------

/// How much of a window's frame the menu bar takes: main windows have one, as soon as there is more than the program's own
/// menu (About, Quit) to show.
pub fn strip(window: Id) -> f64 {
    let Some(st) = window_state(window) else { return 0.0 };
    if bar().titles.len() > 1 && st.style & 1 != 0 && !desk::is_panel(window) { HEIGHT } else { 0.0 }
}
/// macOS gives the first menu the program's name, whatever its title says.
pub fn program_name() -> String {
    let info = msg0(msg0(class_named("NSBundle").unwrap() as Id, sel("mainBundle")), sel("infoDictionary"));
    let key = nsstring("CFBundleName");
    let name = dict(info).and_then(|d| d.get(key)).map_or("Program".into(), string);
    release(key);
    name
}
/// Reads the main menu; when its titles changed, the windows get their strip anew.
pub fn refresh() {
    let menu = app().main_menu;
    let new: Vec<(Id, String)> = if menu == 0 { Vec::new() } else {
        items(menu).into_iter().enumerate().filter(|&(_, i)| !flag(i, "isHidden") && msg0(i, sel("submenu")) != 0)
            .map(|(n, i)| (i, if n == 0 { program_name() } else { text(i) })).filter(|t| !t.1.is_empty()).collect()
    };
    let b = bar();
    if b.titles.iter().map(|t| (t.item, &t.text)).eq(new.iter().map(|t| (t.0, &t.1))) {
        return;
    }
    close_all();
    let windows = app().windows.clone();
    let old: Vec<f64> = windows.iter().map(|&x| strip(x)).collect();
    let mut x = 6.0;
    b.titles = overlay::draw(1, 1, 1.0, TEXT, |brush| new.into_iter().map(|(item, text)| {
        let wide = brush.width(&text).ceil() + 2.0 * GAP;
        x += wide;
        Title { item, text, x: x - wide, wide }
    }).collect()).map_or(Vec::new(), |d| d.1);
    (b.lit, b.picture) = (None, None);
    for (window, old) in windows.into_iter().zip(old) {
        if strip(window) != old {
            desk::strip_changed(window);
        }
        desk::soil(window);
    }
}
/// The strip's picture for a window this many pixels wide.
pub fn picture(wide: u32, scale: f64) -> Option<&'static mut (Vec<u8>, u32, u32)> {
    let b = bar();
    let high = (HEIGHT * scale).round() as u32;
    if b.picture.as_ref().is_none_or(|p| (p.1, p.2) != (wide, high)) {
        let (ground, ink, border, _) = colours();
        let (width, marked) = (f64::from(wide) / scale, b.at.or(b.lit));
        let drawn = overlay::draw(wide, high, scale, TEXT, |brush| {
            brush.block(0.0, 0.0, width, HEIGHT, 0.0, ground);
            brush.line(&[(0.0, HEIGHT - 0.5), (width, HEIGHT - 0.5)], 1.0, border);
            for (i, t) in b.titles.iter().enumerate() {
                if marked == Some(i) {
                    brush.block(t.x, 3.0, t.wide, HEIGHT - 7.0, 5.0, border);
                }
                brush.text(t.x + GAP, HEIGHT / 2.0 + TEXT * 0.34, &t.text, ink);
            }
        })?;
        b.picture = Some((drawn.0, wide, high));
    }
    b.picture.as_mut()
}
fn redraw(window: Id) {
    bar().picture = None;
    desk::soil(window);
}
pub fn theme_changed(windows: &[Id]) {
    close_all();
    windows.iter().for_each(|&w| redraw(w));
}

// ---- open menus -----------------------------------------------------------------------------------

/// Where rows sit, and how wide the menu has to be.
fn lay_out(menu: Id) -> (Vec<Row>, f64, f64) {
    let mut top = EDGE;
    let mut rows: Vec<Row> = Vec::new();
    for item in items(menu).into_iter().filter(|&i| !flag(i, "isHidden")) {
        let line = flag(item, "isSeparatorItem");
        // No separator at the top, and never two in a row.
        if line && rows.last().is_none_or(|r| flag(r.item, "isSeparatorItem")) {
            continue;
        }
        let high = if line { 9.0 } else { ROW };
        rows.push(Row { item, top, high });
        top += high;
    }
    while let Some(last) = rows.pop_if(|r| flag(r.item, "isSeparatorItem")) {
        top -= last.high;
    }
    let wide = overlay::draw(1, 1, 1.0, TEXT, |brush| {
        rows.iter().map(|r| 26.0 + brush.width(&text(r.item)) + 24.0 + brush.width(&keys(r.item)).max(10.0) + 14.0).fold(120.0, f64::max)
    }).map_or(200.0, |d| d.1);
    (rows, wide.ceil(), top + EDGE)
}
fn keys(item: Id) -> String {
    let key = msg0(item, sel("keyEquivalent"));
    if key == 0 { String::new() } else { shortcut(&string(key), msg0(item, sel("keyEquivalentModifierMask"))) }
}
/// Shows a menu with its top left corner at (x, y), in points from the top left of the window or of the menu it hangs on.
fn show(menu: Id, parent: *mut sdl::Window, x: f64, y: f64) {
    prepare(menu);
    let (rows, wide, high) = lay_out(menu);
    if rows.is_empty() {
        return told(menu, "menuDidClose:", &[]);
    }
    let k = point_scale();
    let flags = sdl::WINDOW_POPUP_MENU | sdl::WINDOW_NOT_FOCUSABLE | sdl::WINDOW_HIGH_PIXEL_DENSITY | sdl::WINDOW_TRANSPARENT;
    let units = |v: f64| (v * k).round() as i32;
    let win = unsafe { sdl::SDL_CreatePopupWindow(parent, units(x), units(y), units(wide), units(high), flags) };
    if win.is_null() {
        eprintln!("starlight-rt: menu: {}", sdl::error());
        return told(menu, "menuDidClose:", &[]);
    }
    bar().open.push(Open { menu: retain(menu), sdl: win, number: unsafe { sdl::SDL_GetWindowID(win) }, wide, high, rows, lit: None });
    paint(bar().open.last().unwrap());
}
fn paint(o: &Open) {
    let (ground, ink, border, mark) = colours();
    desk::paint_popup(o.sdl, o.wide, TEXT, |brush| {
        brush.block(0.0, 0.0, o.wide, o.high, 7.0, border);
        brush.block(1.0, 1.0, o.wide - 2.0, o.high - 2.0, 6.0, ground);
        for (i, r) in o.rows.iter().enumerate() {
            let middle = r.top + r.high / 2.0;
            if flag(r.item, "isSeparatorItem") {
                brush.line(&[(10.0, middle), (o.wide - 10.0, middle)], 1.0, border);
                continue;
            }
            let usable = enabled(o.menu, r.item);
            let lit = o.lit == Some(i) && usable;
            if lit {
                brush.block(EDGE, r.top, o.wide - 2.0 * EDGE, r.high, 4.0, mark);
            }
            let mut colour = if lit { [1.0; 4] } else { ink };
            if !usable {
                colour[3] = 0.4;
            }
            let base = middle + TEXT * 0.34;
            match msg0(r.item, sel("state")) as isize {
                0 => (),
                1 => brush.line(&[(11.0, middle), (14.5, middle + 3.5), (20.0, middle - 4.0)], 1.6, colour),
                _ => brush.line(&[(11.0, middle), (20.0, middle)], 1.6, colour),
            }
            brush.text(26.0, base, &text(r.item), colour);
            if msg0(r.item, sel("submenu")) != 0 {
                let x = o.wide - 17.0;
                brush.line(&[(x, middle - 4.0), (x + 4.0, middle), (x, middle + 4.0)], 1.4, colour);
            } else {
                let keys = keys(r.item);
                colour[3] *= 0.65;
                brush.text(o.wide - 14.0 - brush.width(&keys), base, &keys, colour);
            }
        }
    });
}
/// Closes the menus from this depth on, the innermost first.
fn close_from(depth: usize) {
    while bar().open.len() > depth {
        let o = bar().open.pop().unwrap();
        unsafe { sdl::SDL_DestroyWindow(o.sdl) };
        told(o.menu, "menuDidClose:", &[]);
        release(o.menu);
    }
}
pub fn close_all() {
    close_from(0);
    let b = bar();
    if b.at.take().is_some() {
        redraw(b.window);
    }
}
/// Opens the menu of a title of the bar.
fn drop_down(window: Id, at: usize) {
    close_all();
    let b = bar();
    (b.at, b.window) = (Some(at), window);
    redraw(window);
    let (menu, x) = (msg0(b.titles[at].item, sel("submenu")), b.titles[at].x);
    show(menu, w(window).sdl, x, HEIGHT - 1.0);
}
/// Marks a row of the menu at this depth and opens what hangs on it.
fn light(depth: usize, row: Option<usize>, unfold: bool) {
    let o = &mut bar().open[depth];
    if o.lit == row && (row.is_none() || !unfold) {
        return;
    }
    o.lit = row;
    let (menu, sdl, wide) = (o.menu, o.sdl, o.wide);
    let lit = row.map(|i| (o.rows[i].item, o.rows[i].top));
    paint(o);
    close_from(depth + 1);
    if let Some((item, top)) = lit.filter(|l| enabled(menu, l.0)) {
        told(menu, "menu:willHighlightItem:", &[item]);
        let submenu = msg0(item, sel("submenu"));
        if submenu != 0 && unfold {
            show(submenu, sdl, wide - 3.0, top - EDGE);
        }
    }
}
/// The user picked this item: all menus go, then its action runs.
fn pick(menu: Id, item: Id) {
    if !enabled(menu, item) || msg0(item, sel("submenu")) != 0 {
        return;
    }
    retain(item);
    let target = target_of(item);
    close_all();
    if target != 0 {
        msg1(target, msg0(item, sel("action")), item);
    }
    release(item);
}

// ---- shortcuts --------------------------------------------------------------------------------------

/// Is this key press the item's shortcut? `typed` is the key's text with Shift, `plain` without.
fn is_shortcut(key: &str, wants: usize, typed: &str, plain: &str, held: usize) -> bool {
    const SHIFT: usize = 1 << 17;
    const ALL: usize = SHIFT | 1 << 18 | 1 << 19 | 1 << 20;
    // Menus name the forward delete key by the character of the other one.
    let plain = if plain == "\u{F728}" { "\u{7F}" } else { plain };
    let (mut wants, held) = (wants & ALL, held & ALL);
    if !key.is_empty() && key == typed && typed != plain && wants == held & !SHIFT {
        return true; // Shift only made the character, as in Ctrl++
    }
    if key.chars().any(char::is_uppercase) {
        wants |= SHIFT;
    }
    !key.is_empty() && key.to_lowercase() == plain.to_lowercase() && wants == held
}
/// A key press goes to the menu bar before any window, as AppKit does it: Studio and Qt leave the shortcuts of their menus to that.
/// Not while a dialog is modal: AppKit greys the menus then, and Studio's own (not Qt's) would undo or close the place behind it.
/// True when a menu took the key.
pub fn key_equivalent(event: Id) -> bool {
    let e = ev(event);
    let special = matches!(e.chars_plain.chars().next(), Some('\u{7F}' | '\u{F700}'..='\u{F8FF}'));
    app().main_menu != 0 && !desk::modal_open() && (special || e.modifiers & (1 << 18 | 1 << 20) != 0) && offer(app().main_menu, event)
}
fn offer(menu: Id, event: Id) -> bool {
    let e = ev(event);
    // Qt looks for the shortcut itself, and lets the view with the keyboard have the key if that wants it (a text field, Ctrl+A).
    let delegate = msg0(menu, sel("delegate"));
    let ask = sel("menuHasKeyEquivalent:forEvent:target:action:");
    if delegate != 0 && responds_to(delegate, ask) {
        let (mut target, mut action): (Id, Sel) = (0, 0);
        if msg_n(delegate, ask, &[menu, event, &raw mut target as usize, &raw mut action as usize]) & 0xFF != 0 {
            if target != 0 && action != 0 {
                msg1(target, action, menu);
            }
            return true;
        }
    }
    for item in items(menu) {
        if flag(item, "isHidden") {
            continue;
        }
        let submenu = msg0(item, sel("submenu"));
        if submenu != 0 {
            if flag(item, "isEnabled") && offer(submenu, event) {
                return true;
            }
            continue;
        }
        let key = msg0(item, sel("keyEquivalent"));
        if key != 0 && is_shortcut(&string(key), msg0(item, sel("keyEquivalentModifierMask")), &e.chars, &e.chars_plain, e.modifiers) && enabled(menu, item) {
            pick(menu, item);
            return true;
        }
    }
    false
}

// ---- input ------------------------------------------------------------------------------------------

/// The pointer's place in points, from the top left of its window.
fn spot(e: &sdl::Event) -> (f64, f64) {
    let k = point_scale();
    (f64::from(e.f32(28)) / k, f64::from(e.f32(32)) / k)
}
fn title_at(window: Id, (x, y): (f64, f64)) -> Option<usize> {
    (y < strip(window) && !desk::blocked(window)).then(|| bar().titles.iter().position(|t| x >= t.x && x < t.x + t.wide)).flatten()
}
/// Takes what is meant for the bar or for an open menu.
pub fn handle(e: &sdl::Event, window: Id) -> bool {
    let kind = e.kind();
    let menu = bar().open.iter().position(|o| o.number == e.u32(16));
    let open = !bar().open.is_empty();
    match kind {
        sdl::EVENT_MOUSE_MOTION => {
            let at = spot(e);
            if let Some(depth) = menu {
                let o = &bar().open[depth];
                let row = o.rows.iter().position(|r| at.1 >= r.top && at.1 < r.top + r.high && at.0 >= 0.0 && at.0 < o.wide);
                if o.lit != row {
                    light(depth, row, true);
                }
                return true;
            }
            if window == 0 || strip(window) == 0.0 {
                return open;
            }
            let title = title_at(window, at);
            let b = bar();
            if std::mem::replace(&mut b.lit, title) != title {
                redraw(window);
            }
            if let Some(i) = title.filter(|_| b.at.is_some() && b.at != title && b.window == window) {
                drop_down(window, i);
            }
            open || at.1 < strip(window)
        }
        sdl::EVENT_MOUSE_BUTTON_DOWN | sdl::EVENT_MOUSE_BUTTON_UP => {
            let down = kind == sdl::EVENT_MOUSE_BUTTON_DOWN;
            if let Some(depth) = menu {
                let o = &bar().open[depth];
                if let Some(row) = o.lit.filter(|_| !down) {
                    pick(o.menu, o.rows[row].item);
                }
                return true;
            }
            let at = spot(e);
            let title = if window != 0 { title_at(window, at) } else { None };
            match title.filter(|_| down) {
                Some(i) if bar().at != Some(i) => drop_down(window, i),
                _ if down && open => close_all(),
                _ => (),
            }
            open || window != 0 && at.1 < strip(window)
        }
        sdl::EVENT_WINDOW_MOUSE_LEAVE if window != 0 => {
            if bar().lit.take().is_some() {
                redraw(window);
            }
            false
        }
        sdl::EVENT_WINDOW_FOCUS_LOST | sdl::EVENT_WINDOW_RESIZED | sdl::EVENT_WINDOW_MOVED if open && menu.is_none() => {
            close_all();
            false
        }
        sdl::EVENT_WINDOW_CLOSE_REQUESTED if menu.is_some() => {
            close_all(); // the desktop took the popup away: a click somewhere else
            true
        }
        sdl::EVENT_KEY_DOWN if open => {
            key(e.u32(24));
            true
        }
        sdl::EVENT_MOUSE_WHEEL | sdl::EVENT_KEY_UP => open,
        _ => menu.is_some(),
    }
}
/// Arrows, Enter and Esc in an open menu.
fn key(scancode: u32) {
    let b = bar();
    let depth = b.open.len() - 1;
    let o = &b.open[depth];
    let step = |by: isize| {
        let n = o.rows.len() as isize;
        let from = o.lit.map_or(if by > 0 { -1 } else { n }, |i| i as isize);
        (1..=n).map(|i| (from + by * i).rem_euclid(n) as usize).find(|&i| enabled(o.menu, o.rows[i].item))
    };
    let lit = o.lit.map(|i| o.rows[i].item);
    let submenu = lit.is_some_and(|i| msg0(i, sel("submenu")) != 0);
    let title = |by: isize| b.at.map(|at| (at as isize + by).rem_euclid(b.titles.len() as isize) as usize);
    match scancode {
        41 if depth > 0 => close_from(depth),
        41 => close_all(),
        81 => light(depth, step(1), false),
        82 => light(depth, step(-1), false),
        79 | 40 | 88 if submenu => {
            light(depth, o.lit, true);
            if bar().open.len() > depth + 1 {
                key(81); // the first row that can be used
            }
        }
        40 | 88 => {
            if let Some(item) = lit {
                pick(o.menu, item);
            }
        }
        80 if depth > 0 => close_from(depth),
        79 | 80 => {
            if let Some(at) = title(if scancode == 79 { 1 } else { -1 }) {
                drop_down(b.window, at);
            }
        }
        _ => (),
    }
}

// ---- menus that a program pops up itself, and actions -------------------------------------------------

/// Shows a menu at a point of a window (origin at the bottom left) and waits until it is closed.
fn pop_up(menu: Id, window: Id, at: Point) {
    let window = if window != 0 { window } else { app().key_window };
    if window == 0 || w(window).sdl.is_null() {
        return;
    }
    close_all();
    bar().window = window;
    show(menu, w(window).sdl, at.x, w(window).frame.size.h - at.y);
    while !bar().open.is_empty() {
        desk::wait(0.25);
    }
}
extern "C" fn menu_pop_up_context(_cls: Id, _: Sel, menu: Id, event: Id, view: Id) {
    let e = ev(event);
    let window = if e.window != 0 { e.window } else if view != 0 { v(view).window } else { 0 };
    pop_up(menu, window, e.location);
}
extern "C" fn menu_pop_up_at(this: Id, _: Sel, _item: Id, at: Point, view: Id) -> bool {
    if view != 0 {
        pop_up(this, v(view).window, desk::to_window(view, at));
    } else {
        let key = app().key_window;
        let o = if key != 0 { w(key).frame.origin } else { Point::default() };
        pop_up(this, key, Point { x: at.x - o.x, y: at.y - o.y });
    }
    true
}
extern "C" fn menu_cancel(_this: Id, _: Sel) {
    close_all();
}
extern "C" fn menu_size(this: Id, _: Sel) -> Size {
    let (_, w, h) = lay_out(this);
    Size { w, h }
}
extern "C" fn app_target(_this: Id, _: Sel, action: Sel) -> Id {
    target_for(action)
}
extern "C" fn app_target_to(_this: Id, _: Sel, action: Sel, to: Id, _from: Id) -> Id {
    if to != 0 { to } else { target_for(action) }
}
extern "C" fn app_send_action(_this: Id, _: Sel, action: Sel, to: Id, from: Id) -> bool {
    let target = if to != 0 { to } else { target_for(action) };
    let can = target != 0 && responds_to(target, action);
    if can {
        msg1(target, action, from);
    }
    can
}
/// Actions a program sends itself for an item (-performActionForItemAtIndex:).
extern "C" fn menu_perform(this: Id, _: Sel, at: usize) {
    if let Some(&item) = items(this).get(at) {
        pick(this, item);
    }
}
extern "C" fn item_is_highlighted(this: Id, _: Sel) -> bool {
    bar().open.iter().any(|o| o.lit.is_some_and(|i| o.rows[i].item == this))
}
extern "C" fn menu_bar_visible(_cls: Id, _: Sel) -> bool {
    true
}
extern "C" fn nothing(_this: Id, _: Sel) {}

pub fn define() {
    let methods = |class: &str, instance: &[(&str, usize)], of_class: &[(&str, usize)]| {
        let cls = class_named(class).unwrap();
        add_methods(cls, instance.iter().map(|&(n, f)| (sel(n), f)));
        add_methods(unsafe { (*cls).isa }, of_class.iter().map(|&(n, f)| (sel(n), f)));
    };
    methods("NSMenu", &[("popUpMenuPositioningItem:atLocation:inView:", menu_pop_up_at as *const () as usize), ("cancelTracking", menu_cancel as *const () as usize),
        ("cancelTrackingWithoutAnimation", menu_cancel as *const () as usize), ("size", menu_size as *const () as usize), ("update", nothing as *const () as usize),
        ("performActionForItemAtIndex:", menu_perform as *const () as usize)],
        &[("popUpContextMenu:withEvent:forView:", menu_pop_up_context as *const () as usize), ("menuBarVisible", menu_bar_visible as *const () as usize),
        ("setMenuBarVisible:", nothing as *const () as usize)]);
    methods("NSMenuItem", &[("isHighlighted", item_is_highlighted as *const () as usize)], &[]);
    methods("NSApplication", &[("targetForAction:", app_target as *const () as usize), ("targetForAction:to:from:", app_target_to as *const () as usize),
        ("sendAction:to:from:", app_send_action as *const () as usize)], &[]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_read_as_on_a_pc() {
        assert_eq!(shortcut("s", 1 << 20), "Ctrl+S");
        assert_eq!(shortcut("S", 1 << 20), "Ctrl+Shift+S");
        assert_eq!(shortcut("\u{F708}", 1 << 17 | 1 << 19), "Alt+Shift+F5");
        assert_eq!(shortcut("\u{F728}", 0), "Del");
        assert_eq!(shortcut("", 1 << 20), "");
    }
    #[test]
    fn which_key_is_which_shortcut() {
        let (shift, command) = (1 << 17, 1 << 20);
        assert!(is_shortcut("\u{F708}", 0, "\u{F708}", "\u{F708}", 1 << 16)); // F5 with Caps Lock on
        assert!(!is_shortcut("\u{F708}", 0, "\u{F708}", "\u{F708}", shift));
        assert!(is_shortcut("\u{F708}", shift, "\u{F708}", "\u{F708}", shift));
        assert!(is_shortcut("z", command, "z", "z", command) && !is_shortcut("z", command, "Z", "z", command | shift));
        assert!(is_shortcut("z", command | shift, "Z", "z", command | shift) && is_shortcut("Z", command, "Z", "z", command | shift));
        assert!(is_shortcut("+", command, "+", "=", command | shift));
        assert!(is_shortcut("\u{7F}", 0, "\u{F728}", "\u{F728}", 0) && !is_shortcut("", 0, "", "", 0));
    }
}
