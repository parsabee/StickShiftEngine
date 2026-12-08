// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! The browser host: a canvas, its events and `requestAnimationFrame`, driving
//! a [`Session`].

use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;

use stickshift_core::driver::Loop;
use stickshift_core::{Audio, Clock, Game, HostEvent, Requests, Session, SettingsStore};
use stickshift_render_web::{WebGpuError, WebGpuRenderer};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;
use web_sys::{
    Document, Event, EventTarget, HtmlCanvasElement, KeyboardEvent, PointerEvent, Window,
};

use crate::input::{button_from_index, key_from_code};
use crate::view::{capped_ratio, timestamp_ns, view_for};

/// How [`start`] runs a game.
#[derive(Debug, Clone)]
pub struct WebConfig {
    /// Where the player's graphics settings persist between visits. Default
    /// [`SettingsStore::standard`]: the page's `localStorage`, under the keys
    /// every host of the engine uses. `None` keeps nothing.
    pub settings: Option<SettingsStore>,
    /// Whether the game is heard. Default `true`.
    ///
    /// A page may start sound only in answer to the player, so the audio
    /// device opens at the first key, click or tap on the canvas
    /// ([`Audio::with_deferred_device`]). A loop or layer the game started
    /// before then starts with it. `false` keeps the game silent.
    pub audio: bool,
    /// The most device pixels per CSS pixel the canvas is drawn at. Default
    /// `None`: as many as the display has.
    ///
    /// A phone's display may have three device pixels to each CSS pixel, nine
    /// to a CSS pixel's area, and drawing every one costs its GPU dearly. At
    /// `Some(2.0)` such a display draws at 2× and the browser scales the
    /// canvas up the rest of the way, while a 1× or 2× display is unchanged.
    /// The graphics settings' render scale applies on top. A value that is not
    /// a positive, finite number caps nothing.
    pub max_pixel_ratio: Option<f64>,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            settings: Some(SettingsStore::standard()),
            audio: true,
            max_pixel_ratio: None,
        }
    }
}

/// Why [`start`] could not run a game.
#[derive(Debug)]
#[non_exhaustive]
pub enum StartError {
    /// Not on a web page's main thread: there is no `window` (a worker, Node).
    NoWindow,
    /// The renderer could not start: most often, the browser has no WebGPU.
    Renderer(WebGpuError),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoWindow => f.write_str("there is no window: not a web page's main thread"),
            Self::Renderer(error) => write!(f, "the renderer could not start: {error}"),
        }
    }
}

impl std::error::Error for StartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NoWindow => None,
            Self::Renderer(error) => Some(error),
        }
    }
}

