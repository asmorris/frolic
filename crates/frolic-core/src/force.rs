//! Forces and torques between permanent magnets.
//!
//! A uniformly magnetized body is equivalent to a layer of magnetic surface charge
//! `σ = J·n̂` on its faces. In the field **B** of the *other* magnets it feels
//!
//! ```text
//! F = (1/μ0) ∮ σ B dA        τ = (1/μ0) ∮ σ (r × B) dA
//! ```
//!
//! The source field is the exact analytic one, and the surface integral is a
//! quadrature whose resolution follows how close the two magnets are. Well-separated
//! pairs use the closed-form dipole–dipole interaction instead. Each pair is evaluated
//! once and the reaction is applied to the partner, so linear and angular momentum are
//! conserved exactly whatever the quadrature error.

use crate::analytic::dipole_field;
use crate::magnet::Magnet;
use crate::shape::{arc_centroid, Shape};
use crate::source::FieldSource;
use glam::DVec3;
use rayon::prelude::*;
use std::f64::consts::{PI, TAU};

/// Vacuum permeability, T·m/A.
pub const MU0: f64 = 4.0e-7 * PI;

/// Beyond this many summed bounding radii a pair is treated as two point dipoles
/// (relative error O((R/d)²), about 1%).
const DIPOLE_RADII: f64 = 5.0;

/// Target number of quadrature points over a whole surface, per resolution level.
const LEVEL_POINTS: [f64; 3] = [40.0, 160.0, 640.0];

/// A force and a torque about the body's own centre, in SI units (N, N·m).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Wrench {
    pub force: DVec3,
    pub torque: DVec3,
}

/// A quadrature point carrying magnetic charge `q = σ·dA` (tesla × length²).
#[derive(Clone, Copy, Debug)]
pub struct Charge {
    pub position: DVec3,
    pub q: f64,
}

