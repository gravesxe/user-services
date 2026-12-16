//! The overlay: a full-output layer surface showing a 1×1 dim pixel stretched by wp_viewporter, with the card in a
//! card-sized subsurface. The 120 ms fade/scale-in runs in the compositor (wp_alpha_modifier + viewport destination),
//! so each animation frame is a few requests and no pixels are redrawn. Closes on Escape/Q or a click outside the card.

use crate::{
    card::{Card, Fonts},
    config::Config,
    services::Row,
    theme::Palette,
};
use std::{fs::File, os::fd::AsFd, sync::Arc, thread::JoinHandle};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::WlBuffer,
        wl_callback::{self, WlCallback},
        wl_compositor::WlCompositor,
        wl_keyboard::{self, WlKeyboard},
        wl_pointer::{self, WlPointer},
        wl_registry::WlRegistry,
        wl_seat::{self, WlSeat},
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_subcompositor::WlSubcompositor,
        wl_subsurface::WlSubsurface,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::{
    alpha_modifier::v1::client::{
        wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1,
        wp_alpha_modifier_v1::WpAlphaModifierV1,
    },
    cursor_shape::v1::client::{
        wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
        wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
    },
    fractional_scale::v1::client::{
        wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        wp_fractional_scale_v1::{self, WpFractionalScaleV1},
    },
    viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

const FADE_MS: f64 = 120.0;
const DIM_ALPHA: u8 = 115; // black at 45 %
const KEY_ESC: u32 = 1; // evdev codes
const KEY_Q: u32 = 16;
const BTN_LEFT: u32 = 0x110;

struct App {
    qh: QueueHandle<App>,
    shm: WlShm,
    bg: WlSurface,
    card: WlSurface,
    sub: WlSubsurface,
    bg_vp: WpViewport,
    card_vp: WpViewport,
    alpha: Option<(WpAlphaModifierSurfaceV1, WpAlphaModifierSurfaceV1)>,
    cursor_mgr: Option<WpCursorShapeManagerV1>,
    cursor: Option<WpCursorShapeDeviceV1>,
    _layer: ZwlrLayerSurfaceV1,
    pointer: Option<WlPointer>,
    keyboard: Option<WlKeyboard>,

    rows: Option<JoinHandle<Vec<Row>>>,
    cfg: Arc<Config>,
    palette: Palette,
    fonts: Fonts,
    model: Option<Card>,
    card_buf: Option<(WlBuffer, f64)>,
    dim_buf: Option<WlBuffer>,

    size: (u32, u32),
    scale: f64,
    configured: bool,
    anim_start: Option<u32>,
    frame_pending: bool,
    progress: f64,
    pointer_on: Option<WlSurface>,
    pressed_outside: bool,
    exit: bool,
}

pub fn run(
    rows: JoinHandle<Vec<Row>>,
    cfg: Arc<Config>,
    palette: Palette,
    fonts: Fonts,
) -> Result<(), String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("Wayland: {e}"))?;
    let (globals, mut queue) =
        registry_queue_init::<App>(&conn).map_err(|e| format!("Wayland: {e}"))?;
    let qh = queue.handle();
    let need = |what: &str| format!("the compositor does not support {what}");

    let compositor: WlCompositor = globals
        .bind(&qh, 4..=6, ())
        .map_err(|_| need("wl_compositor v4"))?;
    let subcompositor: WlSubcompositor = globals
        .bind(&qh, 1..=1, ())
        .map_err(|_| need("wl_subcompositor"))?;
    let shm: WlShm = globals.bind(&qh, 1..=1, ()).map_err(|_| need("wl_shm"))?;
    let layer_shell: ZwlrLayerShellV1 = globals
        .bind(&qh, 1..=4, ())
        .map_err(|_| need("wlr-layer-shell"))?;
    let viewporter: WpViewporter = globals
        .bind(&qh, 1..=1, ())
        .map_err(|_| need("wp_viewporter"))?;
    let fractional: Option<WpFractionalScaleManagerV1> = globals.bind(&qh, 1..=1, ()).ok();
    let alpha_mgr: Option<WpAlphaModifierV1> = globals.bind(&qh, 1..=1, ()).ok();
    let cursor_mgr: Option<WpCursorShapeManagerV1> = globals.bind(&qh, 1..=1, ()).ok();
    let _seat: Option<WlSeat> = globals.bind(&qh, 1..=7, ()).ok();

    let bg = compositor.create_surface(&qh, ());
    let card = compositor.create_surface(&qh, ());
    let sub = subcompositor.get_subsurface(&card, &bg, &qh, ());
    let bg_vp = viewporter.get_viewport(&bg, &qh, ());
    let card_vp = viewporter.get_viewport(&card, &qh, ());
    let alpha = alpha_mgr.map(|m| (m.get_surface(&bg, &qh, ()), m.get_surface(&card, &qh, ())));
    if let Some(f) = &fractional {
        f.get_fractional_scale(&bg, &qh, ());
    }

    // No output: the compositor places it on the focused monitor
    let layer =
        layer_shell.get_layer_surface(&bg, None, Layer::Overlay, "user-services".into(), &qh, ());
    layer.set_anchor(Anchor::all());
    layer.set_exclusive_zone(-1);
    layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    layer.set_size(0, 0);
    bg.commit();

    let mut app = App {
        qh,
        shm,
        bg,
        card,
        sub,
        bg_vp,
        card_vp,
        alpha,
        cursor_mgr,
        cursor: None,
        _layer: layer,
        pointer: None,
        keyboard: None,
        rows: Some(rows),
        cfg,
        palette,
        fonts,
        model: None,
        card_buf: None,
        dim_buf: None,
        size: (0, 0),
        scale: 1.0,
        configured: false,
        anim_start: None,
        frame_pending: false,
        progress: 0.0,
        pointer_on: None,
        pressed_outside: false,
        exit: false,
    };
    while !app.exit {
        queue
            .blocking_dispatch(&mut app)
            .map_err(|e| format!("Wayland: {e}"))?;
    }
    Ok(())
}