/// Run `game` in `canvas`, until it asks to exit or [`Running::stop`].
///
/// The canvas is the game's view. Its size on the page, in device pixels (no
/// more than [`WebConfig::max_pixel_ratio`] to a CSS pixel), is the drawable's
/// (scaled by the render scale in effect), followed as the page lays it out
/// again or moves to another display. Each animation frame runs
/// [`Session::frame`] on the page's clock. The canvas takes the keyboard when
/// clicked (it is made focusable, and focused now): keys go to the game while
/// it has focus, and losing focus releases them. The pointer on it is the
/// mouse.
///
/// This resolves once the game's init has run and the first frame is
/// scheduled. The game runs on from there: dropping the returned handle does
/// not stop it.
///
/// It also routes Rust panics to the browser console, which otherwise shows
/// only "unreachable".
///
/// # Errors
///
/// [`StartError`] if there is no window or no WebGPU. The game's init has not
/// run then, so the page can show a message in place of the canvas.
pub async fn start<G: Game + 'static>(
    canvas: HtmlCanvasElement,
    mut game: G,
    config: WebConfig,
) -> Result<Running, StartError> {
    log_panics();
    let window = web_sys::window().ok_or(StartError::NoWindow)?;
    let document = window.document().ok_or(StartError::NoWindow)?;

    let css = css_size(&canvas);
    let ratio = capped_ratio(window.device_pixel_ratio(), config.max_pixel_ratio);
    let view = view_for(css.0, css.1, ratio);
    let mut renderer = WebGpuRenderer::from_canvas(canvas.clone(), view.width, view.height)
        .await
        .map_err(StartError::Renderer)?;
    if let Some(why) = renderer.particle_error() {
        web_sys::console::warn_1(&format!("particles are off: {why}").into());
    }

    let mut lp = Loop::new();
    if config.audio {
        lp.audio = Audio::with_deferred_device();
    }
    // Escape is the game's: browsers use it to leave full screen, and a page
    // cannot close itself.
    let mut session = Session::new(lp, config.settings, false);
    let requests = session.resume(view, &mut game, &mut renderer);

    // Focusable, so it takes the keyboard; and the pointer's, not the page's,
    // so a drag on a touch screen does not scroll or zoom the page.
    if canvas.get_attribute("tabindex").is_none() {
        canvas.set_tab_index(0);
    }
    let _ = canvas.style().set_property("touch-action", "none");

    let host = Rc::new(Host {
        state: RefCell::new(State {
            session,
            game,
            renderer,
            css,
            ratio,
        }),
        canvas: canvas.clone(),
        window,
        max_pixel_ratio: config.max_pixel_ratio,
        document: document.clone(),
        listeners: RefCell::new(Vec::new()),
        frame: RefCell::new(None),
        frame_id: Cell::new(None),
        running: Cell::new(true),
        frames: Cell::new(0),
    });

    let target: &EventTarget = canvas.as_ref();
    host.listen(target, "keydown", Host::key_down);
    host.listen(target, "keyup", Host::key_up);
    host.listen(target, "pointerdown", Host::pointer_down);
    host.listen(target, "pointerup", Host::pointer_up);
    host.listen(target, "pointermove", Host::pointer_move);
    host.listen(target, "pointercancel", Host::pointer_cancel);
    // A tap lets the page start sound only as the finger lifts: a touch's
    // `pointerdown` is no user activation, its `pointerup`, `touchend` and the
    // `click` after them are.
    host.listen(target, "touchend", Host::gesture);
    host.listen(target, "click", Host::gesture);
    host.listen(target, "contextmenu", Host::context_menu);
    host.listen(target, "blur", Host::blur);
    host.listen(
        document.as_ref(),
        "visibilitychange",
        Host::visibility_change,
    );

    let frame_host = Rc::clone(&host);
    *host.frame.borrow_mut() = Some(Closure::new(move |time: f64| frame_host.frame(time)));
    host.request_frame();
    let _ = canvas.focus();

    host.carry_out(requests);
    Ok(Running { host })
}

/// A game [`start`] is running.
///
/// A handle only: dropping it leaves the game running.
#[derive(Clone)]
pub struct Running {
    host: Rc<dyn Control>,
}

impl Running {
    /// Stop the game: no more frames, and the canvas's listeners are removed.
    /// The game and the renderer are dropped once nothing holds them (this
    /// handle and its clones). Stopping a stopped game does nothing.
    pub fn stop(&self) {
        self.host.stop();
    }

    /// Whether the game is still running: it has not asked to exit, and
    /// [`stop`](Self::stop) has not been called.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.host.is_running()
    }

    /// How many animation frames the game has run.
    #[must_use]
    pub fn frames(&self) -> u64 {
        self.host.frames()
    }
}

impl fmt::Debug for Running {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Running")
            .field("running", &self.is_running())
            .field("frames", &self.frames())
            .finish()
    }
}

/// [`Running`]'s view of a host, whatever its game.
trait Control {
    fn stop(&self);
    fn is_running(&self) -> bool;
    fn frames(&self) -> u64;
}

