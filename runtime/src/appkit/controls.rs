//! NSViewController and the AppKit controls Roblox's in-app browser builds (buttons, labels,
//! boxes, stack views, spinners). They are real NSViews, so the view tree, and with it the
//! web view's window, stays intact; nothing of theirs is drawn (the SDL window shows only GL).

use super::*;

macro_rules! m {
    ($($name:literal => $f:expr),* $(,)?) => { &[$(($name, $f as *const () as usize)),*] };
}

struct Controller {
    view: Id,
    title: Id,
}
impl Drop for Controller {
    fn drop(&mut self) {
        release(self.view);
        release(self.title);
    }
}
fn controller(this: Id) -> &'static mut Controller {
    if state::<Controller>(this).is_none() {
        set_state(this, Controller { view: 0, title: 0 });
    }
    state::<Controller>(this).unwrap()
}
/// -view: loads the view on first use (-loadView, then -viewDidLoad), as AppKit does.
extern "C" fn vc_view(this: Id, _: Sel) -> Id {
    if controller(this).view == 0 {
        msg0(this, sel("loadView"));
        if controller(this).view != 0 {
            msg0(this, sel("viewDidLoad"));
        }
    }
    controller(this).view
}
extern "C" fn vc_set_view(this: Id, _: Sel, view: Id) {
    let c = controller(this);
    release(std::mem::replace(&mut c.view, retain(view)));
}
/// No nibs: the default -loadView makes an empty view.
extern "C" fn vc_load_view(this: Id, _: Sel) {
    let view = msg0(class_named("NSView").unwrap() as Id, sel("alloc"));
    let view = view_init_frame(view, sel("initWithFrame:"), Rect::default());
    vc_set_view(this, sel("setView:"), view);
    release(view);
}
extern "C" fn vc_is_view_loaded(this: Id, _: Sel) -> bool {
    controller(this).view != 0
}
extern "C" fn vc_title(this: Id, _: Sel) -> Id {
    controller(this).title
}
extern "C" fn vc_set_title(this: Id, _: Sel, title: Id) {
    let c = controller(this);
    release(std::mem::replace(&mut c.title, msg0(title, sel("copy"))));
}
extern "C" fn nothing(_this: Id, _: Sel) {}
extern "C" fn ignore1(_this: Id, _: Sel, _a: usize) {}
extern "C" fn ignore2(_this: Id, _: Sel, _a: usize, _b: usize) {}
extern "C" fn nil(_this: Id, _: Sel) -> Id {
    0
}
extern "C" fn empty_string(_this: Id, _: Sel) -> Id {
    s("")
}

fn new_view(class: &str) -> Id {
    let v = msg0(class_named(class).unwrap() as Id, sel("alloc"));
    autorelease(view_init_frame(v, sel("initWithFrame:"), Rect::default()))
}
extern "C" fn button_with_image(cls: Id, _: Sel, _image: Id, _target: Id, _action: Sel) -> Id {
    new_view(&class_name(cls as *mut Class))
}
extern "C" fn button_with_title(cls: Id, _: Sel, _title: Id, _target: Id, _action: Sel) -> Id {
    new_view(&class_name(cls as *mut Class))
}
extern "C" fn label_with_string(cls: Id, _: Sel, _text: Id) -> Id {
    new_view(&class_name(cls as *mut Class))
}
extern "C" fn stack_add_view(this: Id, s_: Sel, view: Id, _gravity: isize) {
    view_add_subview(this, s_, view);
}