impl App {
    /// A buffer in a fresh memfd, filled by `draw` (BGRA8 premultiplied).
    fn buffer(&self, w: u32, h: u32, draw: impl FnOnce(&mut [u8])) -> WlBuffer {
        let len = (w * h * 4) as usize;
        let fd = rustix::fs::memfd_create("user-services", rustix::fs::MemfdFlags::CLOEXEC)
            .expect("memfd_create");
        let file = File::from(fd);
        file.set_len(len as u64).expect("memfd size");
        // SAFETY: the memfd is private to this process until it is handed to the compositor below.
        let mut map = unsafe { memmap2::MmapMut::map_mut(&file) }.expect("mmap");
        draw(&mut map);
        let pool = self.shm.create_pool(file.as_fd(), len as i32, &self.qh, ());
        let buffer = pool.create_buffer(
            0,
            w as i32,
            h as i32,
            w as i32 * 4,
            wl_shm::Format::Argb8888,
            &self.qh,
            (),
        );
        pool.destroy();
        buffer
    }

    fn present(&mut self) {
        if self.dim_buf.is_none() {
            self.dim_buf = Some(self.buffer(1, 1, |px| px.copy_from_slice(&[0, 0, 0, DIM_ALPHA])));
            self.bg.attach(self.dim_buf.as_ref(), 0, 0);
            self.bg.damage_buffer(0, 0, 1, 1);
        }
        if self.model.is_none() {
            let rows = self
                .rows
                .take()
                .map(|h| h.join().unwrap_or_default())
                .unwrap_or_default();
            self.model = Some(Card::layout(&self.cfg, &rows, &self.palette, &self.fonts));
        }
        if self.card_buf.as_ref().is_none_or(|(_, s)| *s != self.scale) {
            let model = self.model.as_ref().unwrap();
            let (w, h) = model.buffer_size(self.scale);
            let buf = self.buffer(w, h, |data| model.render(data, self.scale, &self.fonts));
            self.card.attach(Some(&buf), 0, 0);
            self.card.damage_buffer(0, 0, w as i32, h as i32);
            self.card_buf = Some((buf, self.scale));
        }
        self.bg_vp
            .set_destination(self.size.0 as i32, self.size.1 as i32);
        if self.alpha.is_none() {
            self.progress = 1.0; // no alpha-modifier: show the final state at once
        }
        self.animate();
        self.request_frame();
        self.card.commit();
        self.bg.commit();
    }

    /// One frame-callback chain at a time, only while animating.
    fn request_frame(&mut self) {
        if self.progress < 1.0 && !self.frame_pending {
            self.bg.frame(&self.qh, ());
            self.frame_pending = true;
        }
    }