/// What a frame or an event works on.
struct State<G> {
    session: Session,
    game: G,
    renderer: WebGpuRenderer,
    /// The canvas's size on the page in CSS pixels, as last measured.
    css: (f64, f64),
    /// The page's device pixel ratio, as last measured.
    ratio: f64,
}

/// The callback `requestAnimationFrame` runs.
type FrameCallback = Closure<dyn FnMut(f64)>;

/// One event listener, kept to be removed.
struct Listener {
    target: EventTarget,
    kind: &'static str,
    callback: Closure<dyn FnMut(Event)>,
}

/// A running game and everything its frames and events need.
///
/// The listeners and the frame callback hold the host, so it lives as long as
/// the game runs; [`stop`](Control::stop) breaks that cycle.
struct Host<G> {
    /// Borrowed by a frame and by each event in turn. A DOM call made while it
    /// is borrowed could dispatch another event at once, so every handler
    /// borrows it with `try_borrow_mut` and skips what would re-enter.
    state: RefCell<State<G>>,
    canvas: HtmlCanvasElement,
    window: Window,
    /// [`WebConfig::max_pixel_ratio`].
    max_pixel_ratio: Option<f64>,
    document: Document,
    listeners: RefCell<Vec<Listener>>,
    frame: RefCell<Option<FrameCallback>>,
    /// The animation frame requested and not yet run.
    frame_id: Cell<Option<i32>>,
    running: Cell<bool>,
    frames: Cell<u64>,
}

