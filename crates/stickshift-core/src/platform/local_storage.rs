// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! Graphics-settings persistence in the browser's `localStorage`, on wasm32.
//!
//! The settings are stored as the four small integer codes of
//! [`GraphicsSettings::to_codes`], in decimal, under the shared
//! [`SETTINGS_KEYS`]: the keys `NSUserDefaults` uses on Apple targets. A suite
//! name prefixes each key (`suite/key`), so suites on one page are separate
//! domains, as defaults suites are.
//!
//! Where the page has no `localStorage` (a worker, storage turned off), nothing
//! is stored: [`load_settings`] finds nothing and the others do nothing. A full
//! storage quota drops the write.

use super::SETTINGS_KEYS;
use crate::graphics::GraphicsSettings;

/// The page's `localStorage`, if it has one.
fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

/// The `localStorage` key for `key` in `suite`.
fn item(suite: Option<&str>, key: &str) -> String {
    match suite {
        Some(suite) => format!("{suite}/{key}"),
        None => key.to_owned(),
    }
}

/// Read the settings a previous visit saved, or `None` if none were saved (all
/// four codes read back as 0, or are missing) or there is no `localStorage`.
///
/// A missing or unreadable code reads as 0, which decodes to that setting's
/// default.
pub(crate) fn load_settings(suite: Option<&str>) -> Option<GraphicsSettings> {
    let storage = storage()?;
    let codes = SETTINGS_KEYS.map(|key| {
        storage
            .get_item(&item(suite, key))
            .ok()
            .flatten()
            .and_then(|code| code.parse::<i64>().ok())
            .unwrap_or(0)
    });
    (codes != [0; 4]).then(|| GraphicsSettings::from_codes(codes))
}

/// Save `settings` for the next visit.
pub(crate) fn save_settings(suite: Option<&str>, settings: &GraphicsSettings) {
    let Some(storage) = storage() else {
        return;
    };
    for (key, code) in SETTINGS_KEYS.iter().zip(settings.to_codes()) {
        // A full quota refuses the write; the setting then lasts this visit only.
        let _ = storage.set_item(&item(suite, key), &code.to_string());
    }
}

/// Remove the saved settings' keys, so [`load_settings`] finds none.
pub(crate) fn clear_settings(suite: Option<&str>) {
    let Some(storage) = storage() else {
        return;
    };
    for key in SETTINGS_KEYS {
        let _ = storage.remove_item(&item(suite, key));
    }
}
