//! The `.frolic.json` scene format and compact share codes.
//!
//! A scene file is plain, human-editable JSON:
//!
//! ```json
//! {
//!   "format": "frolic-scene",
//!   "version": 1,
//!   "name": "Two bars, attracting",
//!   "magnets": [
//!     {
//!       "name": "Bar 1",
//!       "shape": { "type": "block", "size": [4.0, 1.0, 1.0] },
//!       "position": [-3.0, 0.0, 0.0],
//!       "rotation": { "yaw_deg": 0.0, "pitch_deg": 0.0, "roll_deg": 0.0 },
//!       "remanence_tesla": 1.3,
//!       "magnetization": [1.0, 0.0, 0.0]
//!     }
//!   ]
//! }
//! ```
//!
//! Lengths are in cm, rotations are intrinsic yaw (about Y), pitch (X), roll (Z) in
//! degrees, and `magnetization` is the north-pole direction in the magnet's own frame.
//! Unknown fields are ignored, so newer files degrade gracefully; `version` is bumped
//! only for changes that older versions could not read correctly.
//!
//! Scenes that move add three optional parts, described in the README: `solids`
//! (non-magnetic objects), `joints` (pivots) and `gravity`, plus a `physics` block on any
//! body whose density, friction, glue or immovability differs from the default. Bodies
//! that something refers to carry an `id`. Files without these parts load exactly as
//! before, and older versions of Frolic simply ignore them.
//!
//! A share code is the same JSON, deflate-compressed and base64url-encoded behind a
//! `FROLIC1:` prefix, so a scene fits in a chat message.

use crate::bodies::{Joint, JointDrive, Material, Physical, SolidBody};
use crate::magnets::{euler_yxz, MagnetBody};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use bevy::math::DVec3;
use bevy::prelude::*;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use frolic_core::{BodyShape, JointKind, Shape};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::{Read, Write};

