//! Primitive solid shapes: geometry queries (SDF, ray casts, surface sampling) and
//! their uniformly-magnetized B-field.
//!
//! All shapes are centred on the local origin. Cylinders, rings and tori have their
//! axis along local +Z.

use crate::analytic;
use glam::DVec3;
use std::f64::consts::{PI, TAU};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    /// Rectangular box with full edge lengths `size`.
    Cuboid { size: DVec3 },
    /// Solid cylinder, axis along local Z.
    Cylinder { radius: f64, height: f64 },
    Sphere { radius: f64 },
    /// A ring magnet ("donut"): a cylinder with a coaxial hole, axis along local Z.
    Ring { inner_radius: f64, outer_radius: f64, height: f64 },
    /// A torus: a tube of radius `minor_radius` swept round a circle of radius
    /// `major_radius` in the local XY plane.
    Torus { major_radius: f64, minor_radius: f64 },
    /// An arc segment, the curved magnet of electric motors: the slice of a ring (axis
    /// parallel to local Z) that spans `angle` radians, symmetric about the local +X
    /// axis. The local origin is its centre of mass, so the ring's axis runs through
    /// `(-arc_centroid(..), 0, 0)`. (The centre of mass makes the dipole far field as
    /// accurate as for the symmetric shapes.)
    Arc { inner_radius: f64, outer_radius: f64, height: f64, angle: f64 },
}

/// Distance from an arc segment's ring axis to its centre of mass, which is its local
/// origin.
pub fn arc_centroid(inner_radius: f64, outer_radius: f64, angle: f64) -> f64 {
    let half = 0.5 * angle;
    let sinc = if half < 1e-9 { 1.0 } else { half.sin() / half };
    let (ri, ro) = (inner_radius, outer_radius);
    2.0 * (ro * ro * ro - ri * ri * ri) / (3.0 * (ro * ro - ri * ri)) * sinc
}

/// Exact signed distance from `p` (in plan, measured from the ring's centre) to an arc
/// segment's cross-section.
fn arc_section_distance(p: glam::DVec2, ri: f64, ro: f64, half: f64) -> f64 {
    // The section is symmetric about the X axis: fold onto the upper half.
    let q = glam::DVec2::new(p.x, p.y.abs());
    let (r, theta) = (q.length(), q.y.atan2(q.x));
    let end = glam::DVec2::new(half.cos(), half.sin());
    // To an arc: straight out if within its span, otherwise to its end.
    let to_arc = |radius: f64| if theta <= half { (r - radius).abs() } else { (q - radius * end).length() };
    let along = (q - ri * end).dot(end).clamp(0.0, ro - ri);
    let to_end = (q - (ri + along) * end).length();
    let d = to_arc(ri).min(to_arc(ro)).min(to_end);
    if theta <= half && r >= ri && r <= ro { -d } else { d }
}

/// Number of exact annular slabs the torus field is built from. More is closer to the
/// smooth surface, and proportionally slower.
const TORUS_SLABS: usize = 16;

/// A point on a body's surface, used to seed field lines.
#[derive(Clone, Copy, Debug)]
pub struct SurfaceSample {
    pub position: DVec3,
    /// Outward unit normal.
    pub normal: DVec3,
    /// Surface area this sample represents.
    pub area: f64,
}