/// Quadrature points for the surface charge of `shape` magnetized with polarization
/// `j` (local frame), roughly `spacing` apart. Faces that carry no charge get no points.
pub fn surface_charges(shape: &Shape, j: DVec3, spacing: f64) -> Vec<Charge> {
    let tiny = 1e-9 * j.length();
    let cells = |len: f64| ((len / spacing).ceil() as usize).clamp(1, 96);
    let mut out = Vec::new();
    match *shape {
        Shape::Cuboid { size } => {
            let half = 0.5 * size;
            for axis in 0..3 {
                if j[axis].abs() <= tiny {
                    continue;
                }
                let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                let (nu, nv) = (cells(size[u]), cells(size[v]));
                let q = j[axis] * size[u] * size[v] / (nu * nv) as f64;
                for sign in [1.0, -1.0] {
                    for a in 0..nu {
                        for b in 0..nv {
                            let mut p = DVec3::ZERO;
                            p[axis] = sign * half[axis];
                            p[u] = ((a as f64 + 0.5) / nu as f64 - 0.5) * size[u];
                            p[v] = ((b as f64 + 0.5) / nv as f64 - 0.5) * size[v];
                            out.push(Charge { position: p, q: sign * q });
                        }
                    }
                }
            }
        }
        Shape::Cylinder { radius, height } => {
            if j.z.abs() > tiny {
                // Caps: concentric rings of near-square cells.
                let nr = cells(radius);
                for k in 0..nr {
                    let (r0, r1) = (radius * k as f64 / nr as f64, radius * (k + 1) as f64 / nr as f64);
                    let r = 0.5 * (r0 + r1);
                    let n_phi = ((TAU * r / spacing).ceil() as usize).clamp(6, 256);
                    let q = j.z * PI * (r1 * r1 - r0 * r0) / n_phi as f64;
                    for i in 0..n_phi {
                        let phi = TAU * (i as f64 + 0.5 * (k % 2) as f64) / n_phi as f64;
                        for sign in [1.0, -1.0] {
                            out.push(Charge {
                                position: DVec3::new(r * phi.cos(), r * phi.sin(), sign * 0.5 * height),
                                q: sign * q,
                            });
                        }
                    }
                }
            }
            if j.truncate().length() > tiny {
                let n_phi = ((TAU * radius / spacing).ceil() as usize).clamp(12, 256);
                let nz = cells(height);
                let area = TAU * radius * height / (n_phi * nz) as f64;
                for i in 0..n_phi {
                    let phi = TAU * (i as f64 + 0.5) / n_phi as f64;
                    let (s, c) = phi.sin_cos();
                    for k in 0..nz {
                        let z = ((k as f64 + 0.5) / nz as f64 - 0.5) * height;
                        out.push(Charge { position: DVec3::new(radius * c, radius * s, z), q: (j.x * c + j.y * s) * area });
                    }
                }
            }
        }
        Shape::Ring { inner_radius: ri, outer_radius: ro, height } => {
            if j.z.abs() > tiny {
                // Annular caps: rings of near-square cells.
                let nr = cells(ro - ri);
                for k in 0..nr {
                    let (r0, r1) = (ri + (ro - ri) * k as f64 / nr as f64, ri + (ro - ri) * (k + 1) as f64 / nr as f64);
                    let r = 0.5 * (r0 + r1);
                    let n_phi = ((TAU * r / spacing).ceil() as usize).clamp(8, 256);
                    let q = j.z * PI * (r1 * r1 - r0 * r0) / n_phi as f64;
                    for i in 0..n_phi {
                        let phi = TAU * (i as f64 + 0.5 * (k % 2) as f64) / n_phi as f64;
                        for sign in [1.0, -1.0] {
                            out.push(Charge {
                                position: DVec3::new(r * phi.cos(), r * phi.sin(), sign * 0.5 * height),
                                q: sign * q,
                            });
                        }
                    }
                }
            }
            if j.truncate().length() > tiny {
                // Outer wall faces out, inner wall faces into the hole.
                for (radius, outward) in [(ro, 1.0), (ri, -1.0)] {
                    let n_phi = ((TAU * radius / spacing).ceil() as usize).clamp(12, 256);
                    let nz = cells(height);
                    let area = TAU * radius * height / (n_phi * nz) as f64;
                    for i in 0..n_phi {
                        let phi = TAU * (i as f64 + 0.5) / n_phi as f64;
                        let (s, c) = phi.sin_cos();
                        for k in 0..nz {
                            let z = ((k as f64 + 0.5) / nz as f64 - 0.5) * height;
                            out.push(Charge {
                                position: DVec3::new(radius * c, radius * s, z),
                                q: outward * (j.x * c + j.y * s) * area,
                            });
                        }
                    }
                }
            }
        }
        Shape::Arc { inner_radius: ri, outer_radius: ro, height, angle } => {
            let shift = DVec3::new(-arc_centroid(ri, ro, angle), 0.0, 0.0);
            let half = 0.5 * angle;
            if j.z.abs() > tiny {
                // Top and bottom: bands of near-square cells.
                let nr = cells(ro - ri);
                for k in 0..nr {
                    let (r0, r1) = (ri + (ro - ri) * k as f64 / nr as f64, ri + (ro - ri) * (k + 1) as f64 / nr as f64);
                    let r = 0.5 * (r0 + r1);
                    let n_th = ((angle * r / spacing).ceil() as usize).clamp(2, 256);
                    let q = j.z * 0.5 * angle * (r1 * r1 - r0 * r0) / n_th as f64;
                    for i in 0..n_th {
                        let th = angle * ((i as f64 + 0.5) / n_th as f64 - 0.5);
                        for sign in [1.0, -1.0] {
                            out.push(Charge {
                                position: DVec3::new(r * th.cos(), r * th.sin(), sign * 0.5 * height) + shift,
                                q: sign * q,
                            });
                        }
                    }
                }
            }
            if j.truncate().length() > tiny {
                let nz = cells(height);
                // Curved walls: the outer faces out, the inner faces the ring's axis.
                for (radius, outward) in [(ro, 1.0), (ri, -1.0)] {
                    let n_th = ((angle * radius / spacing).ceil() as usize).clamp(4, 256);
                    let area = angle * radius * height / (n_th * nz) as f64;
                    for i in 0..n_th {
                        let th = angle * ((i as f64 + 0.5) / n_th as f64 - 0.5);
                        let (s, c) = th.sin_cos();
                        for k in 0..nz {
                            let z = ((k as f64 + 0.5) / nz as f64 - 0.5) * height;
                            out.push(Charge {
                                position: DVec3::new(radius * c, radius * s, z) + shift,
                                q: outward * (j.x * c + j.y * s) * area,
                            });
                        }
                    }
                }
                // The flat ends.
                let nr = cells(ro - ri);
                let area = (ro - ri) * height / (nr * nz) as f64;
                for side in [1.0, -1.0] {
                    let (s, c) = (side * half).sin_cos();
                    let sigma = side * (j.y * c - j.x * s);
                    for a in 0..nr {
                        let r = ri + (ro - ri) * (a as f64 + 0.5) / nr as f64;
                        for k in 0..nz {
                            let z = ((k as f64 + 0.5) / nz as f64 - 0.5) * height;
                            out.push(Charge { position: DVec3::new(r * c, r * s, z) + shift, q: sigma * area });
                        }
                    }
                }
            }
        }
        Shape::Torus { major_radius: big, minor_radius: a } => {
            let nu = ((TAU * (big + a) / spacing).ceil() as usize).clamp(16, 512);
            let nv = ((TAU * a / spacing).ceil() as usize).clamp(8, 128);
            let (du, dv) = (TAU / nu as f64, TAU / nv as f64);
            for iu in 0..nu {
                let u = (iu as f64 + 0.5) * du;
                for iv in 0..nv {
                    let v = (iv as f64 + 0.5) * dv;
                    let normal = DVec3::new(v.cos() * u.cos(), v.cos() * u.sin(), v.sin());
                    let rho = big + a * v.cos();
                    out.push(Charge {
                        position: DVec3::new(rho * u.cos(), rho * u.sin(), a * v.sin()),
                        q: j.dot(normal) * a * rho * du * dv,
                    });
                }
            }
        }
        Shape::Sphere { radius } => {
            const GOLDEN_ANGLE: f64 = 2.399_963_229_728_653;
            let area = 4.0 * PI * radius * radius;
            let n = ((area / (spacing * spacing)).ceil() as usize).clamp(24, 4096);
            for i in 0..n {
                let z = 1.0 - 2.0 * (i as f64 + 0.5) / n as f64;
                let r = (1.0 - z * z).sqrt();
                let th = i as f64 * GOLDEN_ANGLE;
                let normal = DVec3::new(r * th.cos(), r * th.sin(), z);
                out.push(Charge { position: radius * normal, q: j.dot(normal) * area / n as f64 });
            }
        }
    }
    // A magnet has no net magnetic charge; remove any quadrature residue so that a
    // uniform field can never produce a net force.
    if !out.is_empty() {
        let mean = out.iter().map(|c| c.q).sum::<f64>() / out.len() as f64;
        for c in &mut out {
            c.q -= mean;
        }
    }
    out
}

