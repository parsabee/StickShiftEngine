// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! A minimal, engine-generic input snapshot exposed to games through
//! [`EngineCtx`](crate::EngineCtx).
//!
//! This is kept deliberately small: pressed keys, cursor position,
//! pressed mouse buttons and the fingers on a touch screen — the read-only
//! state a game needs to react to input in
//! [`Game::update`](crate::Game::update), plus just-pressed/just-released
//! edges. Action mapping and gamepads are out of scope; this
//! type is intentionally the smallest thing that lets a
//! game read the keyboard, mouse and touches without depending on `winit`.
//!
//! # Backend independence
//!
//! [`Key`] and [`MouseButton`] are engine-owned enums, not `winit` re-exports,
//! so game code never depends on the windowing backend. The windowed entry in
//! [`app`](crate::app) translates `winit` events into these types; the headless
//! driver drives them directly. The set of [`Key`] variants is intentionally
//! partial (a useful subset for the first title) and `#[non_exhaustive]` so it
//! can grow without breaking games.

use std::collections::HashSet;

/// A keyboard key, identified by physical position (backend-agnostic).
///
/// This is a curated subset — enough for the demo game and camera controls —
/// not the full keyboard. It is [`#[non_exhaustive]`][non_exhaustive] so future
/// keys can be added without a breaking change; downstream `match` expressions
/// must include a wildcard arm.
///
/// [non_exhaustive]: https://doc.rust-lang.org/reference/attributes/type_system.html#the-non_exhaustive-attribute
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Key {
    /// The `W` key.
    W,
    /// The `A` key.
    A,
    /// The `S` key.
    S,
    /// The `D` key.
    D,
    /// The `Q` key.
    Q,
    /// The `E` key.
    E,
    /// The left arrow key.
    Left,
    /// The right arrow key.
    Right,
    /// The up arrow key.
    Up,
    /// The down arrow key.
    Down,
    /// The space bar.
    Space,
    /// The escape key.
    Escape,
}

/// A mouse button (backend-agnostic).
///
/// [`#[non_exhaustive]`][non_exhaustive] so additional buttons can be added later.
///
/// [non_exhaustive]: https://doc.rust-lang.org/reference/attributes/type_system.html#the-non_exhaustive-attribute
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MouseButton {
    /// The left mouse button.
    Left,
    /// The right mouse button.
    Right,
    /// The middle mouse button.
    Middle,
}

/// A finger on a touch screen: which one, and where it is.
///
/// A host names each finger with an `id` from the moment it touches the view
/// until it lifts; two fingers down at once have different ids. Where it is,
/// `x` and `y`, is in window logical pixels (points) from the top-left, as
/// [`InputState::cursor_position`] is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Touch {
    /// Which finger it is, until it lifts.
    pub id: u64,
    /// How far across the view it is, in points from the left.
    pub x: f64,
    /// How far down the view it is, in points from the top.
    pub y: f64,
}

/// A read-only snapshot of keyboard, mouse and touch state for the current frame.
///
/// The engine owns one `InputState`, updates it from platform events (windowed
/// entry) or programmatically (headless driver), and hands the game a shared
/// reference through [`EngineCtx::input`](crate::EngineCtx::input). Games read it
/// during [`update`](crate::Game::update); they never mutate it (the engine owns
/// the source of truth), which is why the accessor returns `&InputState`.
///
/// # State model (invariants)
///
/// - A key/button is "down" from the frame its press is recorded until the frame
///   its release is recorded (*level* state).
/// - **Edge detection:** [`is_key_just_pressed`](Self::is_key_just_pressed) is true
///   on the first fixed-update step after a key went up→down, and
///   [`is_key_just_released`](Self::is_key_just_released) after it went down→up.
///   The edges are latched until the driver calls
///   [`advance_frame`](Self::advance_frame) after the next `Game::update`, so a
///   held key fires "just pressed" exactly once, and a tap that is pressed and
///   released between two updates is still seen. (The fuller input abstraction —
///   remapping, touch/tilt — is out of scope.)
/// - [`release_all`](Self::release_all) releases everything at once; the windowed
///   entry calls it when the window loses focus, because macOS sends no key-up for
///   a key released while another window has focus.
/// - [`cursor_position`](Self::cursor_position) is in window logical pixels
///   (points), origin top-left. It is `None` until the first cursor movement is
///   seen (e.g. in the pure-headless driver, where no cursor exists).
/// - [`touches`](Self::touches) are the fingers on the view now, each from the
///   touch that put it down until it lifts (level state, like a key), in the
///   order they touched. A host that turns a touch into the mouse as well (the
///   browser host does, for the first finger) reports it both ways.
///
/// # Example
///
/// ```rust
/// use stickshift_core::input::{InputState, Key};
///
/// let mut input = InputState::new();
/// input.press_key(Key::W);
/// assert!(input.is_key_down(Key::W));
/// input.release_key(Key::W);
/// assert!(!input.is_key_down(Key::W));
/// ```
#[derive(Debug, Clone, Default)]
pub struct InputState {
    pressed_keys: HashSet<Key>,
    /// Keys that went up→down since the last `advance_frame`, kept even if they
    /// were released again since (a tap shorter than one fixed step).
    pressed_since_step: HashSet<Key>,
    /// Keys that went down→up since the last `advance_frame`.
    released_since_step: HashSet<Key>,
    pressed_buttons: HashSet<MouseButton>,
    cursor_position: Option<(f64, f64)>,
    /// The fingers on the view, in the order they touched.
    touches: Vec<Touch>,
}

