//! Serve a file offer on GPUI's Wayland connection. Some compositors give
//! wl-copy's temporary surface keyboard focus, eating Tab and Paste.
use super::{Prepared, TARGET, tr};
use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use std::io::Write;
use std::sync::Arc;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle,
    backend::Backend,
    delegate_noop, event_created_child,
    protocol::{
        wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source, wl_keyboard,
        wl_pointer, wl_registry, wl_seat,
    },
};

pub(crate) struct Clipboard {
    queue: EventQueue<State>,
    state: State,
}

#[derive(Default)]
struct State {
    manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    device: Option<wl_data_device::WlDataDevice>,
    seat: Option<wl_seat::WlSeat>,
    serial: Option<u32>,
    has_keyboard: bool,
    has_pointer: bool,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    offered: Option<wl_data_offer::WlDataOffer>,
    accepted: bool,
    active_writes: Arc<()>,
    current: Option<(wl_data_source::WlDataSource, isize, Arc<str>)>,
    sending: Vec<(std::fs::File, Arc<str>)>,
}

impl Clipboard {
    pub(crate) fn new(window: &gpui::Window) -> Option<Self> {
        let RawDisplayHandle::Wayland(handle) = window.display_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: this guest queue stays in the Rove window entity, on the
        // main thread. The GPUI application owns the display for the whole
        // window lifetime. No proxy or backend is passed to the I/O worker.
        let backend = unsafe { Backend::from_foreign_display(handle.display.as_ptr().cast()) };
        let conn = Connection::from_backend(backend);
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let mut state = State::default();
        conn.display().get_registry(&qh, ());
        queue.roundtrip(&mut state).ok()?;
        state.seat.as_ref()?;
        state.manager.as_ref()?;
        queue.roundtrip(&mut state).ok()?;
        Some(Self { queue, state })
    }

    pub(crate) fn pump(&mut self, cx: &gpui::App) -> bool {
        if self.queue.dispatch_pending(&mut self.state).is_err() {
            self.state.clear();
        }
        for (mut file, text) in self.state.sending.drain(..) {
            if Arc::strong_count(&self.state.active_writes) > 8 {
                break;
            }
            let ticket = self.state.active_writes.clone();
            cx.background_executor()
                .spawn(async move {
                    use std::os::fd::AsRawFd;
                    let _ticket = ticket;
                    if crate::platform::unix::nonblocking(file.as_raw_fd()).is_err() {
                        return;
                    }
                    let mut bytes = text.as_bytes();
                    while !bytes.is_empty() {
                        let deadline = std::time::Instant::now() + super::TIMEOUT;
                        let Ok(count) = super::bounded(deadline, || file.write(bytes)) else {
                            break;
                        };
                        if count == 0 {
                            break;
                        }
                        bytes = &bytes[count..];
                    }
                })
                .detach();
        }
        if self.state.current.is_none() {
            self.state.release_input();
        }
        self.state.current.is_some()
    }

    pub(crate) fn publish(&mut self, item: Prepared) -> Result<isize, String> {
        let failed = || tr::COPY_FAILED.get().to_owned();
        let qh = self.queue.handle();
        // On repeated copies, Enter still describes the same focus change.
        // Compositors can silently reject a reused serial. Track only the
        // latest input serial while we own a selection, never the key value.
        self.queue
            .dispatch_pending(&mut self.state)
            .map_err(|_| failed())?;
        let seat = self.state.seat.as_ref().ok_or_else(failed)?;
        if !self.state.has_keyboard {
            return Err(failed());
        }
        if self.state.keyboard.is_none() {
            self.state.serial = None;
            self.state.keyboard = Some(seat.get_keyboard(&qh, ()));
            if self.state.has_pointer {
                self.state.pointer = Some(seat.get_pointer(&qh, ()));
            }
        }
        self.queue
            .roundtrip(&mut self.state)
            .map_err(|_| failed())?;
        let serial = self.state.serial.ok_or_else(failed)?;
        self.state.clear();
        let manager = self.state.manager.as_ref().ok_or_else(failed)?;
        let seat = self.state.seat.as_ref().ok_or_else(failed)?;
        let device = manager.get_data_device(seat, &qh, ());
        let source = manager.create_data_source(&qh, ());
        source.offer(TARGET.to_owned());
        source.offer(format!("application/x-rove-files-{}", item.generation));
        device.set_selection(Some(&source), serial);
        self.state.device = Some(device);
        self.state.accepted = false;
        let data: Arc<str> = item.text.into();
        self.state.current = Some((source, item.generation, data.clone()));
        if self.queue.roundtrip(&mut self.state).is_err()
            || self.state.current.is_none()
            || !self.state.accepted
        {
            self.state.clear();
            return Err(failed());
        }
        *super::owner() = Some((item.generation, super::Provider::Native(data)));
        Ok(item.generation)
    }
}