/// Precomputed quadrature and pair list for a fixed set of magnets. The magnets may
/// move between calls to [`ForceModel::wrenches`]; their shapes and polarizations may not.
#[derive(Clone, Debug)]
pub struct ForceModel {
    /// Charge clouds per magnet, coarse to fine, in the magnet's local frame.
    clouds: Vec<[Vec<Charge>; 3]>,
    /// Typical size of each magnet (cube root of its volume).
    scale: Vec<f64>,
    pairs: Vec<(usize, usize)>,
    /// Metres per length unit.
    length_unit: f64,
}

impl ForceModel {
    /// `groups[i]` identifies the rigid assembly magnet `i` belongs to: forces between
    /// magnets of the same assembly are internal and are skipped. `length_unit` is the
    /// size of one length unit in metres (0.01 for centimetres).
    pub fn new(magnets: &[Magnet], groups: &[usize], length_unit: f64) -> Self {
        assert_eq!(magnets.len(), groups.len());
        let clouds = magnets
            .iter()
            .map(|m| LEVEL_POINTS.map(|n| surface_charges(&m.shape, m.polarization, (m.shape.surface_area() / n).sqrt())))
            .collect();
        let scale = magnets.iter().map(|m| m.shape.volume().cbrt()).collect();
        let mut pairs = Vec::new();
        for i in 0..magnets.len() {
            for j in i + 1..magnets.len() {
                let live = |m: &Magnet| m.polarization.length_squared() > 0.0;
                if groups[i] != groups[j] && live(&magnets[i]) && live(&magnets[j]) {
                    pairs.push((i, j));
                }
            }
        }
        Self { clouds, scale, pairs, length_unit }
    }

    pub fn pair_count(&self) -> usize {
        self.pairs.len()
    }