impl Shape {
    pub fn name(&self) -> &'static str {
        match self {
            Shape::Cuboid { .. } => "Block",
            Shape::Cylinder { .. } => "Cylinder",
            Shape::Sphere { .. } => "Sphere",
            Shape::Ring { .. } => "Donut",
            Shape::Torus { .. } => "Torus",
            Shape::Arc { .. } => "Arc",
        }
    }

    pub fn volume(&self) -> f64 {
        match *self {
            Shape::Cuboid { size } => size.x * size.y * size.z,
            Shape::Cylinder { radius, height } => PI * radius * radius * height,
            Shape::Sphere { radius } => 4.0 / 3.0 * PI * radius.powi(3),
            Shape::Ring { inner_radius, outer_radius, height } => PI * (outer_radius.powi(2) - inner_radius.powi(2)) * height,
            Shape::Torus { major_radius, minor_radius } => 2.0 * PI * PI * major_radius * minor_radius * minor_radius,
            Shape::Arc { inner_radius, outer_radius, height, angle } => {
                0.5 * angle * (outer_radius.powi(2) - inner_radius.powi(2)) * height
            }
        }
    }

    pub fn surface_area(&self) -> f64 {
        match *self {
            Shape::Cuboid { size } => 2.0 * (size.x * size.y + size.y * size.z + size.z * size.x),
            Shape::Cylinder { radius, height } => TAU * radius * (radius + height),
            Shape::Sphere { radius } => 4.0 * PI * radius * radius,
            Shape::Ring { inner_radius: ri, outer_radius: ro, height } => TAU * (ro + ri) * height + TAU * (ro * ro - ri * ri),
            Shape::Torus { major_radius, minor_radius } => 4.0 * PI * PI * major_radius * minor_radius,
            Shape::Arc { inner_radius: ri, outer_radius: ro, height, angle } => {
                angle * (ro * ro - ri * ri) + angle * (ro + ri) * height + 2.0 * (ro - ri) * height
            }
        }
    }

    /// Radius of the smallest origin-centred sphere enclosing the shape.
    pub fn bounding_radius(&self) -> f64 {
        match *self {
            Shape::Cuboid { size } => 0.5 * size.length(),
            Shape::Cylinder { radius, height } => (radius * radius + 0.25 * height * height).sqrt(),
            Shape::Sphere { radius } => radius,
            Shape::Ring { outer_radius, height, .. } => (outer_radius * outer_radius + 0.25 * height * height).sqrt(),
            Shape::Torus { major_radius, minor_radius } => major_radius + minor_radius,
            Shape::Arc { inner_radius: ri, outer_radius: ro, height, angle } => {
                // The farthest points are corners at the ends of the arc.
                let c = arc_centroid(ri, ro, angle);
                let cos = (0.5 * angle).cos();
                let reach = |r: f64| r * r + c * c - 2.0 * r * c * cos;
                (reach(ri).max(reach(ro)) + 0.25 * height * height).sqrt()
            }
        }
    }

    /// Half-extents of the local axis-aligned bounding box. For an arc segment, which
    /// isn't symmetric about its origin, the smallest such box centred on the origin.
    pub fn half_extents(&self) -> DVec3 {
        match *self {
            Shape::Cuboid { size } => 0.5 * size,
            Shape::Cylinder { radius, height } => DVec3::new(radius, radius, 0.5 * height),
            Shape::Sphere { radius } => DVec3::splat(radius),
            Shape::Ring { outer_radius, height, .. } => DVec3::new(outer_radius, outer_radius, 0.5 * height),
            Shape::Torus { major_radius, minor_radius } => {
                DVec3::new(major_radius + minor_radius, major_radius + minor_radius, minor_radius)
            }
            Shape::Arc { inner_radius: ri, outer_radius: ro, height, angle } => {
                let half = 0.5 * angle;
                let c = arc_centroid(ri, ro, angle);
                let near = if half.cos() >= 0.0 { ri * half.cos() } else { ro * half.cos() };
                let wide = if half >= 0.5 * PI { ro } else { ro * half.sin() };
                DVec3::new((ro - c).max(c - near), wide, 0.5 * height)
            }
        }
    }

    /// Exact signed distance (negative inside).
    pub fn signed_distance(&self, p: DVec3) -> f64 {
        match *self {
            Shape::Cuboid { size } => {
                let q = p.abs() - 0.5 * size;
                q.max(DVec3::ZERO).length() + q.max_element().min(0.0)
            }
            Shape::Cylinder { radius, height } => {
                let d = glam::DVec2::new(p.truncate().length() - radius, p.z.abs() - 0.5 * height);
                d.max(glam::DVec2::ZERO).length() + d.max_element().min(0.0)
            }
            Shape::Sphere { radius } => p.length() - radius,
            Shape::Ring { inner_radius, outer_radius, height } => {
                // A rectangle in the (r, z) half-plane, revolved.
                let r = p.truncate().length();
                let d = glam::DVec2::new(
                    (r - 0.5 * (inner_radius + outer_radius)).abs() - 0.5 * (outer_radius - inner_radius),
                    p.z.abs() - 0.5 * height,
                );
                d.max(glam::DVec2::ZERO).length() + d.max_element().min(0.0)
            }
            Shape::Torus { major_radius, minor_radius } => {
                glam::DVec2::new(p.truncate().length() - major_radius, p.z).length() - minor_radius
            }
            Shape::Arc { inner_radius, outer_radius, height, angle } => {
                // The exact distance to the cross-section, extruded.
                let c = arc_centroid(inner_radius, outer_radius, angle);
                let plan = glam::DVec2::new(p.x + c, p.y);
                let d = glam::DVec2::new(
                    arc_section_distance(plan, inner_radius, outer_radius, 0.5 * angle),
                    p.z.abs() - 0.5 * height,
                );
                d.max(glam::DVec2::ZERO).length() + d.max_element().min(0.0)
            }
        }
    }

    /// Support function: the largest `p·dir` over the solid. Placing the body at
    /// `support(-n)` above a surface with outward normal `n` makes it just touch.
    pub fn support(&self, dir: DVec3) -> f64 {
        match *self {
            Shape::Cuboid { size } => (0.5 * size * dir.abs()).element_sum(),
            Shape::Cylinder { radius, height } => radius * dir.truncate().length() + 0.5 * height * dir.z.abs(),
            Shape::Sphere { radius } => radius * dir.length(),
            Shape::Ring { outer_radius, height, .. } => outer_radius * dir.truncate().length() + 0.5 * height * dir.z.abs(),
            Shape::Torus { major_radius, minor_radius } => major_radius * dir.truncate().length() + minor_radius * dir.length(),
            Shape::Arc { inner_radius, outer_radius, height, angle } => {
                // In plan the extreme points are the outer arc and the two inner corners.
                let half = 0.5 * angle;
                let plan = dir.truncate();
                let corner = |r: f64| r * (half.cos() * plan.x + half.sin() * plan.y.abs());
                let facing_arc = plan != glam::DVec2::ZERO && plan.y.abs().atan2(plan.x) <= half;
                let reach = if facing_arc { outer_radius * plan.length() } else { corner(outer_radius) };
                reach.max(corner(inner_radius)) + 0.5 * height * dir.z.abs()
                    - arc_centroid(inner_radius, outer_radius, angle) * dir.x
            }
        }
    }

    /// Outward unit normal of the surface nearest `p` (the SDF gradient).
    pub fn normal(&self, p: DVec3) -> DVec3 {
        let h = 1e-5 * self.bounding_radius().max(1e-6);
        let d = |o: DVec3| self.signed_distance(p + o);
        DVec3::new(d(DVec3::X * h) - d(-DVec3::X * h), d(DVec3::Y * h) - d(-DVec3::Y * h), d(DVec3::Z * h) - d(-DVec3::Z * h))
            .normalize_or(DVec3::Z)
    }

    pub fn contains(&self, p: DVec3) -> bool {
        self.signed_distance(p) < 0.0
    }

    /// Distance along the ray to the first surface hit, if any (`dir` need not be unit).
    pub fn ray_intersect(&self, origin: DVec3, dir: DVec3) -> Option<f64> {
        match *self {
            Shape::Ring { .. } | Shape::Torus { .. } | Shape::Arc { .. } => self.ray_march(origin, dir),
            Shape::Cuboid { size } => ray_box(origin, dir, 0.5 * size),
            Shape::Sphere { radius } => {
                let a = dir.length_squared();
                let b = origin.dot(dir);
                let c = origin.length_squared() - radius * radius;
                let disc = b * b - a * c;
                if disc < 0.0 {
                    return None;
                }
                let sq = disc.sqrt();
                [(-b - sq) / a, (-b + sq) / a].into_iter().find(|&t| t >= 0.0)
            }
            Shape::Cylinder { radius, height } => {
                let hh = 0.5 * height;
                let mut best: Option<f64> = None;
                let mut consider = |t: f64| {
                    if t >= 0.0 && best.is_none_or(|b| t < b) {
                        best = Some(t);
                    }
                };
                // Curved side.
                let a = dir.x * dir.x + dir.y * dir.y;
                if a > 1e-18 {
                    let b = origin.x * dir.x + origin.y * dir.y;
                    let c = origin.x * origin.x + origin.y * origin.y - radius * radius;
                    let disc = b * b - a * c;
                    if disc >= 0.0 {
                        let sq = disc.sqrt();
                        for t in [(-b - sq) / a, (-b + sq) / a] {
                            if (origin.z + t * dir.z).abs() <= hh {
                                consider(t);
                            }
                        }
                    }
                }
                // Caps.
                if dir.z.abs() > 1e-18 {
                    for zc in [-hh, hh] {
                        let t = (zc - origin.z) / dir.z;
                        let q = origin + t * dir;
                        if q.x * q.x + q.y * q.y <= radius * radius {
                            consider(t);
                        }
                    }
                }
                best
            }
        }
    }

    /// Sphere tracing against the signed distance, for shapes with holes. Starts from
    /// where the ray enters the bounding sphere.
    fn ray_march(&self, origin: DVec3, dir: DVec3) -> Option<f64> {
        let len = dir.length();
        if len == 0.0 {
            return None;
        }
        let d = dir / len;
        let entry = Shape::Sphere { radius: self.bounding_radius() * 1.001 }.ray_intersect(origin, d)?;
        let exit = entry + 2.1 * self.bounding_radius();
        let eps = 1e-6 * self.bounding_radius();
        let mut t = entry;
        for _ in 0..256 {
            let dist = self.signed_distance(origin + d * t);
            if dist < eps {
                return Some(t / len);
            }
            t += dist;
            if t > exit {
                return None;
            }
        }
        None
    }

    /// Roughly `count` well-distributed surface samples (local frame). Points within each
    /// face follow a low-discrepancy sequence, so any every-k-th subset stays spread out.
    pub fn surface_samples(&self, count: usize) -> Vec<SurfaceSample> {
        let count = count.max(16);
        let spacing2 = self.surface_area() / count as f64;
        let mut out = Vec::with_capacity(count + 16);
        match *self {
            Shape::Cuboid { size } => {
                let half = 0.5 * size;
                for axis in 0..3 {
                    let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                    let area = size[u] * size[v];
                    let n = ((area / spacing2).round() as usize).max(4);
                    for sign in [1.0, -1.0] {
                        let mut normal = DVec3::ZERO;
                        normal[axis] = sign;
                        for i in 0..n {
                            let (s, t) = r2(i);
                            let mut pos = DVec3::ZERO;
                            pos[axis] = sign * half[axis];
                            pos[u] = (s - 0.5) * size[u];
                            pos[v] = (t - 0.5) * size[v];
                            out.push(SurfaceSample { position: pos, normal, area: area / n as f64 });
                        }
                    }
                }
            }
            Shape::Cylinder { radius, height } => {
                let cap_area = PI * radius * radius;
                let n_cap = ((cap_area / spacing2).round() as usize).max(4);
                for sign in [1.0, -1.0] {
                    for i in 0..n_cap {
                        let r = radius * ((i as f64 + 0.5) / n_cap as f64).sqrt();
                        let th = i as f64 * GOLDEN_ANGLE;
                        out.push(SurfaceSample {
                            position: DVec3::new(r * th.cos(), r * th.sin(), sign * 0.5 * height),
                            normal: DVec3::new(0.0, 0.0, sign),
                            area: cap_area / n_cap as f64,
                        });
                    }
                }
                let side_area = TAU * radius * height;
                let n_side = ((side_area / spacing2).round() as usize).max(8);
                for i in 0..n_side {
                    let (s, t) = r2(i);
                    let th = s * TAU;
                    let normal = DVec3::new(th.cos(), th.sin(), 0.0);
                    out.push(SurfaceSample {
                        position: radius * normal + DVec3::Z * (t - 0.5) * height,
                        normal,
                        area: side_area / n_side as f64,
                    });
                }
            }
            Shape::Ring { inner_radius: ri, outer_radius: ro, height } => {
                let cap_area = PI * (ro * ro - ri * ri);
                let n_cap = ((cap_area / spacing2).round() as usize).max(8);
                for sign in [1.0, -1.0] {
                    for i in 0..n_cap {
                        // Uniform in area between the two radii.
                        let r = (ri * ri + (ro * ro - ri * ri) * (i as f64 + 0.5) / n_cap as f64).sqrt();
                        let th = i as f64 * GOLDEN_ANGLE;
                        out.push(SurfaceSample {
                            position: DVec3::new(r * th.cos(), r * th.sin(), sign * 0.5 * height),
                            normal: DVec3::new(0.0, 0.0, sign),
                            area: cap_area / n_cap as f64,
                        });
                    }
                }
                for (radius, outward) in [(ro, 1.0), (ri, -1.0)] {
                    let side_area = TAU * radius * height;
                    let n_side = ((side_area / spacing2).round() as usize).max(8);
                    for i in 0..n_side {
                        let (s, t) = r2(i);
                        let radial = DVec3::new((s * TAU).cos(), (s * TAU).sin(), 0.0);
                        out.push(SurfaceSample {
                            position: radius * radial + DVec3::Z * (t - 0.5) * height,
                            normal: outward * radial,
                            area: side_area / n_side as f64,
                        });
                    }
                }
            }
            Shape::Arc { inner_radius: ri, outer_radius: ro, height, angle } => {
                let shift = DVec3::new(-arc_centroid(ri, ro, angle), 0.0, 0.0);
                let cap_area = 0.5 * angle * (ro * ro - ri * ri);
                let n_cap = ((cap_area / spacing2).round() as usize).max(8);
                for sign in [1.0, -1.0] {
                    for i in 0..n_cap {
                        // Uniform in area between the two radii.
                        let (s, t) = r2(i);
                        let r = (ri * ri + (ro * ro - ri * ri) * s).sqrt();
                        let th = (t - 0.5) * angle;
                        out.push(SurfaceSample {
                            position: DVec3::new(r * th.cos(), r * th.sin(), sign * 0.5 * height) + shift,
                            normal: DVec3::new(0.0, 0.0, sign),
                            area: cap_area / n_cap as f64,
                        });
                    }
                }
                // Outer wall faces out, inner wall faces the ring's axis.
                for (radius, outward) in [(ro, 1.0), (ri, -1.0)] {
                    let side_area = angle * radius * height;
                    let n_side = ((side_area / spacing2).round() as usize).max(8);
                    for i in 0..n_side {
                        let (s, t) = r2(i);
                        let th = (s - 0.5) * angle;
                        let radial = DVec3::new(th.cos(), th.sin(), 0.0);
                        out.push(SurfaceSample {
                            position: radius * radial + DVec3::Z * (t - 0.5) * height + shift,
                            normal: outward * radial,
                            area: side_area / n_side as f64,
                        });
                    }
                }
                // The flat ends.
                let end_area = (ro - ri) * height;
                let n_end = ((end_area / spacing2).round() as usize).max(4);
                for side in [1.0, -1.0] {
                    let (sn, cs) = (side * 0.5 * angle).sin_cos();
                    let radial = DVec3::new(cs, sn, 0.0);
                    let normal = side * DVec3::new(-sn, cs, 0.0);
                    for i in 0..n_end {
                        let (s, t) = r2(i);
                        out.push(SurfaceSample {
                            position: (ri + s * (ro - ri)) * radial + DVec3::Z * (t - 0.5) * height + shift,
                            normal,
                            area: end_area / n_end as f64,
                        });
                    }
                }
            }
            Shape::Torus { major_radius: big, minor_radius: a } => {
                // Uniform in the two angles, each sample carrying its own patch of area.
                let n = count;
                let total = self.surface_area();
                let mut weights = Vec::with_capacity(n);
                for i in 0..n {
                    let (s, t) = r2(i);
                    let (u, v) = (s * TAU, t * TAU);
                    let normal = DVec3::new(v.cos() * u.cos(), v.cos() * u.sin(), v.sin());
                    let position = DVec3::new((big + a * v.cos()) * u.cos(), (big + a * v.cos()) * u.sin(), a * v.sin());
                    weights.push(big + a * v.cos());
                    out.push(SurfaceSample { position, normal, area: 0.0 });
                }
                let sum: f64 = weights.iter().sum();
                for (sample, w) in out.iter_mut().zip(weights) {
                    sample.area = total * w / sum;
                }
            }
            Shape::Sphere { radius } => {
                let n = count;
                for i in 0..n {
                    let z = 1.0 - 2.0 * (i as f64 + 0.5) / n as f64;
                    let r = (1.0 - z * z).sqrt();
                    let th = i as f64 * GOLDEN_ANGLE;
                    let normal = DVec3::new(r * th.cos(), r * th.sin(), z);
                    out.push(SurfaceSample {
                        position: radius * normal,
                        normal,
                        area: self.surface_area() / n as f64,
                    });
                }
            }
        }
        out
    }

    /// B-field (tesla, local frame) of this shape uniformly magnetized with polarization `j`.
    pub fn b_field(&self, p: DVec3, j: DVec3) -> DVec3 {
        match *self {
            Shape::Cuboid { size } => analytic::cuboid_field(p, 0.5 * size, j),
            Shape::Cylinder { radius, height } => analytic::cylinder_field(p, radius, 0.5 * height, j),
            Shape::Sphere { radius } => analytic::sphere_field(p, radius, j),
            Shape::Ring { inner_radius, outer_radius, height } => {
                // Superposition: the full cylinder minus the cylinder of the hole. Exact.
                analytic::cylinder_field(p, outer_radius, 0.5 * height, j)
                    - analytic::cylinder_field(p, inner_radius, 0.5 * height, j)
            }
            Shape::Torus { major_radius, minor_radius } => torus_field(p, major_radius, minor_radius, j),
            Shape::Arc { inner_radius, outer_radius, height, angle } => {
                let axis = DVec3::X * arc_centroid(inner_radius, outer_radius, angle);
                analytic::arc_field(p + axis, inner_radius, outer_radius, 0.5 * height, 0.5 * angle, j)
            }
        }
    }
}

