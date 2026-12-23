//! Render meshes: magnets with per-vertex pole colouring (north red, south blue) that
//! follows the actual magnetization direction, and plain solids.

use crate::magnets::MagnetBody;
use bevy::asset::RenderAssetUsages;
use bevy::math::DVec3;
use bevy::prelude::*;
use bevy::render::mesh::{Indices, PrimitiveTopology};
use frolic_core::{arc_centroid, BodyShape, Shape};
use std::f32::consts::{PI, TAU};

const NORTH: Color = Color::srgb(0.86, 0.16, 0.13);
const SOUTH: Color = Color::srgb(0.14, 0.34, 0.86);
const NEUTRAL: Color = Color::srgb(0.62, 0.63, 0.66);
/// Grid density for colour resolution (subdivisions per length unit).
const DENSITY: f32 = 14.0;
/// Side of the sheet that stands in for the infinite ground.
const GROUND_EXTENT: f32 = 600.0;

#[derive(Default)]
struct Builder {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    indices: Vec<u32>,
}

impl Builder {
    fn into_mesh(self, colors: Vec<[f32; 4]>) -> Mesh {
        Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default())
            .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, self.positions)
            .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, self.normals)
            .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, colors)
            .with_inserted_indices(Indices::U32(self.indices))
    }

    /// Add a parametric grid patch; `f(u, v)` returns (position, normal) for u, v ∈ [0, 1].
    /// Triangles are wound so that ∂u × ∂v faces outward (or inward when `flip`).
    fn grid(&mut self, nu: usize, nv: usize, flip: bool, f: impl Fn(f32, f32) -> (Vec3, Vec3)) {
        let base = self.positions.len() as u32;
        for j in 0..=nv {
            for i in 0..=nu {
                let (p, n) = f(i as f32 / nu as f32, j as f32 / nv as f32);
                self.positions.push(p.to_array());
                self.normals.push(n.to_array());
            }
        }
        let row = nu as u32 + 1;
        for j in 0..nv as u32 {
            for i in 0..nu as u32 {
                let a = base + j * row + i;
                let (b, c, d) = (a + 1, a + row + 1, a + row);
                if flip {
                    self.indices.extend_from_slice(&[a, c, b, a, d, c]);
                } else {
                    self.indices.extend_from_slice(&[a, b, c, a, c, d]);
                }
            }
        }
    }
}