impl InputState {
    /// Create an empty snapshot: no keys or buttons down, cursor position unknown.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether `key` is currently held down.
    #[must_use]
    pub fn is_key_down(&self, key: Key) -> bool {
        self.pressed_keys.contains(&key)
    }

    /// Whether `key` transitioned up→down since the last fixed update — a
    /// per-step edge, true exactly once per physical press (a held key does not
    /// keep returning `true`). Still true if the key was released again before
    /// the update, so a quick tap is never lost. Use this for one-shot actions (a
    /// discrete step, a menu selection) rather than continuous held-key movement.
    #[must_use]
    pub fn is_key_just_pressed(&self, key: Key) -> bool {
        self.pressed_since_step.contains(&key)
    }

    /// Whether `key` transitioned down→up since the last fixed update — the release
    /// edge, true exactly once per release.
    #[must_use]
    pub fn is_key_just_released(&self, key: Key) -> bool {
        self.released_since_step.contains(&key)
    }

    /// Whether mouse `button` is currently held down.
    #[must_use]
    pub fn is_mouse_down(&self, button: MouseButton) -> bool {
        self.pressed_buttons.contains(&button)
    }

    /// The cursor position in window logical pixels (top-left origin), or `None`
    /// if no cursor movement has been observed yet.
    #[must_use]
    pub fn cursor_position(&self) -> Option<(f64, f64)> {
        self.cursor_position
    }

    /// The fingers on the view now, in the order they touched it: none on a
    /// screen with no touch, or with no finger on it.
    #[must_use]
    pub fn touches(&self) -> &[Touch] {
        &self.touches
    }

    /// Record that `key` was pressed. Idempotent while held (an auto-repeat press
    /// is not a new edge).
    ///
    /// Called by the engine (windowed entry or headless driver), not by games.
    pub fn press_key(&mut self, key: Key) {
        if self.pressed_keys.insert(key) {
            self.pressed_since_step.insert(key);
        }
    }

    /// Record that `key` was released. Idempotent when already up.
    ///
    /// Called by the engine, not by games.
    pub fn release_key(&mut self, key: Key) {
        if self.pressed_keys.remove(&key) {
            self.released_since_step.insert(key);
        }
    }

    /// Release every held key, mouse button and touch, as if each had been let go.
    ///
    /// The windowed entry calls this when the window loses focus: a key released
    /// while another window has focus sends no key-up, so it would otherwise stay
    /// down, and the next real press of it would be no edge. Called by the
    /// engine, not by games.
    pub fn release_all(&mut self) {
        self.released_since_step.extend(self.pressed_keys.drain());
        self.pressed_buttons.clear();
        self.touches.clear();
    }

    /// Record that mouse `button` was pressed. Called by the engine.
    pub fn press_mouse(&mut self, button: MouseButton) {
        self.pressed_buttons.insert(button);
    }

    /// Record that mouse `button` was released. Called by the engine.
    pub fn release_mouse(&mut self, button: MouseButton) {
        self.pressed_buttons.remove(&button);
    }

    /// Set the cursor position (window logical pixels, top-left origin). Called
    /// by the engine.
    pub fn set_cursor_position(&mut self, x: f64, y: f64) {
        self.cursor_position = Some((x, y));
    }

    /// Record that finger `id` touched the view at `(x, y)` (points, top-left
    /// origin). A finger already down just moves there. Called by the engine.
    pub fn touch_down(&mut self, id: u64, x: f64, y: f64) {
        match self.touches.iter_mut().find(|touch| touch.id == id) {
            Some(touch) => (touch.x, touch.y) = (x, y),
            None => self.touches.push(Touch { id, x, y }),
        }
    }

    /// Record that finger `id` moved to `(x, y)`. A finger not down is passed
    /// over. Called by the engine.
    pub fn touch_move(&mut self, id: u64, x: f64, y: f64) {
        if let Some(touch) = self.touches.iter_mut().find(|touch| touch.id == id) {
            (touch.x, touch.y) = (x, y);
        }
    }

    /// Record that finger `id` lifted (or the platform cancelled it).
    /// Idempotent when it is not down. Called by the engine.
    pub fn touch_up(&mut self, id: u64) {
        self.touches.retain(|touch| touch.id != id);
    }

