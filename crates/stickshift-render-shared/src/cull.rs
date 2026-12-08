// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! Culling: leaving out the draws a pass cannot see.
//!
//! Each mesh gets a bounding [`Sphere`] when it is created, from the positions
//! the backend uploads. A draw carries it into the world with its model matrix
//! ([`Sphere::transformed`]), and each pass keeps the draw only if the sphere
//! reaches into the pass's [`Frustum`]: the camera's for the scene pass, the
//! sun's for the shadow pass.
//!
//! A culled draw would have put no fragment on its pass's target, so culling
//! leaves every pixel as it was. A sphere is culled only when it lies wholly
//! outside a plane, and anything not finite (a NaN or infinite position, a
//! degenerate plane) is kept.

use stickshift_math::glam::{Mat4, Vec3, Vec4};

/// A bounding sphere: every point of a mesh lies within `radius` of `center`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sphere {
    /// The centre.
    pub center: Vec3,
    /// The radius.
    pub radius: f32,
}

impl Sphere {
    /// The sphere around a mesh's vertex records, `stride` bytes each, whose
    /// first 12 bytes are the position (three native-endian `f32`s), as both
    /// built-in vertex layouts put it.
    ///
    /// Its centre is the middle of the positions' box and its radius reaches
    /// the farthest one: tight for the long, thin meshes a road is made of.
    /// `None` if there is no whole record or `stride` is shorter than a
    /// position. A position that is not finite is left out, so a mesh of
    /// nothing else has no sphere.
    #[must_use]
    pub fn around_positions(vertices: &[u8], stride: usize) -> Option<Self> {
        if stride < 12 {
            return None;
        }
        let positions = || {
            vertices.chunks_exact(stride).filter_map(|record| {
                let f = |at: usize| {
                    f32::from_ne_bytes([record[at], record[at + 1], record[at + 2], record[at + 3]])
                };
                let p = Vec3::new(f(0), f(4), f(8));
                p.is_finite().then_some(p)
            })
        };
        let (min, max) = positions().fold(None, |bounds, p| match bounds {
            None => Some((p, p)),
            Some((min, max)) => Some((p.min(min), p.max(max))),
        })?;
        let center = (min + max) * 0.5;
        let radius = positions()
            .map(|p| p.distance_squared(center))
            .fold(0.0_f32, f32::max)
            .sqrt();
        Some(Self { center, radius })
    }

    /// This sphere carried by `model`, an affine model matrix: one that holds
    /// every point the matrix carries from inside this one.
    ///
    /// The radius grows by the most the matrix stretches any direction (a bound
    /// on it that is exact for any rotation and axis scale, and still holds
    /// under shear). A matrix that is not affine has no such bound, so its
    /// sphere is infinite, and kept by every frustum.
    #[must_use]
    pub fn transformed(&self, model: Mat4) -> Self {
        if model.row(3) != Vec4::W {
            return Self {
                center: model.transform_point3(self.center),
                radius: f32::INFINITY,
            };
        }
        let columns = [
            model.x_axis.truncate(),
            model.y_axis.truncate(),
            model.z_axis.truncate(),
        ];
        // The largest eigenvalue of MᵀM is the matrix's stretch squared; no
        // row of MᵀM sums (in magnitude) to less than it (Gershgorin). For a
        // rotation times an axis scale MᵀM is diagonal and the bound is exact.
        let stretch_squared = columns
            .iter()
            .map(|a| columns.iter().map(|b| a.dot(*b).abs()).sum::<f32>())
            .fold(0.0_f32, f32::max);
        Self {
            center: model.transform_point3(self.center),
            radius: self.radius * stretch_squared.sqrt(),
        }
    }
}

/// The planes bounding what a view-projection can see, each facing inward.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frustum {
    /// `(normal, distance)`: a point `p` is inside a plane when
    /// `normal · p + distance >= 0`. Unit normals, so that is a distance.
    planes: [Vec4; 6],
}

impl Frustum {
    /// The frustum `view_projection` (world → clip space, depth `0..1`) sees:
    /// its four sides, near plane and far plane.
    ///
    /// The depth planes are `0 <= z <= w` whichever way depth runs, so a
    /// reversed-depth projection works too. A plane the matrix does not have
    /// (an infinite far plane) keeps everything.
    #[must_use]
    pub fn of_view_projection(view_projection: Mat4) -> Self {
        let [x, y, z, w] = rows(view_projection);
        Self {
            planes: [w + x, w - x, w + y, w - y, z, w - z].map(normalized),
        }
    }

