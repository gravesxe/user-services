//! The overlay: a full-output layer surface showing a 1×1 dim pixel stretched by wp_viewporter, with the card in a
//! card-sized subsurface. The 120 ms fade/scale-in runs in the compositor (wp_alpha_modifier + viewport destination),
//! so each animation frame is a few requests and no pixels are redrawn. Closes on Escape/Q or a click outside the card.
//!
//! Each row is a button: left click toggles it, right click restarts it. The hover highlight is a third surface placed
//! over the row, so hovering never repaints the card. The action runs on its own thread, which reads the states again
//! afterwards and wakes the event loop with a wl_display.sync; only then is the card repainted.

use crate::{
    card::{self, Card, Fonts},
    config::Config,
    services::{self, Action, Row, Target},
    theme::Palette,
};
use std::{
    fs::File,
    os::fd::AsFd,
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::WlBuffer,
        wl_callback::{self, WlCallback},
        wl_compositor::WlCompositor,
        wl_keyboard::{self, WlKeyboard},
        wl_pointer::{self, WlPointer},
        wl_region::WlRegion,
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
const BTN_RIGHT: u32 = 0x111;
/// Minimum time between two actions on the same row (it also stays locked until its action has finished).
const COOLDOWN: Duration = Duration::from_millis(1000);
/// Button highlight: onSurface at the Material 3 hover (8 %) and pressed (12 %) state-layer opacities.
const HOVER_ALPHA: u8 = 20;
const PRESSED_ALPHA: u8 = 31;

/// User data of the wl_display.sync a worker sends to wake the event loop.
struct Wake;

/// Fresh states from a worker, after its action on `done` finished.
struct Update {
    taken: Instant,
    rows: Vec<Row>,
    done: Target,
}

/// A rendered highlight and what it was rendered for: (scale, width, height).
type Highlight = Option<(WlBuffer, (f64, u32, u32))>;

struct App {
    conn: Connection,
    qh: QueueHandle<App>,
    shm: WlShm,
    bg: WlSurface,
    card: WlSurface,
    sub: WlSubsurface,
    hl: WlSurface,
    hl_sub: WlSubsurface,
    bg_vp: WpViewport,
    card_vp: WpViewport,
    hl_vp: WpViewport,
    alpha: Option<(WpAlphaModifierSurfaceV1, WpAlphaModifierSurfaceV1)>,
    cursor_mgr: Option<WpCursorShapeManagerV1>,
    cursor: Option<WpCursorShapeDeviceV1>,
    _layer: ZwlrLayerSurfaceV1,
    pointer: Option<WlPointer>,
    keyboard: Option<WlKeyboard>,

    first_rows: Option<JoinHandle<Vec<Row>>>,
    rows: Vec<Row>,
    /// Row order at opening: kept while the overlay is open, so a row never moves under the pointer.
    order: Vec<Target>,
    cfg: Arc<Config>,
    palette: Palette,
    fonts: Fonts,
    model: Option<Card>,
    card_buf: Option<(WlBuffer, f64)>,
    dim_buf: Option<WlBuffer>,
    /// Highlight buffers: hovered, pressed.
    hl_bufs: [Highlight; 2],

    /// Rows whose action is still running, and when each row was last clicked.
    busy: Vec<Target>,
    clicked: Vec<(Target, Instant)>,
    updates: (Sender<Update>, Receiver<Update>),
    last_taken: Option<Instant>,

    size: (u32, u32),
    scale: f64,
    configured: bool,
    anim_start: Option<u32>,
    frame_pending: bool,
    progress: f64,
    /// Top-left of the card on the output, once the animation has finished.
    card_pos: (i32, i32),
    pointer_on: Option<WlSurface>,
    pointer_pos: (f64, f64),
    enter_serial: u32,
    shape: Option<Shape>,
    pressed_outside: bool,
    /// Row and button of a press on a row, which acts if released on the same row.
    pressed_row: Option<(usize, u32)>,
    hovered: Option<usize>,
    /// What the highlight surface shows: (row, pressed).
    shown: Option<(usize, bool)>,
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
    // Created after the card, so stacked above it; an empty input region lets the pointer through to the card
    let hl = compositor.create_surface(&qh, ());
    let hl_sub = subcompositor.get_subsurface(&hl, &bg, &qh, ());
    let no_input = compositor.create_region(&qh, ());
    hl.set_input_region(Some(&no_input));
    no_input.destroy();
    let bg_vp = viewporter.get_viewport(&bg, &qh, ());
    let card_vp = viewporter.get_viewport(&card, &qh, ());
    let hl_vp = viewporter.get_viewport(&hl, &qh, ());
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
        conn,
        qh,
        shm,
        bg,
        card,
        sub,
        hl,
        hl_sub,
        bg_vp,
        card_vp,
        hl_vp,
        alpha,
        cursor_mgr,
        cursor: None,
        _layer: layer,
        pointer: None,
        keyboard: None,
        first_rows: Some(rows),
        rows: Vec::new(),
        order: Vec::new(),
        cfg,
        palette,
        fonts,
        model: None,
        card_buf: None,
        dim_buf: None,
        hl_bufs: [None, None],
        busy: Vec::new(),
        clicked: Vec::new(),
        updates: mpsc::channel(),
        last_taken: None,
        size: (0, 0),
        scale: 1.0,
        configured: false,
        anim_start: None,
        frame_pending: false,
        progress: 0.0,
        card_pos: (0, 0),
        pointer_on: None,
        pointer_pos: (0.0, 0.0),
        enter_serial: 0,
        shape: None,
        pressed_outside: false,
        pressed_row: None,
        hovered: None,
        shown: None,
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
        if let Some(rows) = self.first_rows.take() {
            self.rows = rows.join().unwrap_or_default();
            self.order = self.rows.iter().map(|r| r.target.clone()).collect();
            let _ = self.layout(); // no buffer yet
        }
        let old = self.render_card();
        self.bg_vp
            .set_destination(self.size.0 as i32, self.size.1 as i32);
        if self.alpha.is_none() {
            self.progress = 1.0; // no alpha-modifier: show the final state at once
        }
        self.animate();
        self.request_frame();
        self.card.commit();
        self.bg.commit();
        if let Some(old) = old {
            old.destroy(); // replaced by the commit above, so the compositor no longer uses it
        }
        self.update_hover(true);
    }

    /// Lays the card out again; returns its old buffer (now stale) for the caller to destroy once replaced.
    #[must_use]
    fn layout(&mut self) -> Option<WlBuffer> {
        let busy = |i: usize| self.busy.contains(&self.rows[i].target);
        self.model = Some(Card::layout(
            &self.cfg,
            &self.rows,
            &self.palette,
            &self.fonts,
            busy,
        ));
        self.card_buf.take().map(|(b, _)| b)
    }

    /// Renders and attaches the card if its buffer is missing or at another scale; returns the buffer it replaced.
    #[must_use]
    fn render_card(&mut self) -> Option<WlBuffer> {
        if self
            .card_buf
            .as_ref()
            .is_some_and(|(_, s)| *s == self.scale)
        {
            return None;
        }
        let model = self.model.as_ref().unwrap();
        let (w, h) = model.buffer_size(self.scale);
        let buf = self.buffer(w, h, |data| model.render(data, self.scale, &self.fonts));
        self.card.attach(Some(&buf), 0, 0);
        self.card.damage_buffer(0, 0, w as i32, h as i32);
        self.card_buf.replace((buf, self.scale)).map(|(b, _)| b)
    }

    /// Lays out and repaints the card after its rows or busy set changed.
    fn repaint(&mut self) {
        let old = self.layout();
        let _ = self.render_card(); // layout() already took the old buffer
        self.animate();
        self.card.commit();
        self.bg.commit();
        if let Some(old) = old {
            old.destroy();
        }
        self.update_hover(true);
    }

    /// Recomputes the hovered row and moves the highlight and cursor shape to match; `force` re-places the
    /// highlight even if the row is the same (the card moved or was repainted).
    fn update_hover(&mut self, force: bool) {
        let Some(model) = &self.model else { return };
        let on_card = self.pointer_on.as_ref() == Some(&self.card);
        self.hovered = (on_card && self.progress >= 1.0)
            .then(|| model.buttons.hit(self.pointer_pos.0, self.pointer_pos.1))
            .flatten()
            .filter(|&i| self.rows[i].actionable(&self.cfg));
        if self
            .pressed_row
            .is_some_and(|(i, _)| Some(i) != self.hovered)
        {
            self.pressed_row = None;
        }

        let shape = match self.hovered {
            Some(i) if self.busy.contains(&self.rows[i].target) => Shape::Progress,
            Some(_) => Shape::Pointer,
            None => Shape::Default,
        };
        if self.pointer_on.is_some()
            && self.shape != Some(shape)
            && let Some(cursor) = &self.cursor
        {
            cursor.set_shape(self.enter_serial, shape);
            self.shape = Some(shape);
        }

        let want = self.hovered.map(|i| (i, self.pressed_row.is_some()));
        if want == self.shown && !force {
            return;
        }
        self.shown = want;
        let mut old = None;
        match want {
            Some((i, pressed)) => {
                let b = &self.model.as_ref().unwrap().buttons;
                let (x, y, w, h) = (b.x, b.tops[i], b.width, b.height);
                let key = (self.scale, w as u32, h as u32);
                let slot = pressed as usize;
                if self.hl_bufs[slot].as_ref().is_none_or(|(_, k)| *k != key) {
                    let alpha = if pressed { PRESSED_ALPHA } else { HOVER_ALPHA };
                    let [r, g, b, _] = self.palette.on_surface;
                    let (bw, bh) = card::highlight_size(w, h, self.scale);
                    let buf = self.buffer(bw, bh, |data| {
                        card::render_highlight(data, w, h, self.scale, [r, g, b, alpha])
                    });
                    old = self.hl_bufs[slot].replace((buf, key)).map(|(b, _)| b);
                }
                let buf = &self.hl_bufs[slot].as_ref().unwrap().0;
                self.hl.attach(Some(buf), 0, 0);
                self.hl.damage_buffer(0, 0, i32::MAX, i32::MAX);
                self.hl_vp.set_destination(w as i32, h as i32);
                self.hl_sub.set_position(
                    self.card_pos.0 + x.round() as i32,
                    self.card_pos.1 + y.round() as i32,
                );
            }
            None => self.hl.attach(None, 0, 0),
        }
        self.hl.commit();
        self.bg.commit();
        if let Some(old) = old {
            old.destroy();
        }
    }

    /// Starts `action` on row `i` on a worker thread, unless the row is busy or cooling down.
    fn trigger(&mut self, i: usize, action: Action) {
        let target = self.rows[i].target.clone();
        let now = Instant::now();
        if self.busy.contains(&target)
            || self
                .clicked
                .iter()
                .any(|(t, at)| *t == target && now.duration_since(*at) < COOLDOWN)
        {
            return;
        }
        self.clicked.retain(|(t, _)| *t != target);
        self.clicked.push((target.clone(), now));
        self.busy.push(target.clone());

        let state = self.rows[i].state;
        let cfg = Arc::clone(&self.cfg);
        let tx = self.updates.0.clone();
        let (conn, qh) = (self.conn.clone(), self.qh.clone());
        thread::spawn(move || {
            if let Err(e) = services::act(&cfg, &target, state, action) {
                eprintln!("user-services: {e}");
            }
            let taken = Instant::now();
            let rows = services::collect(&cfg);
            let _ = tx.send(Update {
                taken,
                rows,
                done: target,
            });
            conn.display().sync(&qh, Wake);
            let _ = conn.flush();
        });
        self.repaint(); // the row's dot becomes a ring
    }

    /// Applies finished workers' results: newest states, in the opening order.
    fn apply_updates(&mut self) {
        let mut changed = false;
        while let Ok(u) = self.updates.1.try_recv() {
            self.busy.retain(|t| *t != u.done);
            changed = true;
            if self.last_taken.is_none_or(|t| u.taken > t) {
                self.last_taken = Some(u.taken);
                let mut rows = u.rows;
                rows.sort_by_key(|r| {
                    self.order
                        .iter()
                        .position(|t| *t == r.target)
                        .unwrap_or(usize::MAX)
                });
                self.rows = rows;
            }
        }
        if changed {
            self.repaint();
        }
    }

    /// One frame-callback chain at a time, only while animating.
    fn request_frame(&mut self) {
        if self.progress < 1.0 && !self.frame_pending {
            self.bg.frame(&self.qh, ());
            self.frame_pending = true;
        }
    }

    /// Applies the fade/scale-in at `progress` (Qt: dim opacity 0 → 0.45, card opacity 0 → 1, scale 0.96 → 1).
    fn animate(&mut self) {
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
        self.card_pos = (x.round() as i32, y.round() as i32);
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
            if app.progress >= 1.0 {
                app.update_hover(false); // the pointer may have been over a row since opening
            }
        }
    }
}

