//! macOS-specific fixes.
//!
//! winit's built-in menu wires "Quit" (⌘Q) straight to `terminate:`, so the process ends immediately and the window never gets a close request,
//! and our quit confirmation never gets a chance to show. Here we change that menu item's action to `performClose:`: it goes to the first responder
//! (i.e. the current window), via `windowShouldClose:` → winit's CloseRequested → the confirmation dialog in App,
//! exactly the same path as clicking the ✕ at the window's top left. Closing the last window quits anyway, so the semantics are unchanged.

use objc2::{sel, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSMenu};

/// Returns true once found and fixed; false if the menu isn't built yet, and the caller retries next frame
pub fn redirect_quit_to_close() -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let app = NSApplication::sharedApplication(mtm);
    let Some(menu) = app.mainMenu() else { return false };
    patch(&menu)
}

fn patch(menu: &NSMenu) -> bool {
    let mut found = false;
    for item in menu.itemArray().iter() {
        if item.action() == Some(sel!(terminate:)) {
            // SAFETY: performClose: is a standard NSWindow action; with a nil target it's resolved through the responder chain
            unsafe { item.setAction(Some(sel!(performClose:))) };
            found = true;
        }
        if let Some(sub) = item.submenu() {
            found |= patch(&sub);
        }
    }
    found
}