impl State {
    fn release_input(&mut self) {
        if let Some(keyboard) = self.keyboard.take() {
            keyboard.release();
        }
        if let Some(pointer) = self.pointer.take() {
            pointer.release();
        }
        self.serial = None;
    }
    fn clear(&mut self) {
        self.offered = None;
        self.accepted = false;
        if let Some(device) = self.device.take() {
            device.release();
        }

        if let Some((source, generation, _)) = self.current.take() {
            source.destroy();
            super::owner().take_if(|(id, _)| *id == generation);
        }
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        self.state.clear();
        self.state.release_input();
        if let Some(seat) = self.state.seat.take() {
            seat.release();
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_seat" if version >= 5 && state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, 5, qh, ()))
                }
                "wl_data_device_manager" if version >= 3 => {
                    state.manager = Some(registry.bind(name, 3, qh, ()))
                }
                _ => {}
            }
        }
    }
}
impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities { capabilities } = event {
            let flags = match capabilities {
                wayland_client::WEnum::Value(flags) => flags,
                _ => wl_seat::Capability::empty(),
            };
            state.has_keyboard = flags.contains(wl_seat::Capability::Keyboard);
            state.has_pointer = flags.contains(wl_seat::Capability::Pointer);
            if !state.has_keyboard {
                state.release_input();
            }
        }
    }
}
delegate_noop!(State:ignore wl_data_device_manager::WlDataDeviceManager);
impl Dispatch<wl_data_offer::WlDataOffer, ()> for State {
    fn event(
        state: &mut Self,
        offer: &wl_data_offer::WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event
            && let Some((_, id, _)) = &state.current
            && mime_type == format!("application/x-rove-files-{id}")
        {
            state.offered = Some(offer.clone());
        }
    }
}
impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(
        state: &mut Self,
        keyboard: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.keyboard.as_ref() != Some(keyboard) {
            return;
        }
        match event {
            wl_keyboard::Event::Enter { serial, .. } | wl_keyboard::Event::Key { serial, .. } => {
                state.serial = Some(serial)
            }
            wl_keyboard::Event::Leave { .. } => state.serial = None,
            _ => {}
        }
    }
}
impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(
        state: &mut Self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.pointer.as_ref() == Some(pointer)
            && state.serial.is_some()
            && let wl_pointer::Event::Button { serial, .. } = event
        {
            state.serial = Some(serial);
        }
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for State {
    fn event(
        state: &mut Self,
        device: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Selection { id } => {
                if state.device.as_ref() == Some(device) {
                    state.accepted = id.is_some() && state.offered == id;
                }
                if let Some(offer) = id {
                    offer.destroy();
                }
            }
            wl_data_device::Event::Enter {
                id: Some(offer), ..
            } => offer.destroy(),
            _ => {}
        }
    }
    event_created_child!(State,wl_data_device::WlDataDevice,[
        wl_data_device::EVT_DATA_OFFER_OPCODE=>(wl_data_offer::WlDataOffer,()),
    ]);
}
impl Dispatch<wl_data_source::WlDataSource, ()> for State {
    fn event(
        state: &mut Self,
        source: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some((active, _, data)) = &state.current else {
            return;
        };
        if active != source {
            return;
        }
        match event {
            wl_data_source::Event::Cancelled => state.clear(),
            wl_data_source::Event::Send { mime_type, fd }
                if mime_type == TARGET && state.sending.len() < 8 =>
            {
                state.sending.push((fd.into(), data.clone()))
            }
            _ => {}
        }
    }
}
