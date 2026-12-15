//! Hand an outgoing drag to AppKit only once the pointer leaves the GPUI
//! window. Finder receives ordinary file URLs on the private dragging board.
//! Incoming and returning drags go through GPUI's ExternalPaths handler.
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSDragOperation, NSDraggingContext, NSDraggingItem, NSDraggingSession,
    NSDraggingSource, NSEvent, NSEventModifierFlags, NSEventType, NSImage, NSView,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
    NSURL, ns_string,
};
use std::cell::OnceCell;
use std::path::PathBuf;

define_class!(
    // SAFETY: NSObject permits subclassing. AppKit only calls this class on the main thread.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    struct RoveFileDragSource;

    unsafe impl NSObjectProtocol for RoveFileDragSource {}

    // SAFETY: This stateless source implements the required selector with
    // AppKit's exact signature and never authorizes move or delete.
    unsafe impl NSDraggingSource for RoveFileDragSource {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn operation(&self, _: &NSDraggingSession, _: NSDraggingContext) -> NSDragOperation {
            NSDragOperation::Copy
        }
    }
);

thread_local! {
    static SOURCE: OnceCell<Retained<RoveFileDragSource>> = const { OnceCell::new() };
}

/// A handoff can be triggered by synthetic GPUI drag ticks. Only use the
/// actual left-drag event of the frontmost window while the button is held.
pub(crate) fn begin(paths: &[PathBuf]) -> Option<()> {
    let mtm = MainThreadMarker::new()?;
    let event = NSApplication::sharedApplication(mtm).currentEvent()?;
    if event.r#type() != NSEventType::LeftMouseDragged || NSEvent::pressedMouseButtons() & 1 == 0 {
        return None;
    }
    let window = event.window(mtm)?;
    if !window.isKeyWindow() || paths.is_empty() {
        return None;
    }
    // GPUI installs its Metal subview as the first responder. The parent
    // contentView has no GPUI mouse handling of its own.
    let view = window.firstResponder()?.downcast::<NSView>().ok()?;
    if view.class().name().to_bytes() != b"GPUIView" {
        return None;
    }
    let position = view.convertPoint_fromView(event.locationInWindow(), None);
    let symbol = if paths.len() > 1 {
        ns_string!("doc.on.doc.fill")
    } else {
        ns_string!("doc.fill")
    };
    let icon = NSImage::imageWithSystemSymbolName_accessibilityDescription(symbol, None)
        .or_else(|| NSImage::imageNamed(ns_string!("NSMultipleDocuments")))?;
    let mut items = Vec::with_capacity(paths.len());
    for (index, path) in paths.iter().enumerate() {
        // Never reinterpret a lossy display name as another on-disk object.
        let url = NSURL::fileURLWithPath(&NSString::from_str(path.to_str()?));
        let item = NSDraggingItem::initWithPasteboardWriter(
            NSDraggingItem::alloc(),
            ProtocolObject::from_ref(&*url),
        );
        let offset = index.min(3) as f64 * 2.;
        let frame = NSRect::new(
            NSPoint::new(position.x - 12. + offset, position.y - 12. - offset),
            NSSize::new(24., 24.),
        );
        // SAFETY: The contents are an NSImage and the frame is in view coordinates.
        unsafe { item.setDraggingFrame_contents(frame, Some(&icon)) };
        items.push(item);
    }
    let items = NSArray::from_retained_slice(&items);
    // AppKit consumes the eventual mouse-up. End the view's GPUI drag
    // timer before transfer, or a stale synthetic mouse drag runs at 60 Hz
    // after dropping outside the window. This event is delivered only to
    // this NSView, outside all hit targets, never to the system event queue.
    let finish = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::LeftMouseUp, NSPoint::new(-1., -1.), NSEventModifierFlags::empty(),
        event.timestamp(), event.windowNumber(), None, event.eventNumber(), 0, 0.
    )?;
    view.mouseUp(&finish);
    SOURCE.with(|source| {
        let source = source.get_or_init(|| {
            let allocation = RoveFileDragSource::alloc(mtm);
            // SAFETY: This class has no ivars and inherits NSObject's initializer.
            unsafe { msg_send![allocation, init] }
        });
        let _session = view.beginDraggingSessionWithItems_event_source(
            &items,
            &event,
            ProtocolObject::from_ref(&**source),
        );
    });
    Some(())
}
