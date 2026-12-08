// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! The canvas's size and the page's clock, as the engine's.

use stickshift_core::View;

/// The [`View`] for a canvas laid out `css_width` × `css_height` CSS pixels on
/// a display of `device_pixel_ratio` device pixels per CSS pixel.
///
/// CSS pixels are the engine's points, so the view is the canvas's device
/// pixels at that ratio. Each side is at least one pixel (a canvas hidden with
/// `display: none` measures zero), and a ratio that is not a positive, finite
/// number counts as 1.
#[must_use]
pub fn view_for(css_width: f64, css_height: f64, device_pixel_ratio: f64) -> View {
    let ratio = if device_pixel_ratio.is_finite() && device_pixel_ratio > 0.0 {
        device_pixel_ratio
    } else {
        1.0
    };
    let pixels = |css: f64| {
        let pixels = (css * ratio).round();
        if pixels.is_finite() && pixels >= 1.0 {
            pixels.min(f64::from(u32::MAX)) as u32
        } else {
            1
        }
    };
    View::new(pixels(css_width), pixels(css_height), ratio)
}

/// `device_pixel_ratio`, but no more than `max` when that is a positive,
/// finite number: the ratio a canvas is drawn at under `WebConfig`'s
/// `max_pixel_ratio`.
#[must_use]
pub fn capped_ratio(device_pixel_ratio: f64, max: Option<f64>) -> f64 {
    match max {
        Some(max) if max.is_finite() && max > 0.0 => device_pixel_ratio.min(max),
        _ => device_pixel_ratio,
    }
}

/// A `requestAnimationFrame` timestamp (milliseconds, a `DOMHighResTimeStamp`
/// on the page's monotonic clock) in whole nanoseconds, for
/// [`Clock::Timestamp`](stickshift_core::Clock::Timestamp). A negative or
/// unreadable time is 0.
#[must_use]
pub fn timestamp_ns(milliseconds: f64) -> u64 {
    let nanoseconds = (milliseconds * 1_000_000.0).round();
    if nanoseconds.is_finite() && nanoseconds > 0.0 {
        nanoseconds as u64
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_view_is_the_canvas_in_device_pixels() {
        let view = view_for(800.0, 450.0, 2.0);
        assert_eq!((view.width, view.height), (1600, 900));
        assert_eq!(view.scale_factor, 2.0);

        // A fractional ratio (a zoomed page, a 1.5× display) rounds to the
        // nearest pixel.
        let view = view_for(333.0, 200.0, 1.5);
        assert_eq!((view.width, view.height), (500, 300));
        let view = view_for(101.0, 51.0, 1.25);
        assert_eq!((view.width, view.height), (126, 64));
    }

    #[test]
    fn a_hidden_canvas_is_one_pixel_and_a_bad_ratio_is_one() {
        let view = view_for(0.0, 0.0, 2.0);
        assert_eq!((view.width, view.height), (1, 1));
        for ratio in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let view = view_for(640.0, 360.0, ratio);
            assert_eq!((view.width, view.height), (640, 360), "{ratio}");
            assert_eq!(view.scale_factor, 1.0);
        }
    }

    #[test]
    fn the_ratio_is_capped_only_by_a_real_cap() {
        assert_eq!(capped_ratio(3.0, Some(2.0)), 2.0);
        assert_eq!(capped_ratio(1.5, Some(2.0)), 1.5);
        assert_eq!(capped_ratio(3.0, Some(0.5)), 0.5);
        assert_eq!(capped_ratio(3.0, None), 3.0);
        for cap in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(capped_ratio(3.0, Some(cap)), 3.0, "{cap}");
        }
        // A capped 3× phone draws a 390 × 844 canvas at 780 × 1688.
        let view = view_for(390.0, 844.0, capped_ratio(3.0, Some(2.0)));
        assert_eq!((view.width, view.height), (780, 1688));
        assert_eq!(view.scale_factor, 2.0);
    }

    #[test]
    fn timestamps_are_nanoseconds() {
        assert_eq!(timestamp_ns(16.5), 16_500_000);
        assert_eq!(timestamp_ns(1_234.000_25), 1_234_000_250);
        assert_eq!(timestamp_ns(0.0), 0);
        assert_eq!(timestamp_ns(-5.0), 0);
        assert_eq!(timestamp_ns(f64::NAN), 0);
    }
}