/// Surface of a primitive, tessellated at `density` subdivisions per length unit.
fn shape_geometry(shape: &Shape, density: f32) -> Builder {
    let subdivisions = |len: f32| ((len * density).ceil() as usize).clamp(2, 160);
    let mut b = Builder::default();
    match *shape {
        Shape::Cuboid { size } => {
            let size = size.as_vec3();
            let half = 0.5 * size;
            for axis in 0..3 {
                let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
                for sign in [1.0f32, -1.0] {
                    let mut normal = Vec3::ZERO;
                    normal[axis] = sign;
                    b.grid(subdivisions(size[u]), subdivisions(size[v]), sign < 0.0, |s, t| {
                        let mut p = Vec3::ZERO;
                        p[axis] = sign * half[axis];
                        p[u] = (s - 0.5) * size[u];
                        p[v] = (t - 0.5) * size[v];
                        (p, normal)
                    });
                }
            }
        }
        Shape::Cylinder { radius, height } => {
            let (r, h) = (radius as f32, height as f32);
            let segs = subdivisions(TAU * r).max(48);
            b.grid(segs, subdivisions(h), false, |s, t| {
                let (sn, cs) = (s * TAU).sin_cos();
                let n = Vec3::new(cs, sn, 0.0);
                (r * n + Vec3::Z * (t - 0.5) * h, n)
            });
            for sign in [1.0f32, -1.0] {
                b.grid(subdivisions(r), segs, sign < 0.0, |s, t| {
                    let (sn, cs) = (t * TAU).sin_cos();
                    (Vec3::new(s * r * cs, s * r * sn, sign * 0.5 * h), Vec3::Z * sign)
                });
            }
        }
        Shape::Sphere { radius } => {
            let r = radius as f32;
            let segs = subdivisions(TAU * r).max(48);
            b.grid(segs, (segs / 2).max(24), false, |s, t| {
                let theta = PI * (1.0 - t);
                let (st, ct) = theta.sin_cos();
                let (sp, cp) = (s * TAU).sin_cos();
                let n = Vec3::new(st * cp, st * sp, ct);
                (r * n, n)
            });
        }
        Shape::Ring { inner_radius, outer_radius, height } => {
            let (ri, ro, h) = (inner_radius as f32, outer_radius as f32, height as f32);
            let segs = subdivisions(TAU * ro).max(48);
            // Outer wall facing out, inner wall facing into the hole.
            for (r, flip) in [(ro, false), (ri, true)] {
                b.grid(segs, subdivisions(h), flip, |s, t| {
                    let (sn, cs) = (s * TAU).sin_cos();
                    let n = Vec3::new(cs, sn, 0.0);
                    (r * n + Vec3::Z * (t - 0.5) * h, if flip { -n } else { n })
                });
            }
            for sign in [1.0f32, -1.0] {
                b.grid(subdivisions(ro - ri), segs, sign < 0.0, |s, t| {
                    let (sn, cs) = (t * TAU).sin_cos();
                    let r = ri + s * (ro - ri);
                    (Vec3::new(r * cs, r * sn, sign * 0.5 * h), Vec3::Z * sign)
                });
            }
        }
        Shape::Arc { inner_radius, outer_radius, height, angle } => {
            let (ri, ro, h, a) = (inner_radius as f32, outer_radius as f32, height as f32, angle as f32);
            // The local origin is the centre of mass; the ring's axis is behind it.
            let shift = Vec3::new(-arc_centroid(inner_radius, outer_radius, angle) as f32, 0.0, 0.0);
            let segs = subdivisions(a * ro).max(16);
            // Outer wall facing out, inner wall facing the axis.
            for (r, flip) in [(ro, false), (ri, true)] {
                b.grid(segs, subdivisions(h), flip, |s, t| {
                    let (sn, cs) = ((s - 0.5) * a).sin_cos();
                    let n = Vec3::new(cs, sn, 0.0);
                    (r * n + Vec3::Z * (t - 0.5) * h + shift, if flip { -n } else { n })
                });
            }
            for sign in [1.0f32, -1.0] {
                b.grid(subdivisions(ro - ri), segs, sign < 0.0, |s, t| {
                    let (sn, cs) = ((t - 0.5) * a).sin_cos();
                    let r = ri + s * (ro - ri);
                    (Vec3::new(r * cs, r * sn, sign * 0.5 * h) + shift, Vec3::Z * sign)
                });
            }
            // The flat ends.
            for side in [1.0f32, -1.0] {
                let (sn, cs) = (side * 0.5 * a).sin_cos();
                let radial = Vec3::new(cs, sn, 0.0);
                let normal = side * Vec3::new(-sn, cs, 0.0);
                b.grid(subdivisions(ro - ri), subdivisions(h), side > 0.0, |s, t| {
                    ((ri + s * (ro - ri)) * radial + Vec3::Z * (t - 0.5) * h + shift, normal)
                });
            }
        }
        Shape::Torus { major_radius, minor_radius } => {
            let (big, a) = (major_radius as f32, minor_radius as f32);
            let around = subdivisions(TAU * (big + a)).max(64);
            let tube = subdivisions(TAU * a).max(24);
            b.grid(around, tube, false, |s, t| {
                let (su, cu) = (s * TAU).sin_cos();
                let (sv, cv) = (t * TAU).sin_cos();
                let n = Vec3::new(cv * cu, cv * su, sv);
                let rho = big + a * cv;
                (Vec3::new(rho * cu, rho * su, a * sv), n)
            });
        }
    }
    b
}

