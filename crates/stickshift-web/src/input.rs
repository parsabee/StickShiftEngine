// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! The browser's keys and buttons, as the engine's.

use stickshift_core::{Key, MouseButton};

/// The engine key for a `KeyboardEvent.code`: the key's physical position, so
/// W, A, S and D stay where they are on any keyboard layout. `None` for a key
/// the engine has no name for.
#[must_use]
pub fn key_from_code(code: &str) -> Option<Key> {
    Some(match code {
        "KeyW" => Key::W,
        "KeyA" => Key::A,
        "KeyS" => Key::S,
        "KeyD" => Key::D,
        "KeyQ" => Key::Q,
        "KeyE" => Key::E,
        "ArrowLeft" => Key::Left,
        "ArrowRight" => Key::Right,
        "ArrowUp" => Key::Up,
        "ArrowDown" => Key::Down,
        "Space" => Key::Space,
        "Escape" => Key::Escape,
        _ => return None,
    })
}

/// The engine button for a `MouseEvent.button`: 0 is the main (left) button, 1
/// the middle and 2 the secondary (right). `None` for the others (back,
/// forward).
#[must_use]
pub fn button_from_index(button: i16) -> Option<MouseButton> {
    match button {
        0 => Some(MouseButton::Left),
        1 => Some(MouseButton::Middle),
        2 => Some(MouseButton::Right),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_engine_key_has_a_code() {
        let codes = [
            ("KeyW", Key::W),
            ("KeyA", Key::A),
            ("KeyS", Key::S),
            ("KeyD", Key::D),
            ("KeyQ", Key::Q),
            ("KeyE", Key::E),
            ("ArrowLeft", Key::Left),
            ("ArrowRight", Key::Right),
            ("ArrowUp", Key::Up),
            ("ArrowDown", Key::Down),
            ("Space", Key::Space),
            ("Escape", Key::Escape),
        ];
        for (code, key) in codes {
            assert_eq!(key_from_code(code), Some(key), "{code}");
        }
    }

    #[test]
    fn codes_are_positions_not_characters() {
        // `code` names the key's place, `key` its character: "w" or "W" is a
        // character, and a key the engine does not know is nothing.
        for other in ["w", "W", "KeyZ", "Enter", "ShiftLeft", "Digit1", ""] {
            assert_eq!(key_from_code(other), None, "{other:?}");
        }
    }

    #[test]
    fn buttons_follow_the_dom_numbering() {
        assert_eq!(button_from_index(0), Some(MouseButton::Left));
        assert_eq!(button_from_index(1), Some(MouseButton::Middle));
        assert_eq!(button_from_index(2), Some(MouseButton::Right));
        for other in [-1, 3, 4] {
            assert_eq!(button_from_index(other), None, "{other}");
        }
    }
}