/// A torus has no closed-form field, so it is built from [`TORUS_SLABS`] exact ring
/// slabs stacked through its thickness. Slab boundaries are spaced evenly in the tube's
/// polar angle (so they crowd where the cross-section changes fastest), and each slab's
/// width is the mean chord of the tube over its height, so every slab holds exactly the
/// torus's volume in that band and the total moment is exact. Away from the surface the
/// result converges quickly on the smooth torus; within a fraction of a slab of the
/// surface the stair-steps show.
fn torus_field(p: DVec3, big: f64, a: f64, j: DVec3) -> DVec3 {
    let mut b = DVec3::ZERO;
    // Area of the tube's circular cross-section below height z.
    let below = |z: f64| {
        let z = z.clamp(-a, a);
        a * a * (z / a).asin() + z * (a * a - z * z).sqrt() + 0.5 * PI * a * a
    };
    for k in 0..TORUS_SLABS {
        let z0 = -a * (PI * k as f64 / TORUS_SLABS as f64).cos();
        let z1 = -a * (PI * (k + 1) as f64 / TORUS_SLABS as f64).cos();
        let h = z1 - z0;
        if h <= 0.0 {
            continue;
        }
        let half_width = 0.5 * (below(z1) - below(z0)) / h;
        let offset = DVec3::new(0.0, 0.0, 0.5 * (z0 + z1));
        let ri = (big - half_width).max(0.0);
        let ro = big + half_width;
        let q = p - offset;
        b += analytic::cylinder_field(q, ro, 0.5 * h, j) - analytic::cylinder_field(q, ri, 0.5 * h, j);
    }
    b
}