pub fn magnet_mesh(body: &MagnetBody) -> Mesh {
    let b = shape_geometry(&body.shape, DENSITY);
    let colors = pole_colors(body, &b.positions);
    b.into_mesh(colors)
}

/// A plain, single-colour mesh for a non-magnetic solid. The ground is drawn as a large
/// flat sheet.
pub fn solid_mesh(shape: &BodyShape, color: Color) -> Mesh {
    let b = match shape {
        BodyShape::Solid(shape) => shape_geometry(shape, 2.0),
        BodyShape::Ground => {
            let mut b = Builder::default();
            // ∂u × ∂v must face up (+Y): u along z, v along x.
            b.grid(1, 1, false, |s, t| (Vec3::new((t - 0.5) * GROUND_EXTENT, 0.0, (s - 0.5) * GROUND_EXTENT), Vec3::Y));
            b
        }
    };
    let colors = vec![color.to_linear().to_f32_array(); b.positions.len()];
    b.into_mesh(colors)
}

/// Colour each vertex by which side of the neutral plane (⊥ magnetization) it is on.
fn pole_colors(body: &MagnetBody, positions: &[[f32; 3]]) -> Vec<[f32; 4]> {
    let dir = body.direction.normalize_or_zero();
    let lin = |c: Color| c.to_linear();
    if dir == DVec3::ZERO || body.remanence == 0.0 {
        return vec![lin(NEUTRAL).to_f32_array(); positions.len()];
    }
    let extent = body.shape.support(dir).max(1e-6) as f32;
    let dir = dir.as_vec3();
    let (north, south, neutral) = (lin(NORTH), lin(SOUTH), lin(NEUTRAL));
    positions
        .iter()
        .map(|p| {
            let t = Vec3::from(*p).dot(dir) / extent; // -1 (south face) .. 1 (north face)
            let band = 0.06;
            let c = if t > band {
                north
            } else if t < -band {
                south
            } else {
                // Thin neutral band at the magnetic "equator".
                let k = t / band;
                if k >= 0.0 { neutral.mix(&north, k * k) } else { neutral.mix(&south, k * k) }
            };
            c.to_f32_array()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meshes_lie_on_the_surface_and_face_outward() {
        for shape in [
            Shape::Cuboid { size: DVec3::new(2.0, 1.0, 0.5) },
            Shape::Cylinder { radius: 0.7, height: 1.3 },
            Shape::Sphere { radius: 1.1 },
            Shape::Ring { inner_radius: 0.4, outer_radius: 1.2, height: 0.5 },
            Shape::Torus { major_radius: 1.5, minor_radius: 0.4 },
            Shape::Arc { inner_radius: 1.5, outer_radius: 2.3, height: 0.8, angle: 1.9 },
            Shape::Arc { inner_radius: 0.3, outer_radius: 1.0, height: 0.5, angle: 5.5 },
        ] {
            let b = shape_geometry(&shape, 6.0);
            let tol = 1e-4 * shape.bounding_radius();
            for p in &b.positions {
                let d = shape.signed_distance(Vec3::from(*p).as_dvec3());
                assert!(d.abs() < tol, "{shape:?}: vertex {p:?} is {d} off the surface");
            }
            for tri in b.indices.chunks(3) {
                let [p0, p1, p2] = [0, 1, 2].map(|k| Vec3::from(b.positions[tri[k] as usize]));
                let face = (p1 - p0).cross(p2 - p0);
                let edge2 = (p1 - p0).length_squared().max((p2 - p0).length_squared());
                if face.length() < 1e-3 * edge2 {
                    continue; // a sliver where a grid row closes up, at a pole or a cap's centre
                }
                let smooth: Vec3 = (0..3).map(|k| Vec3::from(b.normals[tri[k] as usize])).sum();
                assert!(face.dot(smooth) > 0.0, "{shape:?}: triangle at {p0:?} is wound inside out");
            }
        }
    }
}