    /// The frustum the sun's shadow pass draws casters into, from its light
    /// view-projection: its four sides and far plane, but **not** its near
    /// plane.
    ///
    /// The shadow pass clamps depth rather than clipping it, so a caster
    /// between the sun and the near plane is flattened onto it and still casts.
    #[must_use]
    pub fn of_shadow_casters(light_view_projection: Mat4) -> Self {
        let [x, y, z, w] = rows(light_view_projection);
        Self {
            planes: [w + x, w - x, w + y, w - y, w - z, KEEP_ALL].map(normalized),
        }
    }

    /// Whether `sphere` reaches into the frustum: `false` only when it lies
    /// wholly outside one of its planes. A sphere that is not finite is kept.
    #[must_use]
    pub fn sees(&self, sphere: &Sphere) -> bool {
        self.planes.iter().all(|plane| {
            let distance = plane.truncate().dot(sphere.center) + plane.w;
            // Only a sphere surely outside is culled: a NaN compares as
            // neither, and keeps it.
            distance.partial_cmp(&-sphere.radius) != Some(std::cmp::Ordering::Less)
        })
    }
}

/// A plane every point is inside.
const KEEP_ALL: Vec4 = Vec4::new(0.0, 0.0, 0.0, 1.0);

/// The rows of `m`.
fn rows(m: Mat4) -> [Vec4; 4] {
    [m.row(0), m.row(1), m.row(2), m.row(3)]
}