/// A layout constraint. There is no layout engine: only `insets` reads them, for the views whose place matters.
struct Constraint {
    first: Id,
    first_attribute: isize,
    second: Id,
    second_attribute: isize,
    constant: f64,
}
/// Active constraints. Unretained: Roblox keeps the ones it changes later, and those are the ones `insets` needs.
static ACTIVE: Mutex<Vec<Id>> = Mutex::new(Vec::new());
impl Drop for Constraint {
    fn drop(&mut self) {
        let me = self as *mut Constraint as usize;
        ACTIVE.lock().unwrap().retain(|&c| state::<Constraint>(c).is_some_and(|s| s as *mut Constraint as usize != me));
    }
}
#[allow(clippy::too_many_arguments)]
extern "C" fn constraint_new(_cls: Id, _: Sel, first: Id, first_attribute: isize, _relation: isize, second: Id, second_attribute: isize, _multiplier: f64, constant: f64) -> Id {
    let c = new_of("NSLayoutConstraint");
    set_state(c, Constraint { first, first_attribute, second, second_attribute, constant });
    autorelease(c)
}
extern "C" fn constraint_set_active(this: Id, _: Sel, yes: bool) {
    let mut active = ACTIVE.lock().unwrap();
    active.retain(|&c| c != this);
    if yes {
        active.push(this);
    }
}
extern "C" fn constraint_constant(this: Id, _: Sel) -> f64 {
    state::<Constraint>(this).map_or(0.0, |c| c.constant)
}
extern "C" fn constraint_set_constant(this: Id, _: Sel, constant: f64) {
    if let Some(c) = state::<Constraint>(this) {
        c.constant = constant;
    }
}
extern "C" fn constraints_activate(_cls: Id, s_: Sel, list: Id) {
    items(list).clone().into_iter().for_each(|c| constraint_set_active(c, s_, true));
}
extern "C" fn constraints_deactivate(_cls: Id, s_: Sel, list: Id) {
    items(list).clone().into_iter().for_each(|c| constraint_set_active(c, s_, false));
}
/// A view left its superview: its constraints no longer hold.
pub fn forget_constraints(view: Id) {
    ACTIVE.lock().unwrap().retain(|&c| state::<Constraint>(c).is_some_and(|c| c.first != view && c.second != view));
}
/// How far inside `view` its content sits (left, right, top, bottom, in points): the largest inset of the subviews
/// tied to each edge. None when no active constraint ties anything to `view`'s edges.
pub fn insets(view: Id) -> Option<[f64; 4]> {
    let mut out: Option<[f64; 4]> = None;
    for &c in ACTIVE.lock().unwrap().iter() {
        let Some(c) = state::<Constraint>(c).filter(|c| c.second == view) else { continue };
        // child.edge = view.edge + constant. Attributes: 1 left, 2 right, 3 top, 4 bottom, 5 leading, 6 trailing.
        let (i, inward) = match (c.first_attribute, c.second_attribute) {
            (1 | 5, 1 | 5) => (0, c.constant),
            (2 | 6, 2 | 6) => (1, -c.constant),
            (3, 3) => (2, c.constant),
            (4, 4) => (3, -c.constant),
            _ => continue,
        };
        let edges = out.get_or_insert([0.0; 4]);
        edges[i] = edges[i].max(inward);
    }
    out
}