const GOLDEN_ANGLE: f64 = 2.399_963_229_728_653; // π(3 − √5)

/// Roberts' R2 low-discrepancy sequence on the unit square.
fn r2(i: usize) -> (f64, f64) {
    const G: f64 = 1.324_717_957_244_746; // plastic number
    let a1 = 1.0 / G;
    let a2 = 1.0 / (G * G);
    ((0.5 + a1 * i as f64).fract(), (0.5 + a2 * i as f64).fract())
}

fn ray_box(o: DVec3, d: DVec3, half: DVec3) -> Option<f64> {
    let inv = d.recip();
    let t0 = (-half - o) * inv;
    let t1 = (half - o) * inv;
    let tmin = t0.min(t1).max_element();
    let tmax = t0.max(t1).min_element();
    if tmax < tmin.max(0.0) {
        None
    } else {
        Some(tmin.max(0.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_samples_cover_the_area() {
        for shape in [
            Shape::Cuboid { size: DVec3::new(2.0, 1.0, 0.5) },
            Shape::Cylinder { radius: 0.7, height: 1.3 },
            Shape::Sphere { radius: 1.1 },
            Shape::Ring { inner_radius: 0.4, outer_radius: 1.2, height: 0.5 },
            Shape::Torus { major_radius: 1.5, minor_radius: 0.4 },
            Shape::Arc { inner_radius: 1.5, outer_radius: 2.3, height: 0.8, angle: 1.9 },
            Shape::Arc { inner_radius: 0.3, outer_radius: 1.0, height: 0.5, angle: 5.5 },
        ] {
            let s = shape.surface_samples(3000);
            let area: f64 = s.iter().map(|s| s.area).sum();
            assert!((area / shape.surface_area() - 1.0).abs() < 1e-9, "{shape:?}");
            for x in &s {
                assert!(shape.signed_distance(x.position).abs() < 1e-9, "{shape:?} {x:?}");
            }
        }
    }

    #[test]
    fn support_and_normals() {
        let block = Shape::Cuboid { size: DVec3::new(2.0, 1.0, 0.5) };
        assert!((block.support(DVec3::Y) - 0.5).abs() < 1e-12);
        assert!((block.normal(DVec3::new(0.2, 0.5, 0.1)) - DVec3::Y).length() < 1e-6);
        let disc = Shape::Cylinder { radius: 1.0, height: 0.4 };
        assert!((disc.support(-DVec3::Z) - 0.2).abs() < 1e-12);
        assert!((disc.normal(DVec3::new(0.0, 1.0, 0.0)) - DVec3::Y).length() < 1e-6);
        assert!((Shape::Sphere { radius: 2.0 }.support(DVec3::new(0.0, 3.0, 4.0).normalize()) - 2.0).abs() < 1e-12);
    }

    #[test]
    fn ray_hits() {
        let o = DVec3::new(-5.0, 0.1, 0.05);
        let d = DVec3::X;
        let b = Shape::Cuboid { size: DVec3::splat(1.0) };
        assert!((b.ray_intersect(o, d).unwrap() - 4.5).abs() < 1e-12);
        let c = Shape::Cylinder { radius: 1.0, height: 2.0 };
        let t = c.ray_intersect(o, d).unwrap();
        assert!(c.signed_distance(o + t * d).abs() < 1e-9);
        let top = c.ray_intersect(DVec3::new(0.2, 0.0, 5.0), -DVec3::Z).unwrap();
        assert!((top - 4.0).abs() < 1e-12);
        assert!(Shape::Sphere { radius: 1.0 }.ray_intersect(o, DVec3::Y).is_none());
        // Shapes with holes: a ray down the axis passes straight through.
        let donut = Shape::Ring { inner_radius: 0.5, outer_radius: 1.5, height: 0.4 };
        assert!(donut.ray_intersect(DVec3::new(0.0, 0.0, 5.0), -DVec3::Z).is_none());
        let t = donut.ray_intersect(DVec3::new(1.0, 0.0, 5.0), -DVec3::Z).unwrap();
        assert!((t - 4.8).abs() < 1e-5, "{t}");
        let torus = Shape::Torus { major_radius: 2.0, minor_radius: 0.5 };
        assert!(torus.ray_intersect(DVec3::new(0.0, 0.0, 5.0), -DVec3::Z).is_none());
        let t = torus.ray_intersect(DVec3::new(-5.0, 0.0, 0.0), DVec3::X).unwrap();
        assert!((t - 2.5).abs() < 1e-5, "{t}");
        // An arc segment: a ray along its bisector crosses the ring's axis and the empty
        // middle before meeting the inner face; one from above lands on the top face.
        let arc = Shape::Arc { inner_radius: 1.5, outer_radius: 2.3, height: 0.8, angle: 1.9 };
        let c = arc_centroid(1.5, 2.3, 1.9);
        let t = arc.ray_intersect(DVec3::new(-10.0, 0.0, 0.0), DVec3::X).unwrap();
        assert!((t - (10.0 + 1.5 - c)).abs() < 1e-5, "{t}");
        let t = arc.ray_intersect(DVec3::new(0.0, 0.0, 5.0), -DVec3::Z).unwrap();
        assert!((t - 4.6).abs() < 1e-5, "{t}");
        assert!(arc.ray_intersect(DVec3::new(-c, 0.0, 5.0), -DVec3::Z).is_none(), "the ring's axis is open");
    }

    #[test]
    fn arc_segment_is_placed_by_its_centre_of_mass() {
        for arc in [
            Shape::Arc { inner_radius: 1.5, outer_radius: 2.3, height: 0.8, angle: 1.9 },
            Shape::Arc { inner_radius: 0.3, outer_radius: 1.0, height: 0.5, angle: 5.5 },
        ] {
            let samples = arc.surface_samples(40_000);
            // ∫ x_i dV = ½ ∮ x_i² n_i dA, which must vanish about the centre of mass.
            let first: DVec3 = samples.iter().map(|s| 0.5 * s.position * s.position * s.normal * s.area).sum();
            assert!(first.length() < 0.005 * arc.volume(), "{arc:?}: {first:?}");
            // Support, bounding sphere and box all agree with the surface.
            for dir in [
                DVec3::X,
                -DVec3::X,
                DVec3::Y,
                DVec3::Z,
                DVec3::new(-0.3, 0.8, 0.5).normalize(),
                DVec3::new(-1.0, -0.2, 0.1).normalize(),
            ] {
                let reach = samples.iter().map(|s| s.position.dot(dir)).fold(f64::MIN, f64::max);
                let support = arc.support(dir);
                assert!(support >= reach - 1e-9 && support < reach + 0.03, "{arc:?} {dir:?}: {support} vs {reach}");
            }
            let farthest = samples.iter().map(|s| s.position.length()).fold(0.0, f64::max);
            assert!(arc.bounding_radius() >= farthest - 1e-9 && arc.bounding_radius() < farthest + 0.03);
            let half = arc.half_extents();
            let reach = samples.iter().fold(DVec3::ZERO, |m, s| m.max(s.position.abs()));
            assert!(reach.cmple(half + 1e-9).all() && (half - reach).max_element() < 0.03, "{half:?} vs {reach:?}");
        }
    }

    #[test]
    fn arcs_side_by_side_make_a_ring() {
        // Six 60° segments round one axis are a ring, so their fields must add up to the
        // ring's exact one, inside the magnet and out. This checks the faceted arc field
        // against an independent closed form.
        let (ri, ro, h) = (0.7, 1.3, 0.6);
        let ring = Shape::Ring { inner_radius: ri, outer_radius: ro, height: h };
        let arc = Shape::Arc { inner_radius: ri, outer_radius: ro, height: h, angle: PI / 3.0 };
        let c = arc_centroid(ri, ro, PI / 3.0);
        let points = [
            DVec3::new(0.0, 0.0, 0.0),
            DVec3::new(0.3, 0.2, 0.5),
            DVec3::new(1.0, 0.1, 0.0),
            DVec3::new(-0.4, -0.85, 0.2),
            DVec3::new(1.6, 0.4, 0.2),
            DVec3::new(0.5, 0.9, 0.45),
            DVec3::new(-2.0, 1.5, 1.0),
            DVec3::new(0.0, 0.0, 3.0),
        ];
        for j in [DVec3::new(0.0, 0.0, 1.3), DVec3::new(0.9, -0.4, 0.3)] {
            for p in points {
                let mut sum = DVec3::ZERO;
                for k in 0..6 {
                    let turn = glam::DQuat::from_rotation_z(k as f64 * PI / 3.0);
                    let local = turn.inverse() * (p - turn * DVec3::X * c);
                    sum += turn * arc.b_field(local, turn.inverse() * j);
                }
                let want = ring.b_field(p, j);
                assert!((sum - want).length() < 1e-3 * j.length(), "J {j:?} at {p:?}: {sum:?} vs {want:?}");
            }
        }
    }
}
