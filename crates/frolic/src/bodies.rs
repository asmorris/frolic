//! Everything the motion layer adds to a scene: how bodies behave physically, solid
//! objects that aren't magnets, glue, and pivots.
//!
//! * [`Physical`] sits on every magnet and solid: density, friction, whether it is
//!   immovable, and what it is glued to. Bodies joined by glue move as one rigid assembly.
//! * [`SolidBody`] is a non-magnetic object (a plate, a disc, the ground).
//! * [`Joint`] is a pivot: a hinge (bearing) or a slider (rail) between a body and either
//!   the world or another body.

use crate::magnets::{MagnetBody, MagnetMaterial, Selection};
use crate::meshgen;
use bevy::prelude::*;
use bevy::render::view::NoFrustumCulling;
use frolic_core::{BodyShape, JointKind, Shape};
#[cfg(test)]
use bevy::math::DVec3;
use std::collections::{HashMap, HashSet};

pub struct BodiesPlugin;

impl Plugin for BodiesPlugin {
    fn build(&self, app: &mut App) {
        app.init_gizmo_group::<JointGizmos>()
            .add_systems(Startup, setup)
            .add_systems(Update, draw_joints)
            .add_systems(PostUpdate, (attach_solid_meshes, drop_dangling_links));
    }
}

/// The editing group something belongs to. Clicking any member selects the whole group,
/// so a structure can be grabbed and moved as one. Groups are only an editing aid: they
/// have no effect on the simulation (that is what glue is for).
#[derive(Component, Clone, Debug, Default, PartialEq, Eq)]
pub struct Group(pub Option<String>);

/// How a magnet or solid takes part in the simulation.
#[derive(Component, Clone, Debug, PartialEq)]
pub struct Physical {
    /// g/cm³.
    pub density: f64,
    pub friction: f64,
    /// Bounciness, 0 (dead) to 1 (perfectly elastic).
    pub restitution: f64,
    /// Never moves, and holds everything glued to it in place.
    pub immovable: bool,
    /// The body this one is glued to, if any.
    pub glued_to: Option<Entity>,
}

impl Physical {
    /// Sintered NdFeB with the usual nickel plating.
    pub const MAGNET: Self = Self { density: 7.5, friction: 0.35, restitution: 0.1, immovable: false, glued_to: None };

    pub fn of(material: Material) -> Self {
        let (density, friction, restitution) = material.properties();
        Self { density, friction, restitution, immovable: false, glued_to: None }
    }
}

impl Default for Physical {
    fn default() -> Self {
        Self::MAGNET
    }
}

/// Non-magnetic materials. None of these disturbs a magnetic field: what differs is
/// how heavy, grippy and bouncy they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Material {
    Wood,
    Acrylic,
    Rubber,
    Glass,
    Aluminium,
    Brass,
    Copper,
    Stainless,
}