pub const FORMAT: &str = "frolic-scene";
pub const VERSION: u32 = 1;
pub const SHARE_PREFIX: &str = "FROLIC1:";
pub const FILE_SUFFIX: &str = ".frolic.json";
const MAX_MAGNETS: usize = 2000;
const MAX_SOLIDS: usize = 500;
const MAX_JOINTS: usize = 500;
const MAX_DECOMPRESSED: u64 = 8 * 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SceneFile {
    pub format: String,
    pub version: u32,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<CameraDef>,
    #[serde(default)]
    pub magnets: Vec<MagnetDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub solids: Vec<SolidDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub joints: Vec<JointDef>,
    /// Whether gravity acts while the simulation runs.
    #[serde(default, skip_serializing_if = "is_false")]
    pub gravity: bool,
    /// Turns off pivot friction and air drag, for idealized experiments.
    #[serde(default, skip_serializing_if = "is_false")]
    pub frictionless: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero(x: &f64) -> bool {
    *x == 0.0
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct CameraDef {
    pub focus: [f32; 3],
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub distance: f32,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct MagnetDef {
    /// Present only when something else in the file refers to this magnet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u32>,
    pub name: String,
    pub shape: ShapeDef,
    pub position: [f32; 3],
    #[serde(default)]
    pub rotation: RotationDef,
    pub remanence_tesla: f64,
    pub magnetization: [f64; 3],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physics: Option<PhysicsDef>,
    /// Name of the editing group this belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

/// Physical properties that differ from the default for the body's kind or material.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
pub struct PhysicsDef {
    /// g/cm³.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub density: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub friction: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restitution: Option<f64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub immovable: bool,
    /// `id` of the body this one is glued to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glued_to: Option<u32>,
}

/// A non-magnetic object.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SolidDef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u32>,
    pub name: String,
    pub shape: SolidShapeDef,
    pub material: String,
    pub position: [f32; 3],
    #[serde(default)]
    pub rotation: RotationDef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physics: Option<PhysicsDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum SolidShapeDef {
    Block { size: [f64; 3] },
    Cylinder { radius: f64, height: f64 },
    Sphere { radius: f64 },
    Ring { inner_radius: f64, outer_radius: f64, height: f64 },
    Torus { major_radius: f64, minor_radius: f64 },
    Arc { inner_radius: f64, outer_radius: f64, height: f64, angle_deg: f64 },
    /// An infinite flat ground through `position`; the solid side is local −Y.
    Ground,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum JointKindDef {
    Hinge,
    Slider,
}

impl SolidShapeDef {
    fn from_shape_def(def: ShapeDef) -> Self {
        match def {
            ShapeDef::Block { size } => Self::Block { size },
            ShapeDef::Cylinder { radius, height } => Self::Cylinder { radius, height },
            ShapeDef::Sphere { radius } => Self::Sphere { radius },
            ShapeDef::Ring { inner_radius, outer_radius, height } => Self::Ring { inner_radius, outer_radius, height },
            ShapeDef::Torus { major_radius, minor_radius } => Self::Torus { major_radius, minor_radius },
            ShapeDef::Arc { inner_radius, outer_radius, height, angle_deg } => {
                Self::Arc { inner_radius, outer_radius, height, angle_deg }
            }
        }
    }

    /// The same shape as a magnet shape; `None` for the ground.
    fn to_shape_def(self) -> Option<ShapeDef> {
        Some(match self {
            Self::Block { size } => ShapeDef::Block { size },
            Self::Cylinder { radius, height } => ShapeDef::Cylinder { radius, height },
            Self::Sphere { radius } => ShapeDef::Sphere { radius },
            Self::Ring { inner_radius, outer_radius, height } => ShapeDef::Ring { inner_radius, outer_radius, height },
            Self::Torus { major_radius, minor_radius } => ShapeDef::Torus { major_radius, minor_radius },
            Self::Arc { inner_radius, outer_radius, height, angle_deg } => {
                ShapeDef::Arc { inner_radius, outer_radius, height, angle_deg }
            }
            Self::Ground => return None,
        })
    }
}

/// A pivot at `position`. Its axis is the local Y axis after `rotation`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct JointDef {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: JointKindDef,
    pub position: [f32; 3],
    #[serde(default)]
    pub rotation: RotationDef,
    /// `id` of the body that turns or slides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<u32>,
    /// `id` of the body the pivot is mounted on; absent means the fixed world.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<u32>,
    /// Viscous friction: N·m·s/rad (hinge) or N·s/m (slider).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub damping: f64,
    /// Dry friction: N·m (hinge) or N (slider).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub friction: f64,
    /// Travel limits from the starting position: degrees (hinge) or cm (slider).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drive: Option<DriveDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

/// A motor: rpm and N·m for a hinge, cm/s and N for a slider.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct DriveDef {
    pub speed: f64,
    pub max_effort: f64,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ShapeDef {
    Block { size: [f64; 3] },
    Cylinder { radius: f64, height: f64 },
    Sphere { radius: f64 },
    /// A ring magnet: axis along local Z, like a cylinder.
    Ring { inner_radius: f64, outer_radius: f64, height: f64 },
    /// A tube of `minor_radius` round a circle of `major_radius` in the local XY plane.
    Torus { major_radius: f64, minor_radius: f64 },
    /// An arc segment: the slice of a ring (axis along local Z) spanning `angle_deg`,
    /// symmetric about local +X, positioned by its centre of mass.
    Arc { inner_radius: f64, outer_radius: f64, height: f64, angle_deg: f64 },
}

impl ShapeDef {
    pub fn from_shape(shape: &Shape) -> Self {
        match *shape {
            Shape::Cuboid { size } => Self::Block { size: size.to_array().map(|x| round(x, 4)) },
            Shape::Cylinder { radius, height } => Self::Cylinder { radius: round(radius, 4), height: round(height, 4) },
            Shape::Sphere { radius } => Self::Sphere { radius: round(radius, 4) },
            Shape::Ring { inner_radius, outer_radius, height } => Self::Ring {
                inner_radius: round(inner_radius, 4),
                outer_radius: round(outer_radius, 4),
                height: round(height, 4),
            },
            Shape::Torus { major_radius, minor_radius } => {
                Self::Torus { major_radius: round(major_radius, 4), minor_radius: round(minor_radius, 4) }
            }
            Shape::Arc { inner_radius, outer_radius, height, angle } => Self::Arc {
                inner_radius: round(inner_radius, 4),
                outer_radius: round(outer_radius, 4),
                height: round(height, 4),
                angle_deg: round(angle.to_degrees(), 4),
            },
        }
    }

    pub fn to_shape(self) -> Shape {
        match self {
            Self::Block { size } => Shape::Cuboid { size: DVec3::from_array(size) },
            Self::Cylinder { radius, height } => Shape::Cylinder { radius, height },
            Self::Sphere { radius } => Shape::Sphere { radius },
            Self::Ring { inner_radius, outer_radius, height } => Shape::Ring { inner_radius, outer_radius, height },
            Self::Torus { major_radius, minor_radius } => Shape::Torus { major_radius, minor_radius },
            Self::Arc { inner_radius, outer_radius, height, angle_deg } => {
                Shape::Arc { inner_radius, outer_radius, height, angle: angle_deg.to_radians() }
            }
        }
    }

    /// Every size is in range, and holes are smaller than what surrounds them.
    fn is_valid(&self) -> bool {
        let ok = |x: f64| x.is_finite() && x > 0.0 && x <= 1000.0;
        match *self {
            Self::Block { size } => size.iter().all(|&x| ok(x)),
            Self::Cylinder { radius, height } => ok(radius) && ok(height),
            Self::Sphere { radius } => ok(radius),
            Self::Ring { inner_radius, outer_radius, height } => {
                ok(inner_radius) && ok(outer_radius) && ok(height) && inner_radius < outer_radius
            }
            Self::Torus { major_radius, minor_radius } => ok(major_radius) && ok(minor_radius) && minor_radius < major_radius,
            Self::Arc { inner_radius, outer_radius, height, angle_deg } => {
                ok(inner_radius)
                    && ok(outer_radius)
                    && ok(height)
                    && inner_radius < outer_radius
                    && angle_deg.is_finite()
                    && angle_deg > 0.0
                    && angle_deg < 360.0
            }
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
pub struct RotationDef {
    #[serde(default)]
    pub yaw_deg: f32,
    #[serde(default)]
    pub pitch_deg: f32,
    #[serde(default)]
    pub roll_deg: f32,
}

#[derive(Debug)]
pub enum SceneError {
    Json(serde_json::Error),
    NotAScene,
    UnsupportedVersion(u32),
    Invalid(String),
    BadShareCode,
    Io(std::io::Error),
}

impl fmt::Display for SceneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(e) => write!(f, "not valid scene JSON ({e})"),
            Self::NotAScene => write!(f, "this isn't a Frolic scene"),
            Self::UnsupportedVersion(v) => {
                write!(f, "scene format version {v} is newer than this Frolic understands (v{VERSION}); please update")
            }
            Self::Invalid(m) => write!(f, "invalid scene: {m}"),
            Self::BadShareCode => write!(f, "that share code is incomplete or corrupted"),
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for SceneError {}

impl SceneFile {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            format: FORMAT.into(),
            version: VERSION,
            name: name.into(),
            description: String::new(),
            camera: None,
            magnets: Vec::new(),
            solids: Vec::new(),
            joints: Vec::new(),
            gravity: false,
            frictionless: false,
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("scene serialization cannot fail") + "\n"
    }

    pub fn from_json(text: &str) -> Result<Self, SceneError> {
        // Check identity first, so a random JSON file gives a helpful error.
        let value: serde_json::Value = serde_json::from_str(text).map_err(SceneError::Json)?;
        if value.get("format").and_then(|f| f.as_str()) != Some(FORMAT) {
            return Err(SceneError::NotAScene);
        }
        if let Some(v) = value.get("version").and_then(|v| v.as_u64()) {
            if v > VERSION as u64 {
                return Err(SceneError::UnsupportedVersion(v as u32));
            }
        }
        let scene: SceneFile = serde_json::from_value(value).map_err(SceneError::Json)?;
        scene.validate()?;
        Ok(scene)
    }

    pub fn to_share_code(&self) -> String {
        let json = serde_json::to_vec(self).expect("scene serialization cannot fail");
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::best());
        enc.write_all(&json).expect("in-memory write");
        let bytes = enc.finish().expect("in-memory write");
        format!("{SHARE_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes))
    }

    pub fn from_share_code(code: &str) -> Result<Self, SceneError> {
        // Codes pasted from chat may be wrapped across lines.
        let compact: String = code.chars().filter(|c| !c.is_whitespace()).collect();
        let body = compact.strip_prefix(SHARE_PREFIX).ok_or(SceneError::BadShareCode)?;
        let bytes = URL_SAFE_NO_PAD.decode(body).map_err(|_| SceneError::BadShareCode)?;
        let mut json = String::new();
        DeflateDecoder::new(bytes.as_slice())
            .take(MAX_DECOMPRESSED)
            .read_to_string(&mut json)
            .map_err(|_| SceneError::BadShareCode)?;
        Self::from_json(&json)
    }

    /// Accepts either a share code or raw scene JSON.
    pub fn parse_any(text: &str) -> Result<Self, SceneError> {
        let t = text.trim();
        if t.starts_with('{') {
            Self::from_json(t)
        } else if t.contains(SHARE_PREFIX) {
            Self::from_share_code(&t[t.find(SHARE_PREFIX).unwrap_or(0)..])
        } else {
            Err(SceneError::BadShareCode)
        }
    }

    pub fn read(path: &std::path::Path) -> Result<Self, SceneError> {
        let text = std::fs::read_to_string(path).map_err(SceneError::Io)?;
        Self::from_json(&text)
    }

    fn validate(&self) -> Result<(), SceneError> {
        let bad = |m: String| Err(SceneError::Invalid(m));
        if self.magnets.len() > MAX_MAGNETS {
            return bad(format!("too many magnets ({} > {MAX_MAGNETS})", self.magnets.len()));
        }
        if self.solids.len() > MAX_SOLIDS || self.joints.len() > MAX_JOINTS {
            return bad("too many objects or pivots".into());
        }
        let finite = |xs: &[f64]| xs.iter().all(|x| x.is_finite());
        let placed = |position: &[f32; 3], r: &RotationDef| {
            let pos: Vec<f64> = position.iter().map(|&x| x as f64).collect();
            finite(&pos) && finite(&[r.yaw_deg as f64, r.pitch_deg as f64, r.roll_deg as f64]) && pos.iter().all(|x| x.abs() <= 1e5)
        };
        let ids: std::collections::HashSet<u32> =
            self.magnets.iter().filter_map(|m| m.id).chain(self.solids.iter().filter_map(|s| s.id)).collect();
        let physics_ok = |p: &Option<PhysicsDef>| {
            p.as_ref().is_none_or(|p| {
                p.density.is_none_or(|d| d.is_finite() && d > 0.0 && d <= 100.0)
                    && p.friction.is_none_or(|f| f.is_finite() && (0.0..=10.0).contains(&f))
                    && p.restitution.is_none_or(|r| r.is_finite() && (0.0..=1.0).contains(&r))
                    && p.glued_to.is_none_or(|id| ids.contains(&id))
            })
        };
        for (i, m) in self.magnets.iter().enumerate() {
            let who = if m.name.is_empty() { format!("magnet #{}", i + 1) } else { format!("\"{}\"", m.name) };
            let dims_ok = m.shape.is_valid();
            if !dims_ok {
                return bad(format!("{who} has a size that isn't between 0 and 1000 cm"));
            }
            let pos: Vec<f64> = m.position.iter().map(|&x| x as f64).collect();
            let rot = [m.rotation.yaw_deg as f64, m.rotation.pitch_deg as f64, m.rotation.roll_deg as f64];
            if !finite(&pos) || !finite(&rot) || pos.iter().any(|x| x.abs() > 1e5) {
                return bad(format!("{who} has an invalid position or rotation"));
            }
            if !finite(&m.magnetization) || !m.remanence_tesla.is_finite() || !(0.0..=10.0).contains(&m.remanence_tesla) {
                return bad(format!("{who} has an invalid magnetization"));
            }
            if !physics_ok(&m.physics) {
                return bad(format!("{who} has invalid physical properties"));
            }
        }
        for (i, o) in self.solids.iter().enumerate() {
            let who = if o.name.is_empty() { format!("object #{}", i + 1) } else { format!("\"{}\"", o.name) };
            let dims_ok = match o.shape.to_shape_def() {
                Some(def) => def.is_valid(),
                None => true, // the ground has no size
            };
            if !dims_ok {
                return bad(format!("{who} has a size that isn't between 0 and 1000 cm"));
            }
            if Material::from_key(&o.material).is_none() {
                return bad(format!("{who} is made of \"{}\", which this version of Frolic doesn't know", o.material));
            }
            if !placed(&o.position, &o.rotation) {
                return bad(format!("{who} has an invalid position or rotation"));
            }
            if !physics_ok(&o.physics) {
                return bad(format!("{who} has invalid physical properties"));
            }
        }
        for (i, j) in self.joints.iter().enumerate() {
            let who = if j.name.is_empty() { format!("pivot #{}", i + 1) } else { format!("\"{}\"", j.name) };
            if !placed(&j.position, &j.rotation) {
                return bad(format!("{who} has an invalid position or rotation"));
            }
            if [j.body, j.base].into_iter().flatten().any(|id| !ids.contains(&id)) {
                return bad(format!("{who} refers to a body that isn't in the scene"));
            }
            let numbers_ok = j.damping.is_finite()
                && j.damping >= 0.0
                && j.friction.is_finite()
                && j.friction >= 0.0
                && j.limits.is_none_or(|l| finite(&l))
                && j.drive.is_none_or(|d| d.speed.is_finite() && d.max_effort.is_finite() && d.max_effort >= 0.0);
            if !numbers_ok {
                return bad(format!("{who} has invalid settings"));
            }
        }
        if let Some(c) = self.camera {
            let all = [c.focus[0], c.focus[1], c.focus[2], c.yaw_deg, c.pitch_deg, c.distance];
            if !all.iter().all(|x| x.is_finite()) || c.distance <= 0.0 {
                return bad("invalid camera".into());
            }
        }
        Ok(())
    }
}

/// Round for tidy, diff-friendly files (drags produce values like 2.0000002).
fn round(x: f64, places: i32) -> f64 {
    let k = 10f64.powi(places);
    let r = (x * k).round() / k;
    if r == 0.0 { 0.0 } else { r } // no "-0.0"
}

fn round32(x: f32, places: i32) -> f32 {
    round(x as f64, places) as f32
}

impl MagnetDef {
    pub fn from_ecs(body: &MagnetBody, t: &Transform) -> Self {
        let shape = ShapeDef::from_shape(&body.shape);
        Self {
            id: None,
            name: body.name.clone(),
            shape,
            position: position_def(t),
            rotation: RotationDef::from_quat(t.rotation),
            remanence_tesla: round(body.remanence, 4),
            magnetization: body.direction.to_array().map(|x| round(x, 5)),
            physics: None,
            group: None,
        }
    }

    pub fn to_ecs(&self) -> (MagnetBody, Transform) {
        let shape = self.shape.to_shape();
        let body = MagnetBody {
            name: self.name.clone(),
            shape,
            remanence: self.remanence_tesla,
            direction: DVec3::from_array(self.magnetization),
        };
        (body, transform_of(&self.position, &self.rotation))
    }
}

impl RotationDef {
    pub fn from_quat(q: Quat) -> Self {
        let (yaw, pitch, roll) = euler_yxz(q);
        Self {
            yaw_deg: round32(yaw.to_degrees(), 3),
            pitch_deg: round32(pitch.to_degrees(), 3),
            roll_deg: round32(roll.to_degrees(), 3),
        }
    }

    pub fn to_quat(self) -> Quat {
        Quat::from_euler(EulerRot::YXZ, self.yaw_deg.to_radians(), self.pitch_deg.to_radians(), self.roll_deg.to_radians())
    }
}

fn position_def(t: &Transform) -> [f32; 3] {
    t.translation.to_array().map(|x| round32(x, 4))
}

fn transform_of(position: &[f32; 3], rotation: &RotationDef) -> Transform {
    Transform::from_translation(Vec3::from_array(*position)).with_rotation(rotation.to_quat())
}

impl PhysicsDef {
    /// The differences between `p` and `default`, or `None` when there are none.
    /// `glued_to` is the file id of the glue target, already resolved by the caller.
    pub fn from_ecs(p: &Physical, default: &Physical, glued_to: Option<u32>) -> Option<Self> {
        let differs = |a: f64, b: f64| (round(a, 4) != round(b, 4)).then(|| round(a, 4));
        let def = Self {
            density: differs(p.density, default.density),
            friction: differs(p.friction, default.friction),
            restitution: differs(p.restitution, default.restitution),
            immovable: p.immovable,
            glued_to,
        };
        (def != Self::default()).then_some(def)
    }

    /// `default` with this block's overrides applied. The glue target is resolved by
    /// the caller, once every body has been spawned.
    pub fn apply(def: &Option<Self>, default: Physical) -> Physical {
        let Some(d) = def else { return default };
        Physical {
            density: d.density.unwrap_or(default.density),
            friction: d.friction.unwrap_or(default.friction),
            restitution: d.restitution.unwrap_or(default.restitution),
            immovable: d.immovable,
            glued_to: None,
        }
    }
}

impl SolidDef {
    pub fn from_ecs(body: &SolidBody, t: &Transform) -> Self {
        let shape = match body.shape {
            BodyShape::Solid(shape) => SolidShapeDef::from_shape_def(ShapeDef::from_shape(&shape)),
            BodyShape::Ground => SolidShapeDef::Ground,
        };
        Self {
            id: None,
            name: body.name.clone(),
            shape,
            material: body.material.key().into(),
            position: position_def(t),
            rotation: RotationDef::from_quat(t.rotation),
            physics: None,
            group: None,
        }
    }

    pub fn to_ecs(&self) -> (SolidBody, Transform) {
        let shape = match self.shape.to_shape_def() {
            Some(def) => BodyShape::Solid(def.to_shape()),
            None => BodyShape::Ground,
        };
        // Validation has already rejected unknown materials.
        let material = Material::from_key(&self.material).unwrap_or(Material::Wood);
        (SolidBody { name: self.name.clone(), shape, material }, transform_of(&self.position, &self.rotation))
    }
}

impl JointDef {
    /// `body` and `base` are file ids, resolved by the caller.
    pub fn from_ecs(joint: &Joint, t: &Transform, body: Option<u32>, base: Option<u32>) -> Self {
        Self {
            name: joint.name.clone(),
            kind: match joint.kind {
                JointKind::Hinge => JointKindDef::Hinge,
                JointKind::Slider => JointKindDef::Slider,
            },
            position: position_def(t),
            rotation: RotationDef::from_quat(t.rotation),
            body,
            base,
            damping: joint.damping,
            friction: joint.dry_friction,
            limits: joint.limits.map(|l| l.map(|x| round(x, 3))),
            drive: joint.drive.map(|d| DriveDef { speed: round(d.speed, 3), max_effort: d.max_effort }),
            group: None,
        }
    }

    /// The joint with its links left empty, for the caller to resolve.
    pub fn to_ecs(&self) -> (Joint, Transform) {
        let joint = Joint {
            name: self.name.clone(),
            kind: match self.kind {
                JointKindDef::Hinge => JointKind::Hinge,
                JointKindDef::Slider => JointKind::Slider,
            },
            body: None,
            base: None,
            damping: self.damping,
            dry_friction: self.friction,
            limits: self.limits,
            drive: self.drive.map(|d| JointDrive { speed: d.speed, max_effort: d.max_effort }),
        };
        (joint, transform_of(&self.position, &self.rotation))
    }
}

/// File-name-safe version of a scene name ("Two bars!" -> "two-bars").
pub fn slug(name: &str) -> String {
    let s: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let s = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    if s.is_empty() { "scene".into() } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> SceneFile {
        let mut s = SceneFile::new("Test scene");
        s.description = "two magnets".into();
        s.camera = Some(CameraDef { focus: [0.0, 1.0, 0.0], yaw_deg: 30.0, pitch_deg: 20.0, distance: 15.0 });
        s.magnets.push(MagnetDef {
            id: None,
            physics: None,
            group: None,
            name: "Bar 1".into(),
            shape: ShapeDef::Block { size: [4.0, 1.0, 1.0] },
            position: [-3.0, 0.0, 0.5],
            rotation: RotationDef { yaw_deg: 45.0, pitch_deg: -90.0, roll_deg: 0.0 },
            remanence_tesla: 1.3,
            magnetization: [1.0, 0.0, 0.0],
        });
        s.magnets.push(MagnetDef {
            id: None,
            physics: None,
            group: Some("Pair".into()),
            name: "Disc 1".into(),
            shape: ShapeDef::Cylinder { radius: 1.2, height: 0.4 },
            position: [2.0, 0.0, 0.0],
            rotation: RotationDef::default(),
            remanence_tesla: 0.4,
            magnetization: [0.0, 0.6, 0.8],
        });
        s
    }

    #[test]
    fn json_round_trip() {
        let s = sample();
        assert_eq!(SceneFile::from_json(&s.to_json()).unwrap(), s);
    }

    #[test]
    fn share_code_round_trip_and_is_compact() {
        let s = sample();
        let code = s.to_share_code();
        assert!(code.starts_with(SHARE_PREFIX));
        assert!(code.len() < s.to_json().len(), "{} vs {}", code.len(), s.to_json().len());
        // Survives being wrapped / padded when pasted from chat.
        let wrapped: String = code.chars().enumerate().flat_map(|(i, c)| if i % 40 == 39 { vec![c, '\n'] } else { vec![c] }).collect();
        assert_eq!(SceneFile::parse_any(&format!("  here you go: {wrapped}  ")).unwrap(), s);
    }

    #[test]
    fn ecs_round_trip_preserves_pose() {
        for m in sample().magnets {
            let (body, t) = m.to_ecs();
            let back = MagnetDef::from_ecs(&body, &t);
            assert_eq!(back.position, m.position);
            let (b, _) = back.to_ecs();
            assert_eq!(b, body);
            let q2 = back.to_ecs().1.rotation;
            assert!(crate::magnets::same_rotation(q2, t.rotation), "{m:?}");
        }
    }

    #[test]
    fn minimal_hand_written_file_loads() {
        let text = r#"{ "format": "frolic-scene", "version": 1, "magnets": [
            { "name": "m", "shape": { "type": "sphere", "radius": 1 }, "position": [0,0,0],
              "remanence_tesla": 1.2, "magnetization": [0,0,1], "some_future_field": true } ] }"#;
        let s = SceneFile::from_json(text).unwrap();
        assert_eq!(s.magnets.len(), 1);
        assert_eq!(s.magnets[0].rotation, RotationDef::default());
    }

    #[test]
    fn rejects_bad_input() {
        assert!(matches!(SceneFile::from_json(r#"{"hello": 1}"#), Err(SceneError::NotAScene)));
        assert!(matches!(
            SceneFile::from_json(r#"{"format": "frolic-scene", "version": 99}"#),
            Err(SceneError::UnsupportedVersion(99))
        ));
        let mut s = sample();
        s.magnets[0].shape = ShapeDef::Sphere { radius: -1.0 };
        assert!(matches!(SceneFile::from_json(&s.to_json()), Err(SceneError::Invalid(_))));
        assert!(SceneFile::parse_any("FROLIC1:not-real-data").is_err());
        assert!(SceneFile::parse_any("hello").is_err());
    }

    fn moving_sample() -> SceneFile {
        let mut s = sample();
        s.gravity = true;
        s.frictionless = true;
        s.magnets[0].id = Some(1);
        s.magnets[1].physics = Some(PhysicsDef { glued_to: Some(3), ..Default::default() });
        s.solids.push(SolidDef {
            id: Some(3),
            name: "Disc".into(),
            shape: SolidShapeDef::Cylinder { radius: 4.0, height: 0.5 },
            material: "wood".into(),
            position: [0.0, -0.5, 0.0],
            rotation: RotationDef { pitch_deg: -90.0, ..Default::default() },
            physics: Some(PhysicsDef { density: Some(0.5), ..Default::default() }),
            group: Some("Rotor".into()),
        });
        s.solids.push(SolidDef {
            id: None,
            name: "Ground".into(),
            shape: SolidShapeDef::Ground,
            material: "rubber".into(),
            position: [0.0, -3.0, 0.0],
            rotation: RotationDef::default(),
            physics: None,
            group: None,
        });
        s.joints.push(JointDef {
            name: "Bearing".into(),
            kind: JointKindDef::Hinge,
            position: [0.0, -0.5, 0.0],
            rotation: RotationDef::default(),
            body: Some(3),
            base: None,
            damping: 2e-6,
            friction: 2e-5,
            limits: None,
            drive: Some(DriveDef { speed: 60.0, max_effort: 0.01 }),
            group: Some("Rotor".into()),
        });
        s.joints.push(JointDef {
            name: "Rail".into(),
            kind: JointKindDef::Slider,
            position: [1.0, 0.0, 0.0],
            rotation: RotationDef { roll_deg: 90.0, ..Default::default() },
            body: Some(1),
            base: Some(3),
            damping: 0.0,
            friction: 0.0,
            limits: Some([-2.0, 2.0]),
            drive: None,
            group: None,
        });
        s
    }

    #[test]
    fn moving_scene_round_trips() {
        let s = moving_sample();
        assert_eq!(SceneFile::from_json(&s.to_json()).unwrap(), s);
        assert_eq!(SceneFile::parse_any(&s.to_share_code()).unwrap(), s);
    }

    #[test]
    fn static_scenes_keep_their_old_shape() {
        // Nothing from the motion layer or grouping leaks into a plain scene's file.
        let mut plain = sample();
        plain.magnets[1].group = None;
        let json = plain.to_json();
        for key in ["solids", "joints", "gravity", "frictionless", "physics", "\"id\"", "group"] {
            assert!(!json.contains(key), "unexpected {key} in {json}");
        }
    }

    #[test]
    fn donut_and_torus_round_trip_and_holes_are_checked() {
        let mut s = sample();
        s.magnets[0].shape = ShapeDef::Ring { inner_radius: 0.6, outer_radius: 1.5, height: 0.5 };
        s.magnets[1].shape = ShapeDef::Torus { major_radius: 1.4, minor_radius: 0.45 };
        assert_eq!(SceneFile::from_json(&s.to_json()).unwrap(), s);
        for m in &s.magnets {
            assert_eq!(MagnetDef::from_ecs(&m.to_ecs().0, &m.to_ecs().1).shape, m.shape);
        }
        s.magnets[0].shape = ShapeDef::Ring { inner_radius: 1.6, outer_radius: 1.5, height: 0.5 };
        assert!(matches!(SceneFile::from_json(&s.to_json()), Err(SceneError::Invalid(_))));
        s.magnets[0].shape = ShapeDef::Torus { major_radius: 1.0, minor_radius: 1.2 };
        assert!(matches!(SceneFile::from_json(&s.to_json()), Err(SceneError::Invalid(_))));
    }

    #[test]
    fn arcs_round_trip_and_their_angle_is_checked() {
        let mut s = sample();
        s.magnets[0].shape = ShapeDef::Arc { inner_radius: 1.4, outer_radius: 2.0, height: 1.0, angle_deg: 60.0 };
        assert_eq!(SceneFile::from_json(&s.to_json()).unwrap(), s);
        let (body, _) = s.magnets[0].to_ecs();
        assert!(matches!(body.shape, Shape::Arc { angle, .. } if (angle - std::f64::consts::FRAC_PI_3).abs() < 1e-12));
        assert_eq!(MagnetDef::from_ecs(&body, &s.magnets[0].to_ecs().1).shape, s.magnets[0].shape);
        for angle_deg in [0.0, 360.0, -10.0, f64::NAN] {
            s.magnets[0].shape = ShapeDef::Arc { inner_radius: 1.4, outer_radius: 2.0, height: 1.0, angle_deg };
            assert!(matches!(SceneFile::from_json(&s.to_json()), Err(SceneError::Invalid(_) | SceneError::Json(_))), "{angle_deg}");
        }
        s.magnets[0].shape = ShapeDef::Arc { inner_radius: 2.0, outer_radius: 1.4, height: 1.0, angle_deg: 60.0 };
        assert!(matches!(SceneFile::from_json(&s.to_json()), Err(SceneError::Invalid(_))));
    }

    #[test]
    fn rejects_broken_links_and_unknown_materials() {
        let mut s = moving_sample();
        s.joints[0].body = Some(42);
        assert!(matches!(SceneFile::from_json(&s.to_json()), Err(SceneError::Invalid(_))));
        let mut s = moving_sample();
        s.magnets[1].physics = Some(PhysicsDef { glued_to: Some(42), ..Default::default() });
        assert!(matches!(SceneFile::from_json(&s.to_json()), Err(SceneError::Invalid(_))));
        let mut s = moving_sample();
        s.solids[0].material = "mu-metal".into();
        assert!(matches!(SceneFile::from_json(&s.to_json()), Err(SceneError::Invalid(_))));
    }

    #[test]
    fn physics_block_records_only_the_differences() {
        let default = Physical::MAGNET;
        assert_eq!(PhysicsDef::from_ecs(&default, &default, None), None);
        let heavy = Physical { density: 9.0, immovable: true, ..default.clone() };
        let def = PhysicsDef::from_ecs(&heavy, &default, Some(7)).unwrap();
        assert_eq!(def, PhysicsDef { density: Some(9.0), immovable: true, glued_to: Some(7), ..Default::default() });
        let back = PhysicsDef::apply(&Some(def), default);
        assert_eq!(back, heavy);
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Two bars, attracting (N→S)"), "two-bars-attracting-n-s");
        assert_eq!(slug("!!!"), "scene");
    }
}