    /// Net magnetic force and torque on every magnet, in newtons and newton-metres.
    pub fn wrenches(&self, magnets: &[Magnet]) -> Vec<Wrench> {
        assert_eq!(magnets.len(), self.clouds.len());
        let per_pair: Vec<(Wrench, Wrench)> =
            self.pairs.par_iter().map(|&(i, j)| self.pair(i, j, &magnets[i], &magnets[j])).collect();
        let mut out = vec![Wrench::default(); magnets.len()];
        let (f_unit, t_unit) = (self.length_unit.powi(2) / MU0, self.length_unit.powi(3) / MU0);
        for (&(i, j), (wi, wj)) in self.pairs.iter().zip(&per_pair) {
            for (k, w) in [(i, wi), (j, wj)] {
                out[k].force += w.force * f_unit;
                out[k].torque += w.torque * t_unit;
            }
        }
        out
    }

    /// Wrenches on `a` and `b` from each other, in units of length²·T²  (force) and
    /// length³·T² (torque); the caller scales by 1/μ0 and the length unit.
    fn pair(&self, ia: usize, ib: usize, a: &Magnet, b: &Magnet) -> (Wrench, Wrench) {
        let r = a.pose.translation - b.pose.translation;
        let d = r.length();
        let (ra, rb) = (a.shape.bounding_radius(), b.shape.bounding_radius());
        if d > DIPOLE_RADII * (ra + rb) {
            return dipole_pair(a, b);
        }
        // Integrate over the smaller magnet, where the other's field varies least.
        let (it, target, source, flip) = if self.scale[ia] <= self.scale[ib] { (ia, a, b, false) } else { (ib, b, a, true) };
        // Lower bound on the surface-to-surface gap.
        let gap_from = |m: &Magnet, other: &Magnet, r_other: f64| {
            m.shape.signed_distance(m.pose.to_local_point(other.pose.translation)) - r_other
        };
        let gap = gap_from(a, b, rb).max(gap_from(b, a, ra));
        let s = self.scale[ia].min(self.scale[ib]);
        let level = if gap > 3.0 * s {
            0
        } else if gap > 0.75 * s {
            1
        } else {
            2
        };
        let (mut force, mut torque) = (DVec3::ZERO, DVec3::ZERO);
        for c in &self.clouds[it][level] {
            let arm = target.pose.to_world_vector(c.position);
            let b_field = source.field(target.pose.translation + arm);
            if b_field.is_finite() {
                let f = c.q * b_field;
                force += f;
                torque += arm.cross(f);
            }
        }
        let on_target = Wrench { force, torque };
        // Reaction: equal and opposite force, and a torque that keeps the pair's total
        // angular momentum unchanged.
        let lever = target.pose.translation - source.pose.translation;
        let on_source = Wrench { force: -force, torque: -torque - lever.cross(force) };
        if flip { (on_source, on_target) } else { (on_target, on_source) }
    }
}