    /// Applies the fade/scale-in at `progress` (Qt: dim opacity 0 → 0.45, card opacity 0 → 1, scale 0.96 → 1).
    fn animate(&self) {
        let model = self.model.as_ref().unwrap();
        let t = self.progress;
        let s = 0.96 + 0.04 * t;
        let (w, h) = (
            (model.width as f64 * s).round() as i32,
            (model.height as f64 * s).round() as i32,
        );
        let x = ((self.size.0 as i32 - model.width as i32) as f64 / 2.0).round()
            + (model.width as i32 - w) as f64 / 2.0;
        let y = ((self.size.1 as i32 - model.height as i32) as f64 / 2.0).round()
            + (model.height as i32 - h) as f64 / 2.0;
        self.card_vp.set_destination(w, h);
        // Hyprland only re-reads a surface's size when a buffer is attached: re-attach the same one, without damage
        if let Some((buf, _)) = &self.card_buf {
            self.card.attach(Some(buf), 0, 0);
        }
        self.sub.set_position(x.round() as i32, y.round() as i32);
        if let Some((bg, card)) = &self.alpha {
            let m = (t * u32::MAX as f64) as u32;
            bg.set_multiplier(m);
            card.set_multiplier(m);
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for App {
    fn event(
        app: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                layer.ack_configure(serial);
                app.size = (width, height);
                app.configured = true;
                app.present();
            }
            zwlr_layer_surface_v1::Event::Closed => app.exit = true,
            _ => {}
        }
    }
}

impl Dispatch<WlCallback, ()> for App {
    fn event(
        app: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done {
            callback_data: time,
        } = event
        {
            let start = *app.anim_start.get_or_insert(time);
            app.progress = (time.wrapping_sub(start) as f64 / FADE_MS).min(1.0);
            app.frame_pending = false;
            app.animate();
            app.request_frame();
            app.card.commit();
            app.bg.commit();
        }
    }
}

impl Dispatch<WpFractionalScaleV1, ()> for App {
    fn event(
        app: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            let scale = scale as f64 / 120.0;
            let changed = scale != app.scale;
            app.scale = scale;
            if app.configured && changed {
                app.present(); // re-renders the card at the new scale
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for App {
    fn event(
        app: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Pointer) && app.pointer.is_none() {
                let pointer = seat.get_pointer(qh, ());
                app.cursor = app
                    .cursor_mgr
                    .as_ref()
                    .map(|m| m.get_pointer(&pointer, qh, ()));
                app.pointer = Some(pointer);
            }
            if caps.contains(wl_seat::Capability::Keyboard) && app.keyboard.is_none() {
                app.keyboard = Some(seat.get_keyboard(qh, ()));
            }
        }
    }
}

impl Dispatch<WlKeyboard, ()> for App {
    fn event(
        app: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // Raw evdev codes: no xkbcommon keymap compile at start-up. Q is the Q key's position on QWERTY layouts.
        if let wl_keyboard::Event::Key {
            key,
            state: WEnum::Value(wl_keyboard::KeyState::Pressed),
            ..
        } = event
            && (key == KEY_ESC || key == KEY_Q)
        {
            app.exit = true;
        }
    }
}

impl Dispatch<WlPointer, ()> for App {
    fn event(
        app: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial, surface, ..
            } => {
                if let Some(cursor) = &app.cursor {
                    cursor.set_shape(serial, Shape::Default);
                }
                app.pointer_on = Some(surface);
            }
            wl_pointer::Event::Leave { .. } => app.pointer_on = None,
            // Like a Qt MouseArea click: press and release both outside the card, left button only
            wl_pointer::Event::Button {
                button: BTN_LEFT,
                state: WEnum::Value(state),
                ..
            } => {
                let outside = app.pointer_on.as_ref() == Some(&app.bg);
                match state {
                    wl_pointer::ButtonState::Pressed => app.pressed_outside = outside,
                    _ => app.exit |= app.pressed_outside && outside,
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for App {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(App: WlCompositor);
delegate_noop!(App: WlSubcompositor);
delegate_noop!(App: WlSubsurface);
delegate_noop!(App: WlShmPool);
delegate_noop!(App: ZwlrLayerShellV1);
delegate_noop!(App: WpViewporter);
delegate_noop!(App: WpViewport);
delegate_noop!(App: WpFractionalScaleManagerV1);
delegate_noop!(App: WpAlphaModifierV1);
delegate_noop!(App: WpAlphaModifierSurfaceV1);
delegate_noop!(App: WpCursorShapeManagerV1);
delegate_noop!(App: WpCursorShapeDeviceV1);
delegate_noop!(App: ignore WlShm);
delegate_noop!(App: ignore WlBuffer);
delegate_noop!(App: ignore WlSurface);
