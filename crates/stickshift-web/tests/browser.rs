// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! The browser host, in a browser.
//!
//! Each test starts a small probe game in a canvas of its own and drives it
//! as a page would: it waits for animation frames, dispatches DOM events at the
//! canvas, resizes it, and reads back what the game saw and what the canvas
//! shows. They run in Chrome through ChromeDriver:
//!
//! ```text
//! CHROMEDRIVER=/path/to/chromedriver \
//! CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER=wasm-bindgen-test-runner \
//!     cargo test -p stickshift-web --target wasm32-unknown-unknown --test browser
//! ```
//!
//! `webdriver.json` next to this crate's manifest turns WebGPU on in headless
//! Chrome. Without WebGPU the rendering tests skip, unless the build sets
//! `STICKSHIFT_REQUIRE_GPU`, which makes that a failure.

#![cfg(target_arch = "wasm32")]

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use stickshift_core::{
    EngineCtx, Game, GraphicsSettings, Key, MouseButton, RenderScale, SettingsStore, ShadowQuality,
};
use stickshift_math::glam::{Mat4, Quat, Vec3};
use stickshift_math::Transform;
use stickshift_render_api::{
    ColorSpace, Light, MaterialParams, MeshData, MeshHandle, OverlayQuad, PipelineDescriptor,
    PipelineHandle, PipelineKind, SunSky, TextureData, TextureHandle,
};
use stickshift_web::{start, Running, StartError, WebConfig};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;
use wasm_bindgen_test::{wasm_bindgen_test, wasm_bindgen_test_configure};
use web_sys::{
    HtmlCanvasElement, KeyboardEvent, KeyboardEventInit, PointerEvent, PointerEventInit,
};

wasm_bindgen_test_configure!(run_in_browser);

/// What the probe game saw, shared with the test.
#[derive(Default)]
struct Seen {
    inits: Cell<u32>,
    renders: Cell<u32>,
    w_down: Cell<bool>,
    left_down: Cell<bool>,
    cursor: Cell<Option<(f64, f64)>>,
    touches: RefCell<Vec<(u64, f64, f64)>>,
    surface: Cell<(u32, u32)>,
    deferred: Cell<bool>,
    /// Settings for the game to ask for at its next update.
    settings: RefCell<Option<GraphicsSettings>>,
    /// Set to make the game ask to exit at its next update.
    exit: Cell<bool>,
}

/// Paints the left half of its drawable red over the sky.
struct Probe(Rc<Seen>);

impl Game for Probe {
    fn init(&mut self, _ctx: &mut EngineCtx) {
        self.0.inits.set(self.0.inits.get() + 1);
    }

    fn update(&mut self, ctx: &mut EngineCtx, _dt: f32) {
        let seen = &self.0;
        seen.w_down.set(ctx.input().is_key_down(Key::W));
        seen.left_down
            .set(ctx.input().is_mouse_down(MouseButton::Left));
        seen.cursor.set(ctx.input().cursor_position());
        *seen.touches.borrow_mut() = ctx
            .input()
            .touches()
            .iter()
            .map(|touch| (touch.id, touch.x, touch.y))
            .collect();
        seen.deferred.set(ctx.audio().is_deferred());
        if let Some(settings) = seen.settings.borrow_mut().take() {
            ctx.set_graphics_settings(settings);
        }
        if seen.exit.get() {
            ctx.request_exit();
        }
    }

    fn render(&mut self, ctx: &mut EngineCtx) {
        let seen = &self.0;
        seen.renders.set(seen.renders.get() + 1);
        let renderer = ctx.renderer();
        let (width, height) = renderer.surface_size();
        seen.surface.set((width, height));
        renderer.begin_frame();
        renderer.draw_overlay_quad(&OverlayQuad::solid(
            [0.0, 0.0, width as f32 / 2.0, height as f32],
            [1.0, 0.0, 0.0, 1.0],
        ));
        renderer.submit();
    }
}

