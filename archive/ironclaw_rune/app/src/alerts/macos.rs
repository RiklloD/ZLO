//! System notifications through `UNUserNotificationCenter`: showing one and
//! handling the click on it.
//! Everything here runs on the main thread (Rune handlers and AppKit
//! delegate callbacks). Without an app bundle the notification center
//! refuses to start (it raises), so nothing is posted then.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char};
use std::sync::OnceLock;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject};
use objc2::{ClassType, define_class, msg_send};
use rune::AppHandle;

use super::{Button, Post};
use crate::state::State;

#[link(name = "UserNotifications", kind = "framework")]
unsafe extern "C" {}

/// The app, for routing a click back to its state.
static APP: OnceLock<AppHandle<State>> = OnceLock::new();

/// The buttons of the newest notifications, by their tag. The center knows
/// them as categories, handed over all at once; one that is not among them
/// any more loses its buttons and keeps its click.
const CATEGORIES: usize = 24;
thread_local! {
    static BUTTONS: RefCell<Vec<(String, Vec<Button>)>> = const { RefCell::new(Vec::new()) };
}

/// The action a plain click carries (`UNNotificationDefaultActionIdentifier`).
const CLICK_ACTION: &str = "com.apple.UNNotificationDefaultActionIdentifier";
/// What a button's action identifier starts with, before the button's own id.
const BUTTON_ACTION: &str = "button-";

/// UNAuthorizationOptionBadge | Sound | Alert.
const AUTH_OPTIONS: usize = 1 | 2 | 4;
/// UNNotificationPresentationOptionList | Banner | Sound: show while in front.
const PRESENT_OPTIONS: usize = (1 << 3) | (1 << 4) | (1 << 1);

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "ZLORuneNotificationDelegate"]
    struct Delegate;

    impl Delegate {
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: *mut AnyObject,
            response: *mut AnyObject,
            handler: &block2::Block<dyn Fn()>,
        ) {
            if let Some(tag) = unsafe { response_tag(response) }
                && let Some(app) = APP.get()
            {
                let action = unsafe { response_action(response) };
                let button = action
                    .as_deref()
                    .and_then(|a| a.strip_prefix(BUTTON_ACTION))
                    .map(str::to_string);
                match (button, action.as_deref()) {
                    // The window stays where it is, unless ZLO shows what
                    // the button is for.
                    (Some(button), _) => app.update(move |s, tx| {
                        if crate::workspace::alert_pressed(s, &tag, &button, tx) {
                            app.open();
                        }
                    }),
                    (None, Some(CLICK_ACTION) | None) => {
                        app.open();
                        app.update(move |s, tx| crate::workspace::alert_clicked(s, &tag, tx));
                    }
                    // Dismissed.
                    (None, Some(_)) => {}
                }
            }
            handler.call(());
        }

        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: *mut AnyObject,
            _notification: *mut AnyObject,
            handler: &block2::Block<dyn Fn(usize)>,
        ) {
            handler.call((PRESENT_OPTIONS,));
        }
    }
);

/// `response.actionIdentifier`: which button, or the plain click.
unsafe fn response_action(response: *mut AnyObject) -> Option<String> {
    if response.is_null() {
        return None;
    }
    let id: *mut AnyObject = unsafe { msg_send![response, actionIdentifier] };
    unsafe { string_of(id) }
}

/// `response.notification.request.identifier`.
unsafe fn response_tag(response: *mut AnyObject) -> Option<String> {
    if response.is_null() {
        return None;
    }
    unsafe {
        let notification: *mut AnyObject = msg_send![response, notification];
        if notification.is_null() {
            return None;
        }
        let request: *mut AnyObject = msg_send![notification, request];
        if request.is_null() {
            return None;
        }
        let id: *mut AnyObject = msg_send![request, identifier];
        string_of(id)
    }
}

unsafe fn string_of(ns: *mut AnyObject) -> Option<String> {
    if ns.is_null() {
        return None;
    }
    let utf8: *const c_char = unsafe { msg_send![ns, UTF8String] };
    if utf8.is_null() {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(utf8) }
            .to_string_lossy()
            .into_owned(),
    )
}

fn ns_string(s: &str) -> Option<*mut AnyObject> {
    let c = CString::new(s.replace('\0', " ")).ok()?;
    let class = AnyClass::get(c"NSString")?;
    let ns: *mut AnyObject = unsafe { msg_send![class, stringWithUTF8String: c.as_ptr()] };
    (!ns.is_null()).then_some(ns)
}

/// The notification center, when this process may use one (it runs from a
/// bundle); `None` with a debug line otherwise.
fn center() -> Option<*mut AnyObject> {
    let bundle_class = AnyClass::get(c"NSBundle")?;
    let bundle: *mut AnyObject = unsafe { msg_send![bundle_class, mainBundle] };
    let id: *mut AnyObject = if bundle.is_null() {
        std::ptr::null_mut()
    } else {
        unsafe { msg_send![bundle, bundleIdentifier] }
    };
    if id.is_null() {
        tracing::debug!("not running from an app bundle: system notifications are off");
        return None;
    }
    let class = AnyClass::get(c"UNUserNotificationCenter")?;
    let center: *mut AnyObject = unsafe { msg_send![class, currentNotificationCenter] };
    (!center.is_null()).then_some(center)
}

