//! macOS services used by the shared application menu and the in-window command path.

/// `app.hide` / `app.hideOthers` / `app.showAll` through NSApplication (main thread only).
pub fn app_action(id: &str) -> bool {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let app = NSApplication::sharedApplication(mtm);
    match id {
        "app.hide" => app.hide(None),
        "app.hideOthers" => app.hideOtherApplications(None),
        "app.showAll" => app.unhideAllApplications(None),
        _ => return false,
    }
    true
}

/// The general pasteboard's text.
pub fn clipboard_text() -> Option<String> {
    use objc2_app_kit::NSPasteboard;
    // NSPasteboardTypeString's value (the UTI), without touching the extern static.
    let ty = objc2_foundation::NSString::from_str("public.utf8-plain-text");
    NSPasteboard::generalPasteboard().stringForType(&ty).map(|s| s.to_string())
}