impl Dispatch<WlCallback, Wake> for App {
    fn event(
        app: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &Wake,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            app.apply_updates();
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
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                app.enter_serial = serial;
                app.shape = None; // the compositor's cursor is whatever it was: set ours again
                app.pointer_on = Some(surface);
                app.pointer_pos = (surface_x, surface_y);
                app.update_hover(false);
            }
            wl_pointer::Event::Leave { .. } => {
                app.pointer_on = None;
                app.update_hover(false);
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                app.pointer_pos = (surface_x, surface_y);
                app.update_hover(false);
            }
            wl_pointer::Event::Button {
                button: button @ (BTN_LEFT | BTN_RIGHT),
                state: WEnum::Value(state),
                ..
            } => {
                let outside = app.pointer_on.as_ref() == Some(&app.bg);
                match state {
                    wl_pointer::ButtonState::Pressed => {
                        // Like a Qt MouseArea click: press and release both outside the card, left button only
                        app.pressed_outside = outside && button == BTN_LEFT;
                        app.pressed_row = app.hovered.map(|i| (i, button));
                    }
                    _ => {
                        app.exit |= app.pressed_outside && outside && button == BTN_LEFT;
                        app.pressed_outside = false;
                        // A button acts when pressed and released on the same row with the same mouse button
                        let pressed = app.pressed_row.take();
                        if let Some((i, b)) = pressed
                            && b == button
                            && app.hovered == Some(i)
                        {
                            let action = if button == BTN_LEFT {
                                Action::Toggle
                            } else {
                                Action::Restart
                            };
                            app.trigger(i, action);
                        }
                    }
                }
                app.update_hover(false);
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
delegate_noop!(App: WlRegion);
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