pub(super) fn install(handle: AppHandle<State>) {
    let _ = APP.set(handle);
    let Some(center) = center() else { return };
    // The center holds its delegate weakly: this one lives for the process.
    let delegate: Retained<Delegate> = unsafe { msg_send![Delegate::class(), new] };
    let delegate = Retained::into_raw(delegate);
    unsafe {
        let _: () = msg_send![center, setDelegate: delegate as *mut AnyObject];
    }
    let done = RcBlock::new(|granted: Bool, _error: *mut AnyObject| {
        if !granted.as_bool() {
            tracing::debug!("system notifications not allowed");
        }
    });
    unsafe {
        let _: () = msg_send![
            center,
            requestAuthorizationWithOptions: AUTH_OPTIONS,
            completionHandler: &*done
        ];
    }
}

/// An `NSArray` of `items`, which are all non-null.
fn ns_array(items: &[*mut AnyObject]) -> Option<*mut AnyObject> {
    let class = AnyClass::get(c"NSArray")?;
    let array: *mut AnyObject =
        unsafe { msg_send![class, arrayWithObjects: items.as_ptr(), count: items.len()] };
    (!array.is_null()).then_some(array)
}

/// The category that puts `buttons` on the notification `tag`.
fn category(tag: &str, buttons: &[Button]) -> Option<*mut AnyObject> {
    let action_class = AnyClass::get(c"UNNotificationAction")?;
    let category_class = AnyClass::get(c"UNNotificationCategory")?;
    let actions = buttons
        .iter()
        .map(|button| {
            let id = ns_string(&format!("{BUTTON_ACTION}{}", button.id))?;
            let label = ns_string(&button.label)?;
            let action: *mut AnyObject = unsafe {
                msg_send![
                    action_class,
                    actionWithIdentifier: id,
                    title: label,
                    options: 0usize
                ]
            };
            (!action.is_null()).then_some(action)
        })
        .collect::<Option<Vec<_>>>()?;
    let (id, actions, intents) = (ns_string(tag)?, ns_array(&actions)?, ns_array(&[])?);
    let category: *mut AnyObject = unsafe {
        msg_send![
            category_class,
            categoryWithIdentifier: id,
            actions: actions,
            intentIdentifiers: intents,
            options: 0usize
        ]
    };
    (!category.is_null()).then_some(category)
}

/// Tell the center about the buttons of the notification `tag`, beside those
/// of the ones before it. Whether it knows them now.
fn offer(center: *mut AnyObject, tag: &str, buttons: &[Button]) -> bool {
    let Some(set_class) = AnyClass::get(c"NSSet") else {
        return false;
    };
    BUTTONS.with_borrow_mut(|all| {
        if all.len() >= CATEGORIES {
            all.remove(0);
        }
        all.push((tag.to_string(), buttons.to_vec()));
        let known: Vec<_> = all.iter().filter_map(|(t, b)| category(t, b)).collect();
        let Some(array) = ns_array(&known) else {
            return false;
        };
        unsafe {
            let set: *mut AnyObject = msg_send![set_class, setWithArray: array];
            if set.is_null() {
                return false;
            }
            let _: () = msg_send![center, setNotificationCategories: set];
        }
        true
    })
}

pub(super) fn post(post: &Post) {
    let Some(center) = center() else { return };
    let (tag, title, body) = (&post.tag, &post.title, &post.body);
    let offered = !post.buttons.is_empty() && offer(center, tag, &post.buttons);
    let (Some(content_class), Some(request_class)) = (
        AnyClass::get(c"UNMutableNotificationContent"),
        AnyClass::get(c"UNNotificationRequest"),
    ) else {
        return;
    };
    let (Some(tag), Some(title), Some(body)) = (ns_string(tag), ns_string(title), ns_string(body))
    else {
        return;
    };
    unsafe {
        let content: *mut AnyObject = msg_send![content_class, new];
        if content.is_null() {
            return;
        }
        let _: () = msg_send![content, setTitle: title];
        let _: () = msg_send![content, setBody: body];
        if offered {
            // The category has the notification's own tag.
            let _: () = msg_send![content, setCategoryIdentifier: tag];
        }
        let request: *mut AnyObject = msg_send![
            request_class,
            requestWithIdentifier: tag,
            content: content,
            trigger: std::ptr::null_mut::<AnyObject>()
        ];
        let _: () = msg_send![content, release];
        if request.is_null() {
            return;
        }
        let done = RcBlock::new(|error: *mut AnyObject| {
            if !error.is_null() {
                tracing::debug!("system notification refused");
            }
        });
        let _: () = msg_send![
            center,
            addNotificationRequest: request,
            withCompletionHandler: &*done
        ];
    }
}