pub fn install() {
    let object = class_named("NSObject");
    let responder = class_named("NSResponder");
    define_class(
        "NSViewController",
        responder,
        8,
        m! { "view" => vc_view, "setView:" => vc_set_view, "loadView" => vc_load_view, "isViewLoaded" => vc_is_view_loaded,
             "title" => vc_title, "setTitle:" => vc_set_title, "viewDidLoad" => nothing, "viewWillAppear" => nothing,
             "viewDidAppear" => nothing, "viewWillDisappear" => nothing, "viewDidDisappear" => nothing,
             "viewWillLayout" => nothing, "viewDidLayout" => nothing, "updateViewConstraints" => nothing,
             "representedObject" => nil, "setRepresentedObject:" => ignore1 },
        &[],
    );
    let view = class_named("NSView");
    // Appearance setters: accepted and dropped.
    let control_methods = m! {
        "setTarget:" => ignore1, "setAction:" => ignore1, "setImage:" => ignore1, "setAlternateImage:" => ignore1,
        "image" => nil, "alternateImage" => nil, "setStringValue:" => ignore1, "stringValue" => empty_string,
        "setTitle:" => ignore1, "setFont:" => ignore1, "setTextColor:" => ignore1, "setAlignment:" => ignore1,
        "setEditable:" => ignore1, "setSelectable:" => ignore1, "setBordered:" => ignore1, "setBezeled:" => ignore1,
        "setDrawsBackground:" => ignore1, "setBackgroundColor:" => ignore1, "setEnabled:" => ignore1,
        "setButtonType:" => ignore1, "setBezelStyle:" => ignore1, "setTransparent:" => ignore1,
        "setContentTintColor:" => ignore1, "highlight:" => ignore1, "setImageScaling:" => ignore1,
        "setPlaceholderString:" => ignore1, "setDelegate:" => ignore1, "setToolTip:" => ignore1,
        "setLineBreakMode:" => ignore1, "setMaximumNumberOfLines:" => ignore1, "sizeToFit" => nothing,
    };
    let control = define_class("NSControl", view, 8, control_methods, &[]);
    define_class("NSButton", Some(control), 8, &[], m! { "buttonWithImage:target:action:" => button_with_image,
        "buttonWithTitle:target:action:" => button_with_title });
    let field = define_class("NSTextField", Some(control), 8, &[], m! { "labelWithString:" => label_with_string,
        "textFieldWithString:" => label_with_string, "wrappingLabelWithString:" => label_with_string });
    define_class("NSSearchField", Some(field), 8, &[], &[]);
    define_class(
        "NSBox",
        view,
        8,
        m! { "setBoxType:" => ignore1, "setFillColor:" => ignore1, "setBorderColor:" => ignore1, "setBorderWidth:" => ignore1,
             "setCornerRadius:" => ignore1, "setTitlePosition:" => ignore1, "setContentView:" => stack_add_view_1,
             "setTransparent:" => ignore1 },
        &[],
    );
    define_class(
        "NSStackView",
        view,
        8,
        m! { "addView:inGravity:" => stack_add_view, "addArrangedSubview:" => stack_add_view_1, "setOrientation:" => ignore1,
             "setDistribution:" => ignore1, "setAlignment:" => ignore1, "setDetachesHiddenViews:" => ignore1,
             "setSpacing:" => ignore1, "setEdgeInsets:" => ignore1, "setHuggingPriority:forOrientation:" => ignore2 },
        &[],
    );
    define_class(
        "NSProgressIndicator",
        view,
        8,
        m! { "startAnimation:" => ignore1, "stopAnimation:" => ignore1, "setIndeterminate:" => ignore1, "setStyle:" => ignore1,
             "setDisplayedWhenStopped:" => ignore1, "setControlSize:" => ignore1, "setDoubleValue:" => ignore1 },
        &[],
    );
    define_class(
        "NSLayoutConstraint",
        object,
        8,
        m! { "setActive:" => constraint_set_active, "setPriority:" => ignore1, "constant" => constraint_constant,
             "setConstant:" => constraint_set_constant },
        m! { "constraintWithItem:attribute:relatedBy:toItem:attribute:multiplier:constant:" => constraint_new,
             "activateConstraints:" => constraints_activate, "deactivateConstraints:" => constraints_deactivate },
    );
}
extern "C" fn stack_add_view_1(this: Id, s_: Sel, view: Id) {
    view_add_subview(this, s_, view);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insets_follow_active_constraints() {
        crate::objc::foundation::init();
        super::super::install();
        let (panel, bar, page) = (new_view("NSView"), new_view("NSBox"), new_view("NSView"));
        let tie = |view, attribute, constant| constraint_new(0, 0, view, attribute, 0, panel, attribute, 1.0, constant);
        let (left, top, bottom) = (tie(bar, 1, 0.0), tie(bar, 3, 5.0), tie(page, 4, 0.0));
        assert_eq!(insets(panel), None);
        constraints_activate(0, 0, array(vec![left, top, bottom]));
        constraint_set_constant(left, 0, 60.0);
        constraint_set_constant(bottom, 0, -10.0);
        assert_eq!(insets(panel), Some([60.0, 0.0, 5.0, 10.0]));
        forget_constraints(bar);
        assert_eq!(insets(panel), Some([0.0, 0.0, 0.0, 10.0]));
    }
    #[test]
    fn appearance_picks_the_dark_name() {
        crate::objc::foundation::init();
        let names = [s("NSAppearanceNameAqua"), s("NSAppearanceNameDarkAqua")];
        assert_eq!(best_appearance(&names, true), names[1]);
        assert_eq!(best_appearance(&names, false), names[0]);
        assert_eq!(best_appearance(&names[..1], true), names[0]);
    }
}
