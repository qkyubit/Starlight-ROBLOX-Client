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
extern "C" fn constraint_new(_cls: Id, _: Sel) -> Id {
    autorelease(new_of("NSLayoutConstraint"))
}
extern "C" fn constraints_activate(_cls: Id, _: Sel, _list: Id) {}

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
        m! { "setActive:" => ignore1, "setPriority:" => ignore1 },
        m! { "constraintWithItem:attribute:relatedBy:toItem:attribute:multiplier:constant:" => constraint_new,
             "activateConstraints:" => constraints_activate, "deactivateConstraints:" => constraints_activate },
    );
}
extern "C" fn stack_add_view_1(this: Id, s_: Sel, view: Id) {
    view_add_subview(this, s_, view);
}