/// A `width` × `height` CSS-pixel canvas on the page.
fn canvas(width: u32, height: u32) -> HtmlCanvasElement {
    let document = web_sys::window().unwrap().document().unwrap();
    let canvas: HtmlCanvasElement = document.create_element("canvas").unwrap().unchecked_into();
    let style = canvas.style();
    style.set_property("width", &format!("{width}px")).unwrap();
    style
        .set_property("height", &format!("{height}px"))
        .unwrap();
    style.set_property("display", "block").unwrap();
    document.body().unwrap().append_child(&canvas).unwrap();
    canvas
}

/// Start a probe in a fresh canvas, or `None` (the test skips) where the
/// browser has no WebGPU.
async fn probe(config: WebConfig) -> Option<(Running, Rc<Seen>, HtmlCanvasElement)> {
    let seen = Rc::new(Seen::default());
    let (running, canvas) = run(Probe(Rc::clone(&seen)), config).await?;
    Some((running, seen, canvas))
}

/// Start `game` in a fresh 160 × 90 canvas, or `None` (the test skips) where
/// the browser has no WebGPU.
async fn run<G: Game + 'static>(
    game: G,
    config: WebConfig,
) -> Option<(Running, HtmlCanvasElement)> {
    let canvas = canvas(160, 90);
    match start(canvas.clone(), game, config).await {
        Ok(running) => Some((running, canvas)),
        Err(StartError::Renderer(error)) if option_env!("STICKSHIFT_REQUIRE_GPU").is_none() => {
            web_sys::console::warn_1(&format!("skipped: no WebGPU here ({error})").into());
            None
        }
        Err(error) => panic!("the game did not start: {error}"),
    }
}

/// Where the lit scene's red cube floats.
const RED_AT: Vec3 = Vec3::new(-1.2, 1.0, 0.0);
/// Where its textured green cube floats.
const GREEN_AT: Vec3 = Vec3::new(1.2, 1.0, 0.0);

/// What the lit scene saw, shared with the test.
#[derive(Default)]
struct LitSeen {
    view_projection: Cell<Mat4>,
    surface: Cell<(u32, u32)>,
    settings: RefCell<Option<GraphicsSettings>>,
}

/// The lit scene's GPU objects.
struct Assets {
    vertex_color: PipelineHandle,
    textured: PipelineHandle,
    red: MeshHandle,
    textured_cube: MeshHandle,
    ground: MeshHandle,
    green: TextureHandle,
}

/// Every mesh pipeline in the browser: a red vertex-coloured cube and a
/// green-textured cube floating over a grey ground, under a sun that shadows
/// the ground, with a point light between them.
struct Lit {
    seen: Rc<LitSeen>,
    assets: Option<Assets>,
}

impl Game for Lit {
    fn init(&mut self, ctx: &mut EngineCtx) {
        let camera = ctx.camera_mut();
        camera.set_position(Vec3::new(0.0, 3.0, 6.0));
        camera.set_target(Vec3::new(0.0, 0.5, 0.0));
        let r = ctx.renderer();
        self.assets = Some(Assets {
            vertex_color: r.create_pipeline(&PipelineDescriptor::new(PipelineKind::VertexColor)),
            textured: r.create_pipeline(&PipelineDescriptor::new(PipelineKind::Textured)),
            red: r.create_mesh(&cube(Some([0.9, 0.1, 0.1])).mesh()),
            textured_cube: r.create_mesh(&cube(None).mesh()),
            ground: r.create_mesh(&ground().mesh()),
            green: r.create_texture(&TextureData {
                width: 2,
                height: 2,
                rgba8: &[40u8, 200, 60, 255].repeat(4),
                color_space: ColorSpace::Srgb,
            }),
        });
    }

    fn update(&mut self, ctx: &mut EngineCtx, _dt: f32) {
        if let Some(settings) = self.seen.settings.borrow_mut().take() {
            ctx.set_graphics_settings(settings);
        }
    }