impl<G: Game + 'static> Host<G> {
    /// Call `handler` for each `kind` event at `target`.
    fn listen(
        self: &Rc<Self>,
        target: &EventTarget,
        kind: &'static str,
        handler: fn(&Self, Event),
    ) {
        let host = Rc::clone(self);
        let callback = Closure::<dyn FnMut(Event)>::new(move |event: Event| handler(&host, event));
        let _ = target.add_event_listener_with_callback(kind, callback.as_ref().unchecked_ref());
        self.listeners.borrow_mut().push(Listener {
            target: target.clone(),
            kind,
            callback,
        });
    }

    fn request_frame(&self) {
        if let Some(callback) = self.frame.borrow().as_ref() {
            let id = self
                .window
                .request_animation_frame(callback.as_ref().unchecked_ref());
            self.frame_id.set(id.ok());
        }
    }

    /// One animation frame at `time`, the page's clock in milliseconds.
    fn frame(&self, time: f64) {
        self.frame_id.set(None);
        if !self.running.get() {
            return;
        }
        let requests = match self.state.try_borrow_mut() {
            Ok(mut state) => {
                let resize = self.measure(&mut state);
                let State {
                    session,
                    game,
                    renderer,
                    ..
                } = &mut *state;
                let mut requests = Requests::NONE;
                if let Some(event) = resize {
                    requests |= session.event(event, game, renderer);
                }
                let clock = Clock::Timestamp(timestamp_ns(time));
                let (_, frame) = session.frame(clock, game, renderer);
                self.frames.set(self.frames.get() + 1);
                requests | frame
            }
            Err(_) => Requests::NONE,
        };
        self.carry_out(requests);
        if self.running.get() {
            self.request_frame();
        }
    }

    /// The resize to report, if the canvas's size or the pixel ratio changed
    /// since the last frame: a new CSS size is [`HostEvent::Resized`], a new
    /// ratio alone [`HostEvent::ScaleChanged`].
    fn measure(&self, state: &mut State<G>) -> Option<HostEvent> {
        let css = css_size(&self.canvas);
        let ratio = capped_ratio(self.window.device_pixel_ratio(), self.max_pixel_ratio);
        if css == state.css && ratio == state.ratio {
            return None;
        }
        let view = view_for(css.0, css.1, ratio);
        let event = if css == state.css {
            HostEvent::ScaleChanged(view)
        } else {
            HostEvent::Resized(view)
        };
        state.css = css;
        state.ratio = ratio;
        Some(event)
    }

    /// Hand `event` to the session, and act on what it asks.
    fn send(&self, event: HostEvent) {
        let requests = match self.state.try_borrow_mut() {
            Ok(mut state) => {
                let State {
                    session,
                    game,
                    renderer,
                    ..
                } = &mut *state;
                session.event(event, game, renderer)
            }
            Err(_) => Requests::NONE,
        };
        self.carry_out(requests);
    }

    /// Do what the session asked. There is no menu to refresh.
    fn carry_out(&self, requests: Requests) {
        if requests.contains(Requests::TOGGLE_FULLSCREEN) {
            if self.document.fullscreen_element().is_some() {
                self.document.exit_fullscreen();
            } else {
                let _ = self.canvas.request_fullscreen();
            }
        }
        if requests.contains(Requests::EXIT) {
            Control::stop(self);
        }
    }

    /// Open the deferred audio device, if this event lets the page start
    /// sound.
    fn open_audio(&self) {
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return;
        };
        if state.session.lp.audio.is_deferred() && user_activation_is_active(&self.window) {
            state.session.lp.audio.open_deferred_device();
        }
    }

    fn key_down(&self, event: Event) {
        let Some(event) = event.dyn_ref::<KeyboardEvent>() else {
            return;
        };
        self.open_audio();
        if let Some(key) = key_from_code(&event.code()) {
            // The arrows and the space bar would scroll the page.
            event.prevent_default();
            self.send(HostEvent::KeyDown {
                key,
                repeat: event.repeat(),
            });
        }
    }

    fn key_up(&self, event: Event) {
        let Some(event) = event.dyn_ref::<KeyboardEvent>() else {
            return;
        };
        if let Some(key) = key_from_code(&event.code()) {
            event.prevent_default();
            self.send(HostEvent::KeyUp(key));
        }
    }

    fn pointer_down(&self, event: Event) {
        let Some(event) = event.dyn_ref::<PointerEvent>() else {
            return;
        };
        self.open_audio();
        let _ = self.canvas.focus();
        // Keep the pointer's events while the button is down, even off the
        // canvas, so the release is never missed.
        let _ = self.canvas.set_pointer_capture(event.pointer_id());
        if let Some((x, y)) = finger(event) {
            let id = touch_id(event);
            self.send(HostEvent::TouchDown { id, x, y });
        }
        if is_mouse(event) {
            self.send(cursor(event));
            if let Some(button) = button_from_index(event.button()) {
                self.send(HostEvent::MouseDown(button));
            }
        }
    }

    fn pointer_up(&self, event: Event) {
        let Some(event) = event.dyn_ref::<PointerEvent>() else {
            return;
        };
        // A tap's lift may start sound where its touch could not.
        self.open_audio();
        self.lift(event);
    }

    /// The platform took the pointer back (a touch interrupted by a gesture of
    /// the system's, say): as if it had lifted.
    fn pointer_cancel(&self, event: Event) {
        if let Some(event) = event.dyn_ref::<PointerEvent>() {
            self.lift(event);
        }
    }

    /// The pointer of `event` lifted: its finger's touch ends, and if it is the
    /// mouse, its button goes up.
    fn lift(&self, event: &PointerEvent) {
        if finger(event).is_some() {
            self.send(HostEvent::TouchUp {
                id: touch_id(event),
            });
        }
        if is_mouse(event) {
            self.send(cursor(event));
            if let Some(button) = button_from_index(event.button()) {
                self.send(HostEvent::MouseUp(button));
            }
        }
    }

    /// A `touchend` or a `click`: nothing for the game, but it may let the
    /// page start sound.
    fn gesture(&self, _event: Event) {
        self.open_audio();
    }

    fn pointer_move(&self, event: Event) {
        let Some(event) = event.dyn_ref::<PointerEvent>() else {
            return;
        };
        if let Some((x, y)) = finger(event) {
            let id = touch_id(event);
            self.send(HostEvent::TouchMove { id, x, y });
        }
        if is_mouse(event) {
            self.send(cursor(event));
        }
    }

    /// The right button is the game's, not the page's menu.
    fn context_menu(&self, event: Event) {
        event.prevent_default();
    }

    fn blur(&self, _event: Event) {
        self.send(HostEvent::FocusLost);
    }

    /// A hidden tab runs no frames. Release what is held, and restart the
    /// clock so the time away is not simulated in one burst.
    fn visibility_change(&self, _event: Event) {
        if self.document.hidden() {
            self.send(HostEvent::FocusLost);
            if let Ok(mut state) = self.state.try_borrow_mut() {
                state.session.reset_clock();
            }
        }
    }
}

