//! AppKit menu actions are queued for application state after drawing.
use std::sync::{Arc, Mutex};
#[derive(Clone, Copy, Debug)]
pub enum Command {
    Show,
    Quit,
    Save,
    Feed,
    Inbox,
    Favorites,
    Archive,
    UpNext,
    QuickHits,
    DeepDives,
    Library,
    Feeds,
    Magazines,
    WhatsApp,
    ImportExport,
    Search,
    Cut,
    Copy,
    Paste,
    SelectAll,
    CheckForUpdates,
    ToggleAutomaticUpdates,
    /// Archive Inbox articles untouched for this many days (0 = never).
    InboxArchiveDays(u32),
    /// Turn Read on iPhone on or off.
    PhoneServer,
    PhoneKeepAwake,
    /// Show the phone link and its QR code.
    PhoneLink,
    DisplayPreferencesChanged,
}
static QUEUE: Mutex<Vec<Command>> = Mutex::new(Vec::new());
static WAKE: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);
fn push(command: Command) {
    if let Ok(mut queue) = QUEUE.lock()
        && queue.len() < 32
    {
        queue.push(command);
    }
    if let Ok(wake) = WAKE.lock()
        && let Some(wake) = wake.as_ref()
    {
        wake();
    }
}
pub fn drain() -> Vec<Command> {
    QUEUE
        .lock()
        .map(|mut q| std::mem::take(&mut *q))
        .unwrap_or_default()
}
/// A key NSWindow can belong to an inactive application. Winit's Focus
/// command skips activation in that state, so an explicit Show must activate
/// the application as well as reveal its window.
pub fn activate() {
    #[cfg(target_os = "macos")]
    if let Some(mtm) = objc2_foundation::MainThreadMarker::new() {
        #[allow(deprecated)]
        objc2_app_kit::NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    }
}
pub fn reduce_motion() -> bool {
    #[cfg(target_os = "macos")]
    {
        objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}
/// Open an http(s) or mailto link in the default app. egui's `open_url` is a
/// no-op here because egui-winit's `links` feature is not enabled.
pub fn open_url(url: &str) {
    let Ok(parsed) = url::Url::parse(url) else {
        return;
    };
    if !matches!(parsed.scheme(), "http" | "https" | "mailto") {
        return;
    }
    #[cfg(target_os = "macos")]
    if let Some(link) = objc2_foundation::NSURL::URLWithString(
        &objc2_foundation::NSString::from_str(parsed.as_str()),
    ) {
        objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&link);
    }
}
pub fn install(wake: Arc<dyn Fn() + Send + Sync>) {
    *WAKE.lock().expect("Menu wake lock") = Some(wake);
    macos::install();
}
#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use objc2::{
        MainThreadOnly, define_class, msg_send,
        rc::Retained,
        runtime::{AnyClass, AnyObject, Bool, MethodImplementation, Sel},
        sel,
    };
    use objc2_app_kit::{
        NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem, NSWorkspace,
        NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
    };
    use objc2_foundation::{MainThreadMarker, NSNotification, NSObject, NSString};
    use std::cell::OnceCell;
    thread_local! { static HANDLER: OnceCell<Retained<MenuHandler>> = const { OnceCell::new() }; }
    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind=MainThreadOnly]
        #[name="ReadingListMenuHandler"]
        struct MenuHandler;
        impl MenuHandler {
            #[unsafe(method(displayOptionsChanged:))]
            fn display_options_changed(&self, _notification: &NSNotification) {
                push(Command::DisplayPreferencesChanged);
            }
            #[unsafe(method(choose:))]
            fn choose(&self, sender: &NSMenuItem) {
                let edit_action=match sender.tag(){11=>Some(sel!(cut:)),12=>Some(sel!(copy:)),13=>Some(sel!(paste:)),14=>Some(sel!(selectAll:)),_=>None};
                if let Some(action)=edit_action{let app=NSApplication::sharedApplication(self.mtm());if let Some(first)=app.keyWindow().and_then(|w|w.firstResponder()){let native:bool=unsafe{msg_send![&first,isKindOfClass:objc2::class!(NSTextView)]};if native{unsafe{app.sendAction_to_from(action,Some(&first),None);}return;}}}
                let command = match sender.tag() { 0=>Command::Show,1=>Command::Quit,2=>Command::Save,3=>Command::Feed,4=>Command::Inbox,5=>Command::Archive,6=>Command::Feeds,7=>Command::Magazines,8=>Command::WhatsApp,9=>Command::ImportExport,10=>Command::Search,11=>Command::Cut,12=>Command::Copy,13=>Command::Paste,14=>Command::SelectAll,15=>Command::CheckForUpdates,16=>Command::ToggleAutomaticUpdates,17=>Command::Favorites,18=>Command::UpNext,19=>Command::QuickHits,20=>Command::DeepDives,21=>Command::Library,PHONE_TAG=>Command::PhoneServer,PHONE_AWAKE_TAG=>Command::PhoneKeepAwake,PHONE_LINK_TAG=>Command::PhoneLink,tag=>match inbox_archive_tags().find(|&(t,_)|t==tag){Some((_,days))=>Command::InboxArchiveDays(days),None=>return} };
                push(command);
            }
        }
    );
    extern "C-unwind" fn reopen(_: *mut AnyObject, _: Sel, _: *mut NSApplication, _: Bool) -> Bool {
        push(Command::Show);
        Bool::NO
    }
    extern "C-unwind" fn terminate(_: *mut AnyObject, _: Sel, _: *mut NSApplication) -> usize {
        push(Command::Quit);
        0
    }
    const UPDATES_TAG: isize = 15;
    const AUTOMATIC_UPDATES_TAG: isize = 16;
    const INBOX_ARCHIVE_TAG: isize = 25;
    const PHONE_TAG: isize = 26;
    const PHONE_AWAKE_TAG: isize = 27;
    const PHONE_LINK_TAG: isize = 28;
    const PHONE_MENU_TAG: isize = 29;
    /// Menu tags of the Inbox auto-archive choices and their days.
    fn inbox_archive_tags() -> impl Iterator<Item = (isize, u32)> {
        (22..).zip(crate::settings::INBOX_ARCHIVE_DAYS)
    }
    /// Check the Inbox auto-archive choice that matches `days`.
    pub fn set_inbox_archive_days(days: u32) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Some(menu) = NSApplication::sharedApplication(mtm)
            .mainMenu()
            .and_then(|bar| bar.itemAtIndex(0))
            .and_then(|item| item.submenu())
            .and_then(|menu| menu.itemWithTag(INBOX_ARCHIVE_TAG))
            .and_then(|item| item.submenu())
        else {
            return;
        };
        for (tag, choice) in inbox_archive_tags() {
            if let Some(item) = menu.itemWithTag(tag) {
                let state: isize = (choice == days).into();
                unsafe {
                    let _: () = msg_send![&item, setState: state];
                }
            }
        }
    }
    pub fn set_automatic_updates(on: bool) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        if let Some(item) = NSApplication::sharedApplication(mtm)
            .mainMenu()
            .and_then(|bar| bar.itemAtIndex(0))
            .and_then(|item| item.submenu())
            .and_then(|menu| menu.itemWithTag(AUTOMATIC_UPDATES_TAG))
        {
            let state: isize = on.into();
            unsafe {
                let _: () = msg_send![&item, setState: state];
            }
        }
    }
    /// Check the Read on iPhone choices and enable the link only while serving.
    pub fn set_phone(serving: bool, keep_awake: bool) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Some(menu) = NSApplication::sharedApplication(mtm)
            .mainMenu()
            .and_then(|bar| bar.itemAtIndex(0))
            .and_then(|item| item.submenu())
            .and_then(|menu| menu.itemWithTag(PHONE_MENU_TAG))
            .and_then(|item| item.submenu())
        else {
            return;
        };
        for (tag, on) in [(PHONE_TAG, serving), (PHONE_AWAKE_TAG, keep_awake)] {
            if let Some(item) = menu.itemWithTag(tag) {
                let state: isize = on.into();
                unsafe {
                    let _: () = msg_send![&item, setState: state];
                }
            }
        }
        if let Some(item) = menu.itemWithTag(PHONE_LINK_TAG) {
            item.setEnabled(serving);
        }
    }
    pub fn install() {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        HANDLER.with(|slot| {
            if slot.get().is_some() {
                return;
            }
            let handler: Retained<MenuHandler> =
                unsafe { msg_send![MenuHandler::alloc(mtm), init] };
            unsafe {
                NSWorkspace::sharedWorkspace()
                    .notificationCenter()
                    .addObserver_selector_name_object(
                        &handler,
                        sel!(displayOptionsChanged:),
                        Some(NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification),
                        None,
                    );
            }
            let app = NSApplication::sharedApplication(mtm);
            let bar = NSMenu::new(mtm);
            for (title, entries) in [
                (
                    "Reader",
                    vec![("Show Reader", "1", 0), ("Quit Reader", "q", 1)],
                ),
                ("File", vec![("Save Link…", "n", 2), ("Add Feed…", "N", 3)]),
                (
                    "View",
                    vec![
                        ("Inbox", "2", 4),
                        ("Up Next", "", 18),
                        ("Quick Hits", "", 19),
                        ("Deep Dives", "", 20),
                        ("Library", "", 21),
                        ("Favorites", "8", 17),
                        ("Archive", "3", 5),
                        ("Feeds", "4", 6),
                        ("Magazines", "5", 7),
                        ("WhatsApp", "6", 8),
                        ("Import / Export", "7", 9),
                        ("Search", "f", 10),
                    ],
                ),
            ] {
                let top = NSMenuItem::new(mtm);
                top.setTitle(&NSString::from_str(title));
                let menu = NSMenu::new(mtm);
                menu.setTitle(&NSString::from_str(title));
                menu.setAutoenablesItems(false);
                for (label, key, tag) in entries {
                    let item = unsafe {
                        NSMenuItem::initWithTitle_action_keyEquivalent(
                            NSMenuItem::alloc(mtm),
                            &NSString::from_str(label),
                            Some(sel!(choose:)),
                            &NSString::from_str(key),
                        )
                    };
                    item.setTag(tag);
                    item.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
                    unsafe {
                        item.setTarget(Some(&handler));
                    }
                    menu.addItem(&item);
                }
                top.setSubmenu(Some(&menu));
                bar.addItem(&top);
            }
            let top = NSMenuItem::new(mtm);
            top.setTitle(&NSString::from_str("Edit"));
            let edit = NSMenu::new(mtm);
            edit.setAutoenablesItems(false);
            for (label, key, action) in [
                ("Undo", "z", sel!(undo:)),
                ("Redo", "Z", sel!(redo:)),
                ("Cut", "x", sel!(cut:)),
                ("Copy", "c", sel!(copy:)),
                ("Paste", "v", sel!(paste:)),
                ("Select All", "a", sel!(selectAll:)),
            ] {
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        &NSString::from_str(label),
                        Some(action),
                        &NSString::from_str(key),
                    )
                };
                if let Some(tag) = match label {
                    "Cut" => Some(11),
                    "Copy" => Some(12),
                    "Paste" => Some(13),
                    "Select All" => Some(14),
                    _ => None,
                } {
                    item.setTag(tag);
                    unsafe {
                        item.setTarget(Some(&handler));
                        item.setAction(Some(sel!(choose:)));
                    }
                }
                edit.addItem(&item);
            }
            top.setSubmenu(Some(&edit));
            bar.insertItem_atIndex(&top, 2);
            // The standard panel reads the bundle's version strings, which the
            // packaging script derives from Cargo.toml and the Git history.
            if let Some(app_menu) = bar.itemAtIndex(0).and_then(|item| item.submenu()) {
                let about = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        &NSString::from_str("About Reader"),
                        Some(sel!(orderFrontStandardAboutPanel:)),
                        &NSString::from_str(""),
                    )
                };
                app_menu.insertItem_atIndex(&about, 0);
                for (index, (label, tag)) in [
                    ("Check for Updates…", UPDATES_TAG),
                    ("Check for Updates Automatically", AUTOMATIC_UPDATES_TAG),
                ]
                .into_iter()
                .enumerate()
                {
                    let item = unsafe {
                        NSMenuItem::initWithTitle_action_keyEquivalent(
                            NSMenuItem::alloc(mtm),
                            &NSString::from_str(label),
                            Some(sel!(choose:)),
                            &NSString::from_str(""),
                        )
                    };
                    item.setTag(tag);
                    unsafe {
                        item.setTarget(Some(&handler));
                    }
                    app_menu.insertItem_atIndex(&item, index as isize + 1);
                }
                app_menu.insertItem_atIndex(&NSMenuItem::separatorItem(mtm), 3);
                let archive = NSMenu::new(mtm);
                archive.setAutoenablesItems(false);
                for (tag, days) in inbox_archive_tags() {
                    let label = match days {
                        0 => "Never".to_owned(),
                        days => format!("After {days} Days"),
                    };
                    let item = unsafe {
                        NSMenuItem::initWithTitle_action_keyEquivalent(
                            NSMenuItem::alloc(mtm),
                            &NSString::from_str(&label),
                            Some(sel!(choose:)),
                            &NSString::from_str(""),
                        )
                    };
                    item.setTag(tag);
                    unsafe {
                        item.setTarget(Some(&handler));
                    }
                    archive.addItem(&item);
                }
                let item = NSMenuItem::new(mtm);
                item.setTitle(&NSString::from_str("Archive Untouched Inbox Articles"));
                item.setTag(INBOX_ARCHIVE_TAG);
                item.setSubmenu(Some(&archive));
                app_menu.insertItem_atIndex(&item, 4);
                let phone = NSMenu::new(mtm);
                phone.setAutoenablesItems(false);
                for (label, tag) in [
                    ("Serve Library to iPhone", PHONE_TAG),
                    ("Keep Mac Awake While Serving", PHONE_AWAKE_TAG),
                    ("Show iPhone Link…", PHONE_LINK_TAG),
                ] {
                    let item = unsafe {
                        NSMenuItem::initWithTitle_action_keyEquivalent(
                            NSMenuItem::alloc(mtm),
                            &NSString::from_str(label),
                            Some(sel!(choose:)),
                            &NSString::from_str(""),
                        )
                    };
                    item.setTag(tag);
                    unsafe {
                        item.setTarget(Some(&handler));
                    }
                    phone.addItem(&item);
                }
                let item = NSMenuItem::new(mtm);
                item.setTitle(&NSString::from_str("Read on iPhone"));
                item.setTag(PHONE_MENU_TAG);
                item.setSubmenu(Some(&phone));
                app_menu.insertItem_atIndex(&item, 5);
                app_menu.insertItem_atIndex(&NSMenuItem::separatorItem(mtm), 6);
            }
            app.setMainMenu(Some(&bar));
            if let Some(delegate) = app.delegate() {
                let object: &AnyObject = AsRef::<AnyObject>::as_ref(&*delegate);
                let class = object.class() as *const AnyClass as *mut AnyClass;
                // Winit owns this delegate throughout this process. Only these application
                // lifecycle selectors are adapted; window/event methods remain Winit's.
                unsafe {
                    objc2::ffi::class_addMethod(
                        class,
                        sel!(applicationShouldHandleReopen:hasVisibleWindows:),
                        (reopen
                            as extern "C-unwind" fn(
                                *mut AnyObject,
                                Sel,
                                *mut NSApplication,
                                Bool,
                            ) -> Bool)
                            .__imp(),
                        c"B@:@B".as_ptr(),
                    );
                    objc2::ffi::class_replaceMethod(
                        class,
                        sel!(applicationShouldTerminate:),
                        (terminate
                            as extern "C-unwind" fn(
                                *mut AnyObject,
                                Sel,
                                *mut NSApplication,
                            ) -> usize)
                            .__imp(),
                        c"Q@:@".as_ptr(),
                    );
                }
            }
            let _ = slot.set(handler);
        });
    }
}
#[cfg(not(target_os = "macos"))]
mod macos {
    pub fn install() {}
    pub fn set_automatic_updates(_: bool) {}
    pub fn set_inbox_archive_days(_: u32) {}
    pub fn set_phone(_: bool, _: bool) {}
}
/// Show whether launch update checks are on as the menu item's checkmark.
pub fn set_automatic_updates(on: bool) {
    macos::set_automatic_updates(on);
}
/// Check the Inbox auto-archive choice in the menu.
pub fn set_inbox_archive_days(days: u32) {
    macos::set_inbox_archive_days(days);
}
/// Show Read on iPhone's state in the menu.
pub fn set_phone(serving: bool, keep_awake: bool) {
    macos::set_phone(serving, keep_awake);
}

pub fn clipboard_text() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
        unsafe {
            NSPasteboard::generalPasteboard()
                .stringForType(NSPasteboardTypeString)
                .map(|s| s.to_string())
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}