    fn render(&mut self, ctx: &mut EngineCtx) {
        let Some(a) = &self.assets else {
            return;
        };
        self.seen
            .view_projection
            .set(ctx.camera().view_projection_matrix());
        let r = ctx.renderer();
        self.seen.surface.set(r.surface_size());
        r.set_sun_sky(&SunSky {
            sun_elevation_deg: 45.0,
            sun_azimuth_deg: 200.0,
            ..SunSky::default()
        });
        r.begin_frame();
        r.set_pipeline(a.vertex_color);
        r.draw_mesh(a.ground, &Transform::identity(), &MaterialParams::default());
        let turned = Quat::from_rotation_y(0.4);
        r.draw_mesh(
            a.red,
            &Transform::from_position_rotation(RED_AT, turned),
            &MaterialParams::default(),
        );
        r.set_pipeline(a.textured);
        r.bind_texture(a.green);
        r.draw_mesh(
            a.textured_cube,
            &Transform::from_position_rotation(GREEN_AT, turned),
            &MaterialParams::default(),
        );
        r.add_light(&Light::point(
            Vec3::new(0.0, 1.0, 1.0),
            [1.0, 0.8, 0.6],
            2.0,
            4.0,
        ));
        r.submit();
    }
}

/// Vertex bytes and indices for a mesh.
struct Geometry {
    floats: Vec<f32>,
    indices: Vec<u32>,
    kind: PipelineKind,
    bytes: Vec<u8>,
}

impl Geometry {
    fn new(floats: Vec<f32>, indices: Vec<u32>, kind: PipelineKind) -> Self {
        let bytes = floats.iter().flat_map(|f| f.to_ne_bytes()).collect();
        Self {
            floats,
            indices,
            kind,
            bytes,
        }
    }

    fn mesh(&self) -> MeshData<'_> {
        debug_assert!(!self.floats.is_empty());
        MeshData {
            vertices: &self.bytes,
            indices: &self.indices,
            layout: self.kind.vertex_layout(),
        }
    }
}