/// `plane` scaled to a unit normal, or [`KEEP_ALL`] if it has no normal to
/// speak of (or is not finite).
fn normalized(plane: Vec4) -> Vec4 {
    let length = plane.truncate().length();
    if length > 1e-12 && length.is_finite() && plane.is_finite() {
        plane / length
    } else {
        KEEP_ALL
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stickshift_math::glam::Quat;

    fn records(positions: &[[f32; 3]], stride: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        for p in positions {
            let start = bytes.len();
            for c in p {
                bytes.extend_from_slice(&c.to_ne_bytes());
            }
            bytes.resize(start + stride, 0xAB);
        }
        bytes
    }

    fn camera() -> Mat4 {
        // At the origin looking down -Z, 90° vertical, square, 0.1..100.
        Mat4::perspective_rh(90f32.to_radians(), 1.0, 0.1, 100.0)
    }

    fn sphere(center: [f32; 3], radius: f32) -> Sphere {
        Sphere {
            center: Vec3::from(center),
            radius,
        }
    }

    #[test]
    fn the_sphere_is_centred_on_the_box_and_reaches_the_farthest_position() {
        let bytes = records(&[[0.0, 0.0, 0.0], [10.0, 2.0, 0.0], [4.0, 0.0, 4.0]], 36);
        let s = Sphere::around_positions(&bytes, 36).unwrap();
        assert_eq!(s.center, Vec3::new(5.0, 1.0, 2.0));
        let farthest = Vec3::new(0.0, 0.0, 0.0).distance(s.center);
        assert!((s.radius - farthest).abs() < 1e-5);
        for p in [[0.0, 0.0, 0.0], [10.0, 2.0, 0.0], [4.0, 0.0, 4.0]] {
            assert!(Vec3::from(p).distance(s.center) <= s.radius + 1e-5);
        }
    }

    #[test]
    fn a_partial_record_short_stride_or_unfinite_positions_give_no_sphere() {
        assert_eq!(Sphere::around_positions(&[], 32), None);
        assert_eq!(Sphere::around_positions(&[0; 20], 32), None);
        assert_eq!(Sphere::around_positions(&[0; 64], 8), None);
        let nan = records(&[[f32::NAN, 0.0, 0.0], [f32::INFINITY, 1.0, 1.0]], 32);
        assert_eq!(Sphere::around_positions(&nan, 32), None);
        // A finite position among them still bounds the rest.
        let mixed = records(&[[f32::NAN, 0.0, 0.0], [1.0, 1.0, 1.0]], 32);
        assert_eq!(
            Sphere::around_positions(&mixed, 32),
            Some(sphere([1.0, 1.0, 1.0], 0.0))
        );
    }

    #[test]
    fn a_transformed_sphere_holds_every_carried_point() {
        let points = [
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
            Vec3::new(-0.6, 0.6, -0.5),
            Vec3::new(0.577, -0.577, 0.577),
        ];
        let unit = sphere([0.0, 0.0, 0.0], 1.0);
        let shear = Mat4::from_cols(
            Vec4::new(1.0, 0.0, 0.0, 0.0),
            Vec4::new(1.5, 1.0, 0.0, 0.0),
            Vec4::new(0.0, -0.7, 1.0, 0.0),
            Vec4::new(3.0, 4.0, 5.0, 1.0),
        );
        let trs = Mat4::from_scale_rotation_translation(
            Vec3::new(2.0, 0.5, 3.0),
            Quat::from_rotation_y(0.7) * Quat::from_rotation_x(-0.3),
            Vec3::new(-8.0, 1.0, 2.0),
        );
        for model in [shear, trs] {
            let carried = unit.transformed(model);
            for p in points {
                let q = model.transform_point3(p);
                assert!(
                    q.distance(carried.center) <= carried.radius + 1e-4,
                    "{model:?}"
                );
            }
        }
        // Exact for a rotation and an axis scale: the largest scale.
        assert!((unit.transformed(trs).radius - 3.0).abs() < 1e-4);
    }

    #[test]
    fn a_matrix_that_is_not_affine_gives_an_infinite_sphere() {
        let s = sphere([0.0, 0.0, 0.0], 1.0).transformed(camera());
        assert!(s.radius.is_infinite());
        assert!(Frustum::of_view_projection(camera()).sees(&s));
    }

    #[test]
    fn the_camera_sees_what_is_in_front_and_not_what_is_behind_or_beside() {
        let frustum = Frustum::of_view_projection(camera());
        assert!(frustum.sees(&sphere([0.0, 0.0, -10.0], 1.0)));
        // Behind the camera, past the far plane, wholly off to a side.
        assert!(!frustum.sees(&sphere([0.0, 0.0, 10.0], 1.0)));
        assert!(!frustum.sees(&sphere([0.0, 0.0, -120.0], 5.0)));
        assert!(!frustum.sees(&sphere([30.0, 0.0, -10.0], 1.0)));
        assert!(!frustum.sees(&sphere([0.0, -30.0, -10.0], 1.0)));
        // Straddling a side, the near plane or the far plane: kept.
        assert!(frustum.sees(&sphere([10.5, 0.0, -10.0], 1.0)));
        assert!(frustum.sees(&sphere([0.0, 0.0, 0.5], 1.0)));
        assert!(frustum.sees(&sphere([0.0, 0.0, -100.5], 1.0)));
    }

    #[test]
    fn no_sphere_reaching_into_the_frustum_is_culled() {
        // Sweep spheres out across a side plane (x = -z at this field of view):
        // each whose innermost point is inside is kept.
        let frustum = Frustum::of_view_projection(camera());
        for i in 0..200 {
            let x = 8.0 + i as f32 * 0.025;
            let s = sphere([x, 0.0, -10.0], 1.0);
            let nearest = s.center - Vec3::new(1.0, 0.0, 1.0).normalize() * s.radius;
            let clip = camera() * nearest.extend(1.0);
            let inside = clip.x <= clip.w + 1e-4;
            if inside {
                assert!(frustum.sees(&s), "x = {x}");
            }
        }
    }

    #[test]
    fn reversed_and_infinite_projections_cull_only_what_they_can() {
        let reversed =
            Frustum::of_view_projection(Mat4::perspective_rh(90f32.to_radians(), 1.0, 100.0, 0.1));
        assert!(reversed.sees(&sphere([0.0, 0.0, -10.0], 1.0)));
        assert!(!reversed.sees(&sphere([0.0, 0.0, 10.0], 1.0)));
        let infinite = Frustum::of_view_projection(Mat4::perspective_infinite_rh(
            90f32.to_radians(),
            1.0,
            0.1,
        ));
        assert!(infinite.sees(&sphere([0.0, 0.0, -1.0e6], 1.0)));
        assert!(!infinite.sees(&sphere([0.0, 0.0, 10.0], 1.0)));
    }

    #[test]
    fn shadow_casters_nearer_the_sun_than_the_near_plane_still_cast() {
        // The sun's ortho box: x, y in -10..10, depth 0..50 along -Z from the
        // origin.
        let light = Mat4::orthographic_rh(-10.0, 10.0, -10.0, 10.0, 0.0, 50.0);
        let casters = Frustum::of_shadow_casters(light);
        let everything = Frustum::of_view_projection(light);
        let before_near = sphere([0.0, 0.0, 20.0], 1.0);
        assert!(!everything.sees(&before_near));
        assert!(casters.sees(&before_near));
        // Beyond the far plane or off a side, nothing is cast into the map.
        assert!(!casters.sees(&sphere([0.0, 0.0, -60.0], 1.0)));
        assert!(!casters.sees(&sphere([15.0, 0.0, -10.0], 1.0)));
        assert!(casters.sees(&sphere([0.0, 0.0, -10.0], 1.0)));
    }

    #[test]
    fn anything_not_finite_is_kept() {
        let frustum = Frustum::of_view_projection(camera());
        assert!(frustum.sees(&sphere([f32::NAN, 0.0, 0.0], 1.0)));
        assert!(frustum.sees(&sphere([0.0, 0.0, 10.0], f32::INFINITY)));
        assert!(frustum.sees(&sphere([0.0, 0.0, 10.0], f32::NAN)));
        let broken = Frustum::of_view_projection(Mat4::from_cols_array(&[f32::NAN; 16]));
        assert!(broken.sees(&sphere([0.0, 0.0, 10.0], 1.0)));
    }
}
