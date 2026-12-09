//! Wayland 드래그앤드롭. winit 0.30은 Wayland에서 파일 드롭을 지원하지 않아서,
//! winit의 wl_display 연결을 공유해 별도 이벤트 큐로 wl_data_device만 직접 처리한다.
//! (X11/Windows/macOS는 winit의 `WindowEvent::DroppedFile`로 처리됨)

use std::io::Read;
use std::path::PathBuf;
use std::sync::Mutex;

use wayland_backend::client::Backend;
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, event_created_child};
use winit::event_loop::EventLoopProxy;
use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};

use crate::UserEvent;

const URI_LIST: &str = "text/uri-list";

pub struct Dnd {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
}

struct State {
    proxy: EventLoopProxy<UserEvent>,
    manager: Option<WlDataDeviceManager>,
    seats: Vec<wl_seat::WlSeat>,
    devices: Vec<WlDataDevice>,
    /// 창 위에 올라와 있는 드래그 (uri-list를 제공하는 것만)
    offer: Option<WlDataOffer>,
    /// 드롭되어 데이터를 받는 중인 offer (받고 나서 finish)
    dropped: Vec<WlDataOffer>,
}

impl Dnd {
    /// Wayland가 아니면 None
    pub fn new(window: &impl HasDisplayHandle, proxy: EventLoopProxy<UserEvent>) -> Option<Self> {
        let RawDisplayHandle::Wayland(h) = window.display_handle().ok()?.as_raw() else { return None };
        // SAFETY: winit이 소유한 wl_display는 이벤트 루프(=앱 수명) 동안 유효
        let backend = unsafe { Backend::from_foreign_display(h.display.as_ptr().cast()) };
        let conn = Connection::from_backend(backend);
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        conn.display().get_registry(&qh, ());
        let mut state = State { proxy, manager: None, seats: Vec::new(), devices: Vec::new(), offer: None, dropped: Vec::new() };
        queue.roundtrip(&mut state).ok()?;
        let manager = state.manager.clone()?;
        for seat in &state.seats {
            state.devices.push(manager.get_data_device(seat, &qh, ()));
        }
        conn.flush().ok()?;
        Some(Dnd { conn, queue, state })
    }

    /// 이벤트 루프가 소켓에서 읽어둔 이벤트를 처리 (about_to_wait에서 호출)
    pub fn dispatch(&mut self) {
        let _ = self.queue.dispatch_pending(&mut self.state);
        let _ = self.conn.flush();
    }

    /// 드롭 데이터를 다 받은 뒤 정리
    pub fn finish(&mut self) {
        for o in self.state.dropped.drain(..) {
            if o.version() >= 3 {
                o.finish();
            }
            o.destroy();
        }
        let _ = self.conn.flush();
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
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "wl_data_device_manager" => {
                    state.manager = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "wl_seat" => state.seats.push(registry.bind(name, version.min(5), qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(_: &mut Self, _: &wl_seat::WlSeat, _: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlDataDeviceManager, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlDataDeviceManager,
        _: <WlDataDeviceManager as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// offer별 MIME 목록
type Mimes = Mutex<Vec<String>>;

impl Dispatch<WlDataOffer, Mimes> for State {
    fn event(_: &mut Self, _: &WlDataOffer, event: wl_data_offer::Event, mimes: &Mimes, _: &Connection, _: &QueueHandle<Self>) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            mimes.lock().unwrap().push(mime_type);
        }
    }
}

impl Dispatch<WlDataDevice, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Enter { serial, id: Some(offer), .. } => {
                let ok = offer
                    .data::<Mimes>()
                    .is_some_and(|m| m.lock().unwrap().iter().any(|t| t == URI_LIST));
                if let Some(old) = state.offer.take() {
                    old.destroy();
                }
                if ok {
                    offer.accept(serial, Some(URI_LIST.into()));
                    if offer.version() >= 3 {
                        offer.set_actions(DndAction::Copy, DndAction::Copy);
                    }
                    state.offer = Some(offer);
                } else {
                    offer.accept(serial, None);
                    offer.destroy();
                }
            }
            wl_data_device::Event::Leave => {
                if let Some(o) = state.offer.take() {
                    o.destroy();
                }
            }
            wl_data_device::Event::Drop => {
                let Some(offer) = state.offer.take() else { return };
                let Ok((mut reader, writer)) = std::io::pipe() else {
                    offer.destroy();
                    return;
                };
                use std::os::fd::AsFd;
                offer.receive(URI_LIST.into(), writer.as_fd());
                drop(writer);
                state.dropped.push(offer);
                // 보내는 쪽이 쓰기를 마칠 때까지 블록되므로 별도 스레드에서 읽음
                let proxy = state.proxy.clone();
                std::thread::spawn(move || {
                    let mut s = String::new();
                    let _ = reader.read_to_string(&mut s);
                    let _ = proxy.send_event(UserEvent::Dropped(parse_uri_list(&s)));
                });
            }
            // 클립보드 선택용 offer는 쓰지 않으므로 바로 해제
            wl_data_device::Event::Selection { id: Some(offer) } => offer.destroy(),
            _ => {}
        }
    }

    event_created_child!(State, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, Mutex::new(Vec::new())),
    ]);
}

/// text/uri-list → 로컬 경로들 (file:// 만)
fn parse_uri_list(s: &str) -> Vec<PathBuf> {
    s.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix("file://"))
        .map(|rest| {
            // file://host/path → /path
            let path = if rest.starts_with('/') { rest } else { rest.find('/').map_or("", |i| &rest[i..]) };
            PathBuf::from(percent_decode(path))
        })
        .collect()
}

fn percent_decode(s: &str) -> String {
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push(h << 4 | l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    #[test]
    fn uri_list() {
        let v = super::parse_uri_list("# comment\r\nfile:///home/a/%EB%A7%8C%ED%99%94%20b.cbz\r\nfile://host/x.png\r\nhttp://e/x\r\n");
        assert_eq!(v, [std::path::PathBuf::from("/home/a/만화 b.cbz"), "/x.png".into()]);
    }
}