impl<G: Game + 'static> Control for Host<G> {
    fn stop(&self) {
        if !self.running.replace(false) {
            return;
        }
        if let Some(id) = self.frame_id.take() {
            let _ = self.window.cancel_animation_frame(id);
        }
        let listeners = std::mem::take(&mut *self.listeners.borrow_mut());
        for listener in &listeners {
            let _ = listener.target.remove_event_listener_with_callback(
                listener.kind,
                listener.callback.as_ref().unchecked_ref(),
            );
        }
        let frame = self.frame.borrow_mut().take();
        // One of these closures may be running now (a key that made the game
        // exit), so they are freed once it has returned, in a microtask. Then
        // nothing but `Running` handles holds the host.
        wasm_bindgen_futures::spawn_local(async move {
            drop((listeners, frame));
        });
    }

    fn is_running(&self) -> bool {
        self.running.get()
    }

    fn frames(&self) -> u64 {
        self.frames.get()
    }
}

/// The canvas's laid-out size in CSS pixels.
fn css_size(canvas: &HtmlCanvasElement) -> (f64, f64) {
    (
        f64::from(canvas.client_width()),
        f64::from(canvas.client_height()),
    )
}

/// The pointer's place on the canvas, in CSS pixels (the engine's points).
fn cursor(event: &PointerEvent) -> HostEvent {
    HostEvent::Cursor(f64::from(event.offset_x()), f64::from(event.offset_y()))
}

/// Where the finger of a touch pointer is on the canvas, in CSS pixels, or
/// `None` for a mouse or a pen.
fn finger(event: &PointerEvent) -> Option<(f64, f64)> {
    (event.pointer_type() == "touch")
        .then(|| (f64::from(event.offset_x()), f64::from(event.offset_y())))
}

/// The id of the touch a pointer event is: its `pointerId`.
fn touch_id(event: &PointerEvent) -> u64 {
    u64::from(event.pointer_id().unsigned_abs())
}

/// Whether the pointer of `event` is the game's mouse: a mouse or a pen, or the
/// first finger on a touch screen (its primary pointer), so a tap clicks as it
/// would on any page. The other fingers are touches only.
fn is_mouse(event: &PointerEvent) -> bool {
    event.pointer_type() != "touch" || event.is_primary()
}

/// Whether the page may start sound now: `navigator.userActivation.isActive`,
/// true while it handles a real key press, click or tap's lift. Not every key counts
/// (Escape does not), and a script's synthetic event never does, so this is
/// asked rather than assumed. A browser without the API is trusted.
fn user_activation_is_active(window: &Window) -> bool {
    let activation = js_sys::Reflect::get(window, &"navigator".into())
        .and_then(|navigator| js_sys::Reflect::get(&navigator, &"userActivation".into()));
    match activation {
        Ok(activation) if activation.is_object() => {
            js_sys::Reflect::get(&activation, &"isActive".into()).is_ok_and(|v| v.is_truthy())
        }
        _ => true,
    }
}

/// Send Rust panics to the browser console, with what the hook before had.
fn log_panics() {
    static HOOK: std::sync::Once = std::sync::Once::new();
    HOOK.call_once(|| {
        let next = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            web_sys::console::error_1(&info.to_string().into());
            next(info);
        }));
    });
}