/// A unit cube: vertex-coloured in `color`, or textured (`None`), each face
/// mapping the whole texture.
fn cube(color: Option<[f32; 3]>) -> Geometry {
    let faces: [([f32; 3], [f32; 3], [f32; 3]); 6] = [
        ([0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
        ([0.0, 0.0, -1.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
        ([1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0]),
        ([-1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]),
        ([0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0]),
        ([0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
    ];
    let mut floats = Vec::new();
    let mut indices = Vec::new();
    for (face, (n, u, v)) in faces.iter().enumerate() {
        let (n, u, v) = (Vec3::from(*n), Vec3::from(*u), Vec3::from(*v));
        for (su, sv) in [(-0.5, -0.5), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)] {
            let p = n * 0.5 + u * su + v * sv;
            floats.extend_from_slice(&[p.x, p.y, p.z, n.x, n.y, n.z]);
            match color {
                Some(c) => floats.extend_from_slice(&c),
                None => floats.extend_from_slice(&[su + 0.5, 0.5 - sv]),
            }
        }
        let base = face as u32 * 4;
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    let kind = match color {
        Some(_) => PipelineKind::VertexColor,
        None => PipelineKind::Textured,
    };
    Geometry::new(floats, indices, kind)
}

/// A grey 12 × 12 ground at height 0.
fn ground() -> Geometry {
    let corner = |x: f32, z: f32| [x, 0.0, z, 0.0, 1.0, 0.0, 0.6, 0.6, 0.6];
    let floats = [
        corner(-6.0, 6.0),
        corner(6.0, 6.0),
        corner(6.0, -6.0),
        corner(-6.0, -6.0),
    ]
    .concat();
    Geometry::new(floats, vec![0, 1, 2, 0, 2, 3], PipelineKind::VertexColor)
}

/// Where `at` lands in a `width` × `height` frame drawn with `view_projection`.
fn project(view_projection: Mat4, at: Vec3, (width, height): (u32, u32)) -> (u32, u32) {
    let ndc = view_projection.project_point3(at);
    let x = (ndc.x * 0.5 + 0.5) * width as f32;
    let y = (0.5 - ndc.y * 0.5) * height as f32;
    (x as u32, y as u32)
}

/// Settings kept in a `localStorage` suite of the test's own, so no test reads
/// another's.
fn private_settings(suite: &str) -> WebConfig {
    let store = SettingsStore::suite(suite);
    store.clear();
    WebConfig {
        settings: Some(store),
        ..WebConfig::default()
    }
}

/// Wait for `n` animation frames.
async fn frames(n: u32) {
    let window = web_sys::window().unwrap();
    for _ in 0..n {
        let next = js_sys::Promise::new(&mut |resolve, _| {
            window.request_animation_frame(&resolve).unwrap();
        });
        JsFuture::from(next).await.unwrap();
    }
}

/// The canvas's drawing buffer as RGBA rows: copied to a 2D canvas, the way a
/// page would read it.
fn read(canvas: &HtmlCanvasElement) -> Vec<u8> {
    let document = web_sys::window().unwrap().document().unwrap();
    let copy: HtmlCanvasElement = document.create_element("canvas").unwrap().unchecked_into();
    copy.set_width(canvas.width());
    copy.set_height(canvas.height());
    let context: web_sys::CanvasRenderingContext2d =
        copy.get_context("2d").unwrap().unwrap().unchecked_into();
    context
        .draw_image_with_html_canvas_element(canvas, 0.0, 0.0)
        .unwrap();
    let (width, height) = (f64::from(canvas.width()), f64::from(canvas.height()));
    context
        .get_image_data(0.0, 0.0, width, height)
        .unwrap()
        .data()
        .0
}

/// The canvas's pixel at (`x`, `y`), as RGBA.
fn pixel(canvas: &HtmlCanvasElement, x: u32, y: u32) -> [u8; 4] {
    let frame = read(canvas);
    let i = ((y * canvas.width() + x) * 4) as usize;
    [frame[i], frame[i + 1], frame[i + 2], frame[i + 3]]
}

fn key(kind: &str, code: &str) -> KeyboardEvent {
    let init = KeyboardEventInit::new();
    init.set_code(code);
    init.set_bubbles(true);
    init.set_cancelable(true);
    KeyboardEvent::new_with_keyboard_event_init_dict(kind, &init).unwrap()
}

/// A finger's pointer event: pointer `id`, the first finger down if `primary`.
fn finger(
    kind: &str,
    canvas: &HtmlCanvasElement,
    id: i32,
    primary: bool,
    x: i32,
    y: i32,
) -> PointerEvent {
    let rect = canvas.get_bounding_client_rect();
    let init = PointerEventInit::new();
    init.set_pointer_id(id);
    init.set_pointer_type("touch");
    init.set_is_primary(primary);
    init.set_button(0);
    init.set_buttons(u16::from(kind == "pointerdown" || kind == "pointermove"));
    init.set_client_x(rect.left() as i32 + x);
    init.set_client_y(rect.top() as i32 + y);
    init.set_bubbles(true);
    init.set_cancelable(true);
    PointerEvent::new_with_event_init_dict(kind, &init).unwrap()
}

fn pointer(kind: &str, canvas: &HtmlCanvasElement, x: i32, y: i32) -> PointerEvent {
    let rect = canvas.get_bounding_client_rect();
    let init = PointerEventInit::new();
    init.set_pointer_id(1);
    init.set_pointer_type("mouse");
    init.set_is_primary(true);
    init.set_button(0);
    init.set_buttons(u16::from(kind == "pointerdown"));
    init.set_client_x(rect.left() as i32 + x);
    init.set_client_y(rect.top() as i32 + y);
    init.set_bubbles(true);
    init.set_cancelable(true);
    PointerEvent::new_with_event_init_dict(kind, &init).unwrap()
}

#[wasm_bindgen_test]
async fn a_game_runs_and_draws_in_its_canvas() {
    let Some((running, seen, canvas)) = probe(private_settings("draws")).await else {
        return;
    };
    frames(10).await;
    assert_eq!(
        seen.inits.get(),
        1,
        "init runs once, before the first frame"
    );
    assert!(running.is_running());
    assert!(running.frames() >= 8, "{} frames", running.frames());
    assert!(seen.renders.get() >= 8, "{} renders", seen.renders.get());

    // The drawable is the canvas in device pixels at the default render scale
    // (half), and wgpu sized the canvas's drawing buffer to it.
    let ratio = web_sys::window().unwrap().device_pixel_ratio();
    let (width, height) = seen.surface.get();
    assert_eq!(width, ((160.0 * ratio).round() * 0.5).round() as u32);
    assert_eq!(height, ((90.0 * ratio).round() * 0.5).round() as u32);
    assert_eq!((canvas.width(), canvas.height()), (width, height));

    let left = pixel(&canvas, width / 4, height / 2);
    let right = pixel(&canvas, width * 3 / 4, height / 2);
    assert!(
        left[0] > 200 && left[1] < 40 && left[2] < 40,
        "the left half is red: {left:?}"
    );
    assert!(
        right[1] > 120 && right[2] > 120,
        "the right half is the sky, not the quad's red: {right:?}"
    );
    running.stop();
}

#[wasm_bindgen_test]
async fn meshes_textures_lights_and_shadows_render() {
    let seen = Rc::new(LitSeen::default());
    let game = Lit {
        seen: Rc::clone(&seen),
        assets: None,
    };
    let Some((running, canvas)) = run(game, private_settings("lit")).await else {
        return;
    };
    frames(6).await;
    let surface = seen.surface.get();
    let (x, y) = project(seen.view_projection.get(), RED_AT, surface);
    let red = pixel(&canvas, x, y);
    // The warm point light beside it lifts its green and blue: Metal renders
    // this pixel (241, 127, 115) too.
    assert!(
        red[0] > 160 && red[0] > red[1] + 60 && red[0] > red[2] + 60,
        "the vertex-coloured cube is lit red: {red:?} at {x}, {y}"
    );
    let (x, y) = project(seen.view_projection.get(), GREEN_AT, surface);
    let green = pixel(&canvas, x, y);
    let [r, g, b, _] = green.map(u16::from);
    assert!(
        g > 80 && 2 * g > 3 * r && 2 * g > 3 * b,
        "the textured cube is green: {green:?} at {x}, {y}"
    );

    // The cubes shadow the ground: turning shadows off brightens a patch of
    // it, and nothing else.
    let shadowed = read(&canvas);
    *seen.settings.borrow_mut() = Some(GraphicsSettings {
        shadows: ShadowQuality::Off,
        ..GraphicsSettings::default()
    });
    frames(6).await;
    let unshadowed = read(&canvas);
    let luma = |p: &[u8]| i32::from(p[0]) + i32::from(p[1]) + i32::from(p[2]);
    let lifted: Vec<i32> = shadowed
        .chunks_exact(4)
        .zip(unshadowed.chunks_exact(4))
        .map(|(on, off)| luma(off) - luma(on))
        .collect();
    let in_shadow = lifted.iter().filter(|&&d| d > 30).count();
    assert!(
        in_shadow >= 20,
        "shadows darken the ground: {in_shadow} pixels lifted without them"
    );
    assert!(
        lifted.iter().all(|&d| d > -6),
        "a shadow only darkens: {:?}",
        lifted.iter().min()
    );
    running.stop();
}

#[wasm_bindgen_test]
async fn keys_and_the_pointer_reach_the_game() {
    let Some((running, seen, canvas)) = probe(private_settings("input")).await else {
        return;
    };
    frames(2).await;

    let down = key("keydown", "KeyW");
    canvas.dispatch_event(&down).unwrap();
    assert!(
        down.default_prevented(),
        "a game key does not scroll the page"
    );
    frames(3).await;
    assert!(seen.w_down.get(), "W is down");
    canvas.dispatch_event(&key("keyup", "KeyW")).unwrap();
    frames(3).await;
    assert!(!seen.w_down.get(), "W is up");

    let other = key("keydown", "Tab");
    canvas.dispatch_event(&other).unwrap();
    assert!(
        !other.default_prevented(),
        "a key the game has no name for is the page's"
    );

    canvas
        .dispatch_event(&pointer("pointerdown", &canvas, 30, 20))
        .unwrap();
    frames(3).await;
    assert!(seen.left_down.get(), "the left button is down");
    assert_eq!(seen.cursor.get(), Some((30.0, 20.0)), "in CSS pixels");
    canvas
        .dispatch_event(&pointer("pointerup", &canvas, 40, 25))
        .unwrap();
    frames(3).await;
    assert!(!seen.left_down.get(), "and up again");
    assert_eq!(seen.cursor.get(), Some((40.0, 25.0)));

    // Losing the keyboard releases what is held.
    canvas.dispatch_event(&key("keydown", "KeyW")).unwrap();
    frames(2).await;
    assert!(seen.w_down.get());
    canvas.blur().unwrap();
    frames(3).await;
    assert!(!seen.w_down.get(), "blur releases W");
    running.stop();
}

#[wasm_bindgen_test]
async fn each_finger_reaches_the_game_as_a_touch_and_the_first_as_the_mouse() {
    let Some((running, seen, canvas)) = probe(private_settings("touch")).await else {
        return;
    };
    frames(2).await;
    let touches = || seen.touches.borrow().clone();

    // Two fingers down: each a touch by its pointer's id, and the first the
    // mouse too, so a tap clicks.
    canvas
        .dispatch_event(&finger("pointerdown", &canvas, 11, true, 30, 20))
        .unwrap();
    canvas
        .dispatch_event(&finger("pointerdown", &canvas, 12, false, 200, 100))
        .unwrap();
    frames(3).await;
    assert_eq!(touches(), [(11, 30.0, 20.0), (12, 200.0, 100.0)]);
    assert!(seen.left_down.get(), "the first finger presses the mouse");
    assert_eq!(
        seen.cursor.get(),
        Some((30.0, 20.0)),
        "only the first moves it"
    );

    // The second moves alone.
    canvas
        .dispatch_event(&finger("pointermove", &canvas, 12, false, 220, 90))
        .unwrap();
    frames(3).await;
    assert_eq!(touches(), [(11, 30.0, 20.0), (12, 220.0, 90.0)]);
    assert_eq!(seen.cursor.get(), Some((30.0, 20.0)));

    // The first lifts, letting go of the mouse; the second is cancelled.
    canvas
        .dispatch_event(&finger("pointerup", &canvas, 11, true, 30, 20))
        .unwrap();
    frames(3).await;
    assert_eq!(touches(), [(12, 220.0, 90.0)]);
    assert!(!seen.left_down.get(), "the mouse is up");
    canvas
        .dispatch_event(&finger("pointercancel", &canvas, 12, false, 220, 90))
        .unwrap();
    frames(3).await;
    assert!(touches().is_empty(), "a cancelled finger lifts");
    running.stop();
}

#[wasm_bindgen_test]
async fn sound_waits_for_a_real_gesture() {
    let Some((running, seen, canvas)) = probe(private_settings("audio")).await else {
        return;
    };
    frames(2).await;
    assert!(seen.deferred.get(), "no device before the player acts");
    // A script's events are not the player's: the page may not start sound on
    // them, so the device stays closed.
    canvas.dispatch_event(&key("keydown", "Space")).unwrap();
    for kind in ["pointerdown", "pointerup"] {
        canvas
            .dispatch_event(&pointer(kind, &canvas, 5, 5))
            .unwrap();
    }
    // Nor a tap's lift, which a real one may start sound on.
    for kind in ["touchend", "click"] {
        let event = web_sys::Event::new(kind).unwrap();
        canvas.dispatch_event(&event).unwrap();
    }
    frames(3).await;
    assert!(seen.deferred.get(), "synthetic events open no device");
    running.stop();

    let silent = WebConfig {
        audio: false,
        ..private_settings("audio-off")
    };
    let Some((running, seen, _)) = probe(silent).await else {
        return;
    };
    frames(3).await;
    assert!(!seen.deferred.get(), "audio off is silent, not deferred");
    running.stop();
}

#[wasm_bindgen_test]
async fn the_drawable_follows_the_canvas() {
    let Some((running, seen, canvas)) = probe(private_settings("resize")).await else {
        return;
    };
    frames(3).await;
    let before = seen.surface.get();
    canvas.style().set_property("width", "320px").unwrap();
    canvas.style().set_property("height", "120px").unwrap();
    frames(4).await;
    let ratio = web_sys::window().unwrap().device_pixel_ratio();
    let after = seen.surface.get();
    assert_ne!(before, after);
    assert_eq!(after.0, ((320.0 * ratio).round() * 0.5).round() as u32);
    assert_eq!(after.1, ((120.0 * ratio).round() * 0.5).round() as u32);
    assert_eq!((canvas.width(), canvas.height()), after);
    running.stop();
}

#[wasm_bindgen_test]
async fn settings_apply_and_persist_in_local_storage() {
    let Some((running, seen, _canvas)) = probe(private_settings("persist")).await else {
        return;
    };
    frames(2).await;
    let full = GraphicsSettings {
        render_scale: RenderScale::Full,
        ..GraphicsSettings::default()
    };
    *seen.settings.borrow_mut() = Some(full);
    frames(4).await;
    let ratio = web_sys::window().unwrap().device_pixel_ratio();
    assert_eq!(
        seen.surface.get().0,
        (160.0 * ratio).round() as u32,
        "full scale renders every pixel"
    );

    let storage = web_sys::window().unwrap().local_storage().unwrap().unwrap();
    let saved = storage
        .get_item("persist/StickShiftEngine.graphics.renderScale")
        .unwrap();
    assert_eq!(saved.as_deref(), Some("3"), "saved under the suite's key");
    assert_eq!(SettingsStore::suite("persist").load(), Some(full));
    running.stop();

    // The next visit starts at the saved settings.
    let config = WebConfig {
        settings: Some(SettingsStore::suite("persist")),
        ..WebConfig::default()
    };
    let Some((running, seen, _)) = probe(config).await else {
        return;
    };
    frames(3).await;
    assert_eq!(seen.surface.get().0, (160.0 * ratio).round() as u32);
    running.stop();
    SettingsStore::suite("persist").clear();
    assert_eq!(SettingsStore::suite("persist").load(), None);
}

#[wasm_bindgen_test]
async fn the_pixel_ratio_cap_draws_fewer_pixels() {
    let config = WebConfig {
        max_pixel_ratio: Some(0.5),
        ..private_settings("pixel-cap")
    };
    let Some((running, seen, _canvas)) = probe(config).await else {
        return;
    };
    frames(2).await;
    *seen.settings.borrow_mut() = Some(GraphicsSettings {
        render_scale: RenderScale::Full,
        ..GraphicsSettings::default()
    });
    frames(4).await;
    let ratio = web_sys::window().unwrap().device_pixel_ratio().min(0.5);
    assert_eq!(
        seen.surface.get(),
        (
            (160.0 * ratio).round() as u32,
            (90.0 * ratio).round() as u32
        ),
        "at most half a device pixel to a CSS pixel"
    );
    running.stop();
}

#[wasm_bindgen_test]
async fn a_game_that_exits_stops_its_frames() {
    let Some((running, seen, _canvas)) = probe(private_settings("exit")).await else {
        return;
    };
    frames(3).await;
    seen.exit.set(true);
    frames(4).await;
    assert!(!running.is_running(), "the game asked to exit");
    let (count, renders) = (running.frames(), seen.renders.get());
    frames(4).await;
    assert_eq!(running.frames(), count, "no frames after the exit");
    assert_eq!(seen.renders.get(), renders);
    running.stop();
}

#[wasm_bindgen_test]
async fn stopping_frees_the_game() {
    let Some((running, seen, _canvas)) = probe(private_settings("stop")).await else {
        return;
    };
    frames(2).await;
    assert!(
        Rc::strong_count(&seen) >= 2,
        "the running game holds the probe"
    );
    running.stop();
    drop(running);
    // The host's closures are freed in a microtask, then the game with them.
    frames(2).await;
    assert_eq!(Rc::strong_count(&seen), 1, "the game was dropped");
}

#[wasm_bindgen_test]
async fn fetch_gets_bytes_and_reports_a_missing_file() {
    let bytes = stickshift_web::fetch_bytes("data:application/octet-stream;base64,AAEC/w==")
        .await
        .expect("a data URL fetches");
    assert_eq!(bytes, [0, 1, 2, 255]);

    let missing = stickshift_web::fetch_bytes("/stickshift-web-does-not-exist.bin")
        .await
        .expect_err("a missing file is an error");
    assert!(missing.reason.contains("404"), "{missing}");
    assert!(missing
        .to_string()
        .contains("stickshift-web-does-not-exist.bin"));
}