    /// Clear this step's press and release edges. The driver calls this after
    /// each `Game::update`, so a held key reports
    /// [`is_key_just_pressed`](Self::is_key_just_pressed) exactly once. Called by
    /// the engine, not by games.
    pub fn advance_frame(&mut self) {
        self.pressed_since_step.clear();
        self.released_since_step.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_press_and_release_toggles_down_state() {
        let mut input = InputState::new();
        assert!(!input.is_key_down(Key::A));
        input.press_key(Key::A);
        assert!(input.is_key_down(Key::A));
        // Pressing again is idempotent.
        input.press_key(Key::A);
        assert!(input.is_key_down(Key::A));
        input.release_key(Key::A);
        assert!(!input.is_key_down(Key::A));
        // Releasing when already up is idempotent.
        input.release_key(Key::A);
        assert!(!input.is_key_down(Key::A));
    }

    #[test]
    fn mouse_button_state_tracks_independently() {
        let mut input = InputState::new();
        input.press_mouse(MouseButton::Left);
        assert!(input.is_mouse_down(MouseButton::Left));
        assert!(!input.is_mouse_down(MouseButton::Right));
        input.release_mouse(MouseButton::Left);
        assert!(!input.is_mouse_down(MouseButton::Left));
    }

    #[test]
    fn cursor_position_starts_none_then_tracks() {
        let mut input = InputState::new();
        assert_eq!(input.cursor_position(), None);
        input.set_cursor_position(12.0, 34.0);
        assert_eq!(input.cursor_position(), Some((12.0, 34.0)));
    }

    #[test]
    fn just_pressed_is_a_single_edge_per_press() {
        let mut input = InputState::new();
        // A press is an edge until the next advance_frame snapshots it.
        input.press_key(Key::Left);
        assert!(input.is_key_just_pressed(Key::Left));
        assert!(input.is_key_just_pressed(Key::Left), "still the same step");
        input.advance_frame();
        assert!(
            !input.is_key_just_pressed(Key::Left),
            "held key: no repeat edge"
        );
        assert!(input.is_key_down(Key::Left), "but still held down");
        // Releasing then pressing again is a fresh edge.
        input.release_key(Key::Left);
        input.advance_frame();
        assert!(!input.is_key_just_pressed(Key::Left));
        input.press_key(Key::Left);
        assert!(
            input.is_key_just_pressed(Key::Left),
            "re-press is a new edge"
        );
    }

    #[test]
    fn a_tap_between_two_steps_is_still_one_press_edge() {
        let mut input = InputState::new();
        // Pressed and released before the next update ran.
        input.press_key(Key::Space);
        input.release_key(Key::Space);
        assert!(!input.is_key_down(Key::Space));
        assert!(input.is_key_just_pressed(Key::Space), "the tap is seen");
        assert!(input.is_key_just_released(Key::Space));
        input.advance_frame();
        assert!(!input.is_key_just_pressed(Key::Space), "once");
        assert!(!input.is_key_just_released(Key::Space));
    }

    #[test]
    fn an_auto_repeat_press_is_not_a_new_edge() {
        let mut input = InputState::new();
        input.press_key(Key::Right);
        input.advance_frame();
        input.press_key(Key::Right);
        assert!(!input.is_key_just_pressed(Key::Right));
    }

    #[test]
    fn each_finger_is_its_own_touch_from_down_to_up() {
        let mut input = InputState::new();
        assert!(input.touches().is_empty(), "no finger on the screen");
        input.touch_down(7, 10.0, 20.0);
        input.touch_down(9, 300.0, 400.0);
        assert_eq!(
            input.touches(),
            [
                Touch {
                    id: 7,
                    x: 10.0,
                    y: 20.0
                },
                Touch {
                    id: 9,
                    x: 300.0,
                    y: 400.0
                }
            ],
            "in the order they touched"
        );
        // Each moves alone; a finger not down is no matter.
        input.touch_move(9, 310.0, 390.0);
        input.touch_move(4, 1.0, 1.0);
        assert_eq!(
            input.touches()[1],
            Touch {
                id: 9,
                x: 310.0,
                y: 390.0
            }
        );
        assert_eq!(input.touches().len(), 2);
        // A second down for a finger already down moves it.
        input.touch_down(7, 15.0, 25.0);
        assert_eq!(
            input.touches()[0],
            Touch {
                id: 7,
                x: 15.0,
                y: 25.0
            }
        );
        assert_eq!(input.touches().len(), 2);
        // The first lifts; the second stays down, through the step's end.
        input.touch_up(7);
        input.touch_up(7);
        input.advance_frame();
        assert_eq!(
            input.touches(),
            [Touch {
                id: 9,
                x: 310.0,
                y: 390.0
            }]
        );
    }

    #[test]
    fn release_all_lets_go_of_everything_so_the_next_press_is_an_edge() {
        let mut input = InputState::new();
        input.press_key(Key::Left);
        input.press_mouse(MouseButton::Left);
        input.touch_down(1, 5.0, 5.0);
        input.advance_frame();

        // Focus lost while held: no key-up will come.
        input.release_all();
        assert!(!input.is_key_down(Key::Left));
        assert!(!input.is_mouse_down(MouseButton::Left));
        assert!(input.touches().is_empty(), "nor any finger");
        assert!(input.is_key_just_released(Key::Left));
        input.advance_frame();

        input.press_key(Key::Left);
        assert!(input.is_key_just_pressed(Key::Left), "a fresh press");
    }
}
