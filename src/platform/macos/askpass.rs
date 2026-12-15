//! Only the OpenSSH helper process creates a secure field. The secret never
//! crosses the platform API or enters the main file manager's memory.
use crate::tr;
use objc2::{MainThreadOnly, rc::autoreleasepool};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSApplication, NSApplicationActivationPolicy,
    NSSecureTextField,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString};
use std::io::{self, Write};

pub(crate) fn from_ssh() -> bool {
    let mut buffer = [0u8; 4096];
    // SAFETY: proc_pidpath writes at most the provided buffer size.
    let len = unsafe {
        libc::proc_pidpath(
            libc::getppid(),
            buffer.as_mut_ptr().cast(),
            buffer.len() as u32,
        )
    };
    len > 0 && buffer.split(|b| *b == 0).next() == Some(super::process::SSH.as_bytes())
}

pub(crate) fn prompt_user(target: &str) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    autoreleasepool(|pool| {
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        app.finishLaunching();
        let dialog = NSAlert::new(mtm);
        dialog.setMessageText(&NSString::from_str(&tr::profiles::password_for(&target)));
        dialog.setInformativeText(&NSString::from_str(tr::profiles::PASSWORD_NOTE.get()));
        let field = NSSecureTextField::initWithFrame(
            NSSecureTextField::alloc(mtm),
            NSRect::new(NSPoint::new(0., 0.), NSSize::new(340., 26.)),
        );
        field.setPlaceholderString(Some(&NSString::from_str(tr::profiles::PASSWORD.get())));
        dialog.setAccessoryView(Some(&field));
        dialog.addButtonWithTitle(&NSString::from_str(tr::remote::CONNECT.get()));
        let cancel = dialog.addButtonWithTitle(&NSString::from_str(tr::common::CANCEL.get()));
        cancel.setKeyEquivalent(&NSString::from_str("\u{1b}"));
        dialog.window().setInitialFirstResponder(Some(&field));
        app.activate();
        if dialog.runModal() != NSAlertFirstButtonReturn {
            return false;
        }
        let value = field.stringValue();
        field.setStringValue(&NSString::from_str(""));
        // SAFETY: the NSString and pool both outlive this borrowed UTF-8 view.
        // Do not create a Rust String, log the value or include it in errors.
        let secret = unsafe { value.to_str(pool) };
        if secret.is_empty() || secret.contains(['\r', '\n', '\0']) {
            return false;
        }
        let mut reply = io::stdout().lock();
        reply
            .write_all(secret.as_bytes())
            .and_then(|_| reply.write_all(b"\n"))
            .and_then(|_| reply.flush())
            .is_ok()
    })
}