impl Material {
    pub const ALL: [Material; 8] = [
        Self::Wood,
        Self::Acrylic,
        Self::Rubber,
        Self::Glass,
        Self::Aluminium,
        Self::Brass,
        Self::Copper,
        Self::Stainless,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Wood => "Wood",
            Self::Acrylic => "Acrylic",
            Self::Rubber => "Rubber",
            Self::Glass => "Glass",
            Self::Aluminium => "Aluminium",
            Self::Brass => "Brass",
            Self::Copper => "Copper",
            Self::Stainless => "Stainless steel (304)",
        }
    }

    /// Name used in scene files.
    pub fn key(self) -> &'static str {
        match self {
            Self::Wood => "wood",
            Self::Acrylic => "acrylic",
            Self::Rubber => "rubber",
            Self::Glass => "glass",
            Self::Aluminium => "aluminium",
            Self::Brass => "brass",
            Self::Copper => "copper",
            Self::Stainless => "stainless",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.key() == key)
    }

    /// (density g/cm³, friction coefficient, restitution).
    pub fn properties(self) -> (f64, f64, f64) {
        match self {
            Self::Wood => (0.65, 0.45, 0.3),
            Self::Acrylic => (1.18, 0.4, 0.4),
            Self::Rubber => (1.1, 0.9, 0.7),
            Self::Glass => (2.5, 0.3, 0.5),
            Self::Aluminium => (2.7, 0.4, 0.3),
            Self::Brass => (8.5, 0.35, 0.3),
            Self::Copper => (8.96, 0.35, 0.25),
            Self::Stainless => (8.0, 0.4, 0.4),
        }
    }

    pub fn color(self) -> Color {
        match self {
            Self::Wood => Color::srgb(0.70, 0.52, 0.33),
            Self::Acrylic => Color::srgb(0.72, 0.84, 0.90),
            Self::Rubber => Color::srgb(0.16, 0.16, 0.17),
            Self::Glass => Color::srgb(0.68, 0.84, 0.84),
            Self::Aluminium => Color::srgb(0.76, 0.78, 0.81),
            Self::Brass => Color::srgb(0.80, 0.65, 0.30),
            Self::Copper => Color::srgb(0.78, 0.47, 0.30),
            Self::Stainless => Color::srgb(0.58, 0.60, 0.63),
        }
    }
}

/// A solid, non-magnetic object. Its pose is the entity's [`Transform`].
#[derive(Component, Clone, Debug, PartialEq)]
#[require(Transform, Visibility, Physical, Group)]
pub struct SolidBody {
    pub name: String,
    pub shape: BodyShape,
    pub material: Material,
}

impl SolidBody {
    pub fn is_ground(&self) -> bool {
        self.shape == BodyShape::Ground
    }

    pub fn shape_name(&self) -> &'static str {
        match self.shape {
            BodyShape::Solid(s) => s.name(),
            BodyShape::Ground => "Ground",
        }
    }
}

/// Speeds and efforts are in the units people think in: rpm and N·m for a hinge,
/// cm/s and N for a slider.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JointDrive {
    pub speed: f64,
    pub max_effort: f64,
}

/// A pivot. The entity's [`Transform`] gives the pivot point and, through its local Y
/// axis, the hinge axis or sliding direction.
#[derive(Component, Clone, Debug, PartialEq)]
#[require(Transform, Visibility, Group)]
pub struct Joint {
    pub name: String,
    pub kind: JointKind,
    /// The body that turns or slides.
    pub body: Option<Entity>,
    /// What the pivot is mounted on; `None` is the fixed world.
    pub base: Option<Entity>,
    /// Viscous friction: N·m·s/rad for a hinge, N·s/m for a slider.
    pub damping: f64,
    /// Dry friction: the torque (N·m, hinge) or force (N, slider) it takes to turn or
    /// slide it at all.
    pub dry_friction: f64,
    /// Travel limits from the starting position: degrees for a hinge, cm for a slider.
    pub limits: Option<[f64; 2]>,
    pub drive: Option<JointDrive>,
}

impl Joint {
    pub fn new(name: impl Into<String>, kind: JointKind, body: Option<Entity>) -> Self {
        // A small ball bearing, and a small linear rail.
        let (damping, dry_friction) = match kind {
            JointKind::Hinge => (2.0e-6, 2.0e-5),
            JointKind::Slider => (0.02, 0.02),
        };
        Self { name: name.into(), kind, body, base: None, damping, dry_friction, limits: None, drive: None }
    }

    /// For lists: the kind, and whether a motor drives it (the one thing in a scene that
    /// adds energy by itself, so it should never go unnoticed).
    pub fn kind_label(&self) -> &'static str {
        match (self.kind, self.drive.is_some()) {
            (JointKind::Hinge, false) => "Hinge",
            (JointKind::Hinge, true) => "Hinge · motor",
            (JointKind::Slider, false) => "Slider",
            (JointKind::Slider, true) => "Slider · motor",
        }
    }
}