/// Closed-form interaction of two point dipoles, in the same units as [`ForceModel::pair`].
fn dipole_pair(a: &Magnet, b: &Magnet) -> (Wrench, Wrench) {
    let (ma, mb) = (a.moment(), b.moment());
    let r = a.pose.translation - b.pose.translation; // from b to a
    let d = r.length();
    let n = r / d;
    let (an, bn) = (ma.dot(n), mb.dot(n));
    let force_on_a = 3.0 / (4.0 * PI * d.powi(4)) * (an * mb + bn * ma + ma.dot(mb) * n - 5.0 * an * bn * n);
    let torque_on_a = ma.cross(dipole_field(r, mb));
    let torque_on_b = mb.cross(dipole_field(-r, ma));
    (Wrench { force: force_on_a, torque: torque_on_a }, Wrench { force: -force_on_a, torque: torque_on_b })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Pose;
    use crate::NDFEB_N42_BR as BR;
    use glam::{DQuat, Vec3Swizzles};

    const CM: f64 = 0.01;

    fn cube(at: DVec3, j: DVec3) -> Magnet {
        Magnet::new(Shape::Cuboid { size: DVec3::splat(1.0) }, Pose::new(at, DQuat::IDENTITY), j)
    }

    fn wrenches(magnets: &[Magnet]) -> Vec<Wrench> {
        let groups: Vec<usize> = (0..magnets.len()).collect();
        ForceModel::new(magnets, &groups, CM).wrenches(magnets)
    }

    #[test]
    fn charge_clouds_carry_the_right_dipole_moment() {
        let j = DVec3::new(0.3, -0.5, 1.1);
        for shape in [
            Shape::Cuboid { size: DVec3::new(2.0, 1.0, 0.5) },
            Shape::Cylinder { radius: 0.7, height: 1.3 },
            Shape::Sphere { radius: 0.9 },
            Shape::Ring { inner_radius: 0.4, outer_radius: 1.1, height: 0.5 },
            Shape::Torus { major_radius: 1.4, minor_radius: 0.45 },
            Shape::Arc { inner_radius: 1.2, outer_radius: 1.8, height: 0.7, angle: 1.1 },
        ] {
            let cloud = surface_charges(&shape, j, 0.05);
            let net: f64 = cloud.iter().map(|c| c.q).sum();
            let moment: DVec3 = cloud.iter().map(|c| c.q * c.position).sum();
            assert!(net.abs() < 1e-9, "{shape:?}");
            // Σ q·r over the surface is exactly J·V.
            let exact = j * shape.volume();
            assert!((moment - exact).length() < 0.01 * exact.length(), "{shape:?}: {moment:?} vs {exact:?}");
        }
    }

    #[test]
    fn touching_cubes_pull_with_a_realistic_force() {
        // Two 1 cm N42 cubes, north to south, in contact: a few kilograms of pull.
        let m = [cube(DVec3::ZERO, DVec3::X * BR), cube(DVec3::X * 1.0, DVec3::X * BR)];
        let w = wrenches(&m);
        assert!(w[0].force.x > 20.0 && w[0].force.x < 80.0, "{:?}", w[0].force);
        assert!((w[0].force + w[1].force).length() < 1e-9);
        assert!(w[0].force.yz().length() < 1e-6 * w[0].force.x);
        // Flipping one magnet turns attraction into repulsion.
        let m = [cube(DVec3::ZERO, DVec3::X * BR), cube(DVec3::X * 1.0, -DVec3::X * BR)];
        assert!(wrenches(&m)[0].force.x < -20.0);
    }

    #[test]
    fn quadrature_agrees_with_dipoles_at_the_handover() {
        let dir = DVec3::new(1.0, 0.4, -0.3).normalize();
        let (ja, jb) = (DVec3::new(0.2, 1.0, 0.1) * BR, DVec3::new(1.0, -0.2, 0.5) * BR);
        let r = Shape::Cuboid { size: DVec3::splat(1.0) }.bounding_radius();
        let d = DIPOLE_RADII * 2.0 * r;
        let near = wrenches(&[cube(DVec3::ZERO, ja), cube(dir * d * 0.999, jb)]);
        let far = wrenches(&[cube(DVec3::ZERO, ja), cube(dir * d * 1.001, jb)]);
        for k in 0..2 {
            assert!((near[k].force - far[k].force).length() < 0.03 * far[k].force.length(), "{near:?} vs {far:?}");
            assert!((near[k].torque - far[k].torque).length() < 0.03 * far[k].torque.length(), "{near:?} vs {far:?}");
        }
    }

    #[test]
    fn pairs_conserve_momentum_and_angular_momentum() {
        let m = [
            Magnet::new(
                Shape::Cylinder { radius: 0.6, height: 2.5 },
                Pose::new(DVec3::new(0.2, 0.1, 0.0), DQuat::from_rotation_x(0.7)),
                DVec3::Z * BR,
            ),
            cube(DVec3::new(2.0, 0.5, -0.4), DVec3::new(0.0, 1.0, 0.3) * BR),
            Magnet::new(Shape::Sphere { radius: 0.8 }, Pose::new(DVec3::new(-1.0, 2.2, 1.0), DQuat::IDENTITY), DVec3::Y * 0.4),
        ];
        let w = wrenches(&m);
        let force: DVec3 = w.iter().map(|w| w.force).sum();
        let torque: DVec3 = w.iter().zip(&m).map(|(w, m)| w.torque + (m.pose.translation * CM).cross(w.force)).sum();
        let scale = w.iter().map(|w| w.force.length()).fold(0.0, f64::max);
        assert!(force.length() < 1e-9 * scale);
        assert!(torque.length() < 1e-9 * scale);
    }

    #[test]
    fn close_pair_matches_a_much_finer_quadrature() {
        // A small disc sitting right at the corner of a bar: the hardest kind of case.
        let big = Magnet::new(Shape::Cuboid { size: DVec3::new(4.0, 1.0, 1.0) }, Pose::default(), DVec3::X * BR);
        let small = Magnet::new(
            Shape::Cylinder { radius: 0.5, height: 0.4 },
            Pose::new(DVec3::new(2.9, 0.6, 0.2), DQuat::from_rotation_y(0.4)),
            DVec3::Z * BR,
        );
        let model = ForceModel::new(&[big.clone(), small.clone()], &[0, 1], CM);
        let (_, on_small) = model.pair(0, 1, &big, &small);
        let (mut force, mut torque) = (DVec3::ZERO, DVec3::ZERO);
        for c in surface_charges(&small.shape, small.polarization, 0.008) {
            let arm = small.pose.to_world_vector(c.position);
            let f = c.q * big.field(small.pose.translation + arm);
            force += f;
            torque += arm.cross(f);
        }
        assert!((on_small.force - force).length() < 0.02 * force.length(), "{:?} vs {force:?}", on_small.force);
        assert!((on_small.torque - torque).length() < 0.02 * torque.length(), "{:?} vs {torque:?}", on_small.torque);
    }

    /// μ0·H from a fine cloud of surface charge: a brute-force field to check the
    /// analytic ones against, built independently of them.
    fn brute_force_h(shape: &Shape, j: DVec3, p: DVec3) -> DVec3 {
        surface_charges(shape, j, 0.01)
            .iter()
            .map(|c| {
                let r = p - c.position;
                c.q * r / (4.0 * PI * r.length().powi(3))
            })
            .sum()
    }

    #[test]
    fn donut_and_torus_fields_match_brute_force() {
        let donut = Shape::Ring { inner_radius: 0.5, outer_radius: 1.2, height: 0.6 };
        let torus = Shape::Torus { major_radius: 1.5, minor_radius: 0.5 };
        for j in [DVec3::Z * 1.3, DVec3::new(0.8, -0.3, 0.5)] {
            // Outside, in the hole, near and far.
            for (shape, p, tol) in [
                (donut, DVec3::new(0.0, 0.0, 0.0), 0.003),
                (donut, DVec3::new(0.2, 0.1, 0.5), 0.003),
                (donut, DVec3::new(1.6, 0.4, 0.2), 0.003),
                (donut, DVec3::new(-2.0, 3.0, 1.5), 0.003),
                (torus, DVec3::new(0.0, 0.0, 0.0), 0.01),
                (torus, DVec3::new(0.3, -0.4, 0.9), 0.01),
                (torus, DVec3::new(2.6, 0.5, 0.4), 0.02),
                (torus, DVec3::new(-3.0, 2.0, 2.5), 0.01),
            ] {
                assert!(shape.signed_distance(p) > 0.0);
                let exact = brute_force_h(&shape, j, p);
                let got = shape.b_field(p, j);
                assert!(
                    (got - exact).length() < tol * j.length().max(exact.length()),
                    "{shape:?} at {p:?}: {got:?} vs {exact:?}"
                );
            }
        }
    }

    #[test]
    fn arc_field_matches_brute_force() {
        let arc = Shape::Arc { inner_radius: 1.2, outer_radius: 1.8, height: 0.7, angle: 1.1 };
        let c = arc_centroid(1.2, 1.8, 1.1);
        for j in [DVec3::X * 1.3, DVec3::Z * 1.3, DVec3::new(0.5, 0.9, -0.4)] {
            for p in [
                // In the hollow of the curve, off each end, above, beside and far away.
                DVec3::new(-0.6, 0.0, 0.0),
                DVec3::new(-c, 0.0, 0.0),
                DVec3::new(0.2, 1.1, 0.1),
                DVec3::new(0.3, -1.0, -0.2),
                DVec3::new(0.1, 0.2, 0.7),
                DVec3::new(0.9, 0.3, 0.0),
                DVec3::new(2.5, -2.0, 1.5),
            ] {
                assert!(arc.signed_distance(p) > 0.15, "{p:?} should be clear of the magnet");
                let exact = brute_force_h(&arc, j, p);
                let got = arc.b_field(p, j);
                assert!((got - exact).length() < 0.003 * j.length().max(exact.length()), "J {j:?} at {p:?}: {got:?} vs {exact:?}");
            }
        }
    }

    #[test]
    fn same_assembly_pairs_are_skipped() {
        let m = [cube(DVec3::ZERO, DVec3::X * BR), cube(DVec3::X * 1.5, DVec3::X * BR)];
        let model = ForceModel::new(&m, &[7, 7], CM);
        assert_eq!(model.pair_count(), 0);
        assert_eq!(model.wrenches(&m)[0], Wrench::default());
    }
}