/// World-space axis of a joint.
pub fn joint_axis(t: &Transform) -> Vec3 {
    t.rotation * Vec3::Y
}

/// The shape of a magnet or solid, for picking and outlines (`None` for the ground).
pub fn pick_shape(magnet: Option<&MagnetBody>, solid: Option<&SolidBody>) -> Option<Shape> {
    match (magnet, solid) {
        (Some(m), _) => Some(m.shape),
        (_, Some(s)) => match s.shape {
            BodyShape::Solid(shape) => Some(shape),
            BodyShape::Ground => None,
        },
        _ => None,
    }
}

/// Number each body by the rigid assembly it belongs to: bodies connected by glue,
/// directly or through other bodies, share a number.
pub fn glue_groups(bodies: &[(Entity, Option<Entity>)]) -> HashMap<Entity, usize> {
    let index: HashMap<Entity, usize> = bodies.iter().enumerate().map(|(i, (e, _))| (*e, i)).collect();
    let mut parent: Vec<usize> = (0..bodies.len()).collect();
    fn find(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    for (i, (_, glued_to)) in bodies.iter().enumerate() {
        if let Some(j) = glued_to.and_then(|e| index.get(&e)) {
            let (a, b) = (find(&mut parent, i), find(&mut parent, *j));
            parent[a] = b;
        }
    }
    bodies.iter().enumerate().map(|(i, (e, _))| (*e, find(&mut parent, i))).collect()
}

/// What moves along when `roots` are dragged: the roots, bodies glued to anything that
/// moves, pivots carrying or mounted on anything that moves, and bodies riding on such a
/// pivot's base. What a body is glued *to* stays put, so a magnet can be slid around on
/// its plate; dragging the plate brings its magnets.
pub fn dependents(
    roots: impl IntoIterator<Item = Entity>,
    glue: &[(Entity, Option<Entity>)],
    joints: &[(Entity, Option<Entity>, Option<Entity>)],
) -> HashSet<Entity> {
    let mut set: HashSet<Entity> = roots.into_iter().collect();
    loop {
        let before = set.len();
        for &(body, glued_to) in glue {
            if glued_to.is_some_and(|g| set.contains(&g)) {
                set.insert(body);
            }
        }
        for &(joint, body, base) in joints {
            let on_body = body.is_some_and(|b| set.contains(&b));
            let on_base = base.is_some_and(|b| set.contains(&b));
            if on_body || on_base {
                set.insert(joint);
            }
            if on_base {
                set.extend(body);
            }
        }
        if set.len() == before {
            return set;
        }
    }
}

/// How close two surfaces must be to count as touching, in cm.
pub const TOUCH_DISTANCE: f64 = 0.05;

/// Whether a body of `shape` placed at `t` touches the surface of `other` at `other_t`
/// (`None` = the infinite ground).
pub fn touches(shape: &Shape, t: &Transform, other: Option<&Shape>, other_t: &Transform) -> bool {
    let pose = crate::magnets::pose_of(t);
    let other_pose = crate::magnets::pose_of(other_t);
    shape.surface_samples(96).iter().any(|s| {
        let p = other_pose.to_local_point(pose.to_world_point(s.position));
        let d = match other {
            Some(o) => o.signed_distance(p),
            None => p.y,
        };
        d < TOUCH_DISTANCE
    })
}

/// Magnets and solids: the things that can be glued or pivoted.
pub type AnyBody = Or<(With<MagnetBody>, With<SolidBody>)>;
/// Everything with a pose in the scene: bodies and pivots.
pub type SceneObject = Or<(With<MagnetBody>, With<SolidBody>, With<Joint>)>;

#[derive(Resource)]
struct GroundMaterial(Handle<StandardMaterial>);

#[derive(Default, Reflect, GizmoConfigGroup)]
pub struct JointGizmos;

fn setup(mut commands: Commands, mut materials: ResMut<Assets<StandardMaterial>>, mut store: ResMut<GizmoConfigStore>) {
    let handle = materials.add(StandardMaterial {
        base_color: Color::srgba(0.42, 0.46, 0.54, 0.22),
        alpha_mode: AlphaMode::Blend,
        perceptual_roughness: 0.9,
        double_sided: true,
        cull_mode: None,
        ..default()
    });
    commands.insert_resource(GroundMaterial(handle));
    // Pivots usually sit inside the body they carry; draw them on top.
    let (config, _) = store.config_mut::<JointGizmos>();
    config.depth_bias = -1.0;
    config.line.width = 2.5;
}

fn attach_solid_meshes(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    solid_material: Res<MagnetMaterial>,
    ground_material: Res<GroundMaterial>,
    changed: Query<(Entity, &SolidBody, Option<&Mesh3d>), Changed<SolidBody>>,
) {
    for (entity, body, existing) in &changed {
        let mesh = meshgen::solid_mesh(&body.shape, body.material.color());
        let material = if body.is_ground() { ground_material.0.clone() } else { solid_material.0.clone() };
        let handle = match existing.and_then(|h| meshes.get_mut(&h.0).map(|m| (m, h.0.clone()))) {
            Some((m, h)) => {
                *m = mesh;
                h
            }
            None => meshes.add(mesh),
        };
        commands.entity(entity).insert((Mesh3d(handle), MeshMaterial3d(material), NoFrustumCulling));
    }
}

/// Forget glue and pivot links to bodies that no longer exist.
fn drop_dangling_links(
    bodies: Query<(), AnyBody>,
    mut physical: Query<&mut Physical>,
    mut joints: Query<&mut Joint>,
) {
    let gone = |e: Option<Entity>| e.is_some_and(|e| !bodies.contains(e));
    for mut p in &mut physical {
        if gone(p.glued_to) {
            p.glued_to = None;
        }
    }
    for mut j in &mut joints {
        if gone(j.body) {
            j.body = None;
        }
        if gone(j.base) {
            j.base = None;
        }
    }
}

fn draw_joints(selection: Res<Selection>, joints: Query<(Entity, &Joint, &Transform)>, mut gizmos: Gizmos<JointGizmos>) {
    for (entity, joint, t) in &joints {
        let selected = selection.contains(entity);
        let color = match (selected, joint.body.is_some()) {
            (true, _) => Color::srgb(1.0, 0.85, 0.3),
            (false, true) => Color::srgb(0.35, 0.95, 0.75),
            (false, false) => Color::srgba(0.6, 0.62, 0.68, 0.7), // not connected to anything yet
        };
        let (p, axis) = (t.translation, joint_axis(t));
        if let Some(drive) = joint.drive {
            // A motor: an orange arrow showing which way it drives.
            let motor = Color::srgb(1.0, 0.55, 0.15);
            let sign = drive.speed.signum() as f32;
            match joint.kind {
                JointKind::Hinge => {
                    let (u, v) = (axis.any_orthonormal_vector(), axis.cross(axis.any_orthonormal_vector()));
                    let at = |a: f32| p + 0.75 * (u * a.cos() + v * a.sin() * sign);
                    let steps = 24;
                    for i in 0..steps {
                        let (a0, a1) = (i as f32 / steps as f32 * 4.7, (i + 1) as f32 / steps as f32 * 4.7);
                        gizmos.line(at(a0), at(a1), motor);
                    }
                    let tip = at(4.7);
                    let along = (at(4.7) - at(4.6)).normalize_or_zero();
                    gizmos.arrow(tip - along * 0.25, tip, motor).with_tip_length(0.2);
                }
                JointKind::Slider => {
                    let side = axis.any_orthonormal_vector() * 0.45;
                    gizmos.arrow(p + side, p + side + axis * sign * 1.0, motor).with_tip_length(0.25);
                }
            }
        }
        match joint.kind {
            JointKind::Hinge => {
                // A ring round the axis, and the axle through it.
                let facing = t.rotation * Quat::from_rotation_x(std::f32::consts::FRAC_PI_2);
                gizmos.circle(Isometry3d::new(p, facing), 0.45, color);
                gizmos.circle(Isometry3d::new(p, facing), 0.12, color);
                gizmos.line(p - axis * 0.9, p + axis * 0.9, color);
            }
            JointKind::Slider => {
                // A rail with end stops (at the limits when there are any).
                let [lo, hi] = joint.limits.map(|l| [l[0] as f32, l[1] as f32]).unwrap_or([-1.5, 1.5]);
                let side = axis.any_orthonormal_vector() * 0.3;
                let up = axis.cross(side);
                gizmos.line(p + axis * lo, p + axis * hi, color);
                for end in [lo, hi] {
                    gizmos.line(p + axis * end - side, p + axis * end + side, color);
                    gizmos.line(p + axis * end - up, p + axis * end + up, color);
                }
                gizmos.sphere(Isometry3d::from_translation(p), 0.1, color);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glue_chains_form_one_assembly() {
        let e: Vec<Entity> = (1..=5).map(Entity::from_raw).collect();
        // 0 and 1 are glued to 2; 3 is glued to 4.
        let groups = glue_groups(&[(e[0], Some(e[2])), (e[1], Some(e[2])), (e[2], None), (e[3], Some(e[4])), (e[4], None)]);
        assert_eq!(groups[&e[0]], groups[&e[1]]);
        assert_eq!(groups[&e[0]], groups[&e[2]]);
        assert_eq!(groups[&e[3]], groups[&e[4]]);
        assert_ne!(groups[&e[0]], groups[&e[3]]);
    }

    #[test]
    fn dragging_carries_dependents_but_not_what_they_hang_on() {
        let e: Vec<Entity> = (1..=7).map(Entity::from_raw).collect();
        // Magnet 0 glued to disc 1. Hinge 4 carries disc 1 on carriage 2. Body 3 is
        // unrelated, mounted on the world by hinge 5. Magnet 6 is glued to magnet 0.
        let glue = [(e[0], Some(e[1])), (e[1], None), (e[2], None), (e[3], None), (e[6], Some(e[0]))];
        let joints = [(e[4], Some(e[1]), Some(e[2])), (e[5], Some(e[3]), None)];
        let set = |roots: &[Entity]| dependents(roots.iter().copied(), &glue, &joints);
        assert_eq!(set(&[e[0]]), HashSet::from([e[0], e[6]]));
        assert_eq!(set(&[e[1]]), HashSet::from([e[1], e[0], e[6], e[4]]));
        assert_eq!(set(&[e[2]]), HashSet::from([e[2], e[4], e[1], e[0], e[6]]));
        assert_eq!(set(&[e[3]]), HashSet::from([e[3], e[5]]));
    }

    #[test]
    fn touching_test() {
        let cube = Shape::Cuboid { size: DVec3::splat(1.0) };
        let plate = Shape::Cuboid { size: DVec3::new(8.0, 0.4, 8.0) };
        let at = |y: f32| Transform::from_xyz(1.0, y, 0.0);
        assert!(touches(&cube, &at(0.7), Some(&plate), &Transform::IDENTITY));
        assert!(!touches(&cube, &at(0.9), Some(&plate), &Transform::IDENTITY));
        assert!(touches(&cube, &at(0.5), None, &Transform::IDENTITY));
        assert!(!touches(&cube, &at(1.0), None, &Transform::IDENTITY));
    }

    #[test]
    fn material_keys_round_trip() {
        for m in Material::ALL {
            assert_eq!(Material::from_key(m.key()), Some(m));
        }
        assert_eq!(Material::from_key("unobtainium"), None);
    }
}
