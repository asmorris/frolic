//! The motion layer: Play, Pause and Reset.
//!
//! In edit mode nothing moves by itself, exactly as before. Pressing Play hands the
//! scene to [`frolic_core::SimWorld`] and each frame copies the simulated poses back onto
//! the entities, so field lines, selection and rendering follow along without knowing
//! anything about physics. Reset puts every body back where it was when Play was pressed.

use crate::bodies::{glue_groups, joint_axis, Joint, Physical, SolidBody};
use crate::magnets::{pose_of, MagnetBody};
use crate::persistence::CurrentScene;
use crate::ui::UiState;
use bevy::math::DVec3;
use bevy::prelude::*;
use frolic_core::dynamics::{GRAVITY, MAX_DT};
use frolic_core::{BodyShape, BodySpec, Drive, JointKind, JointSpec, Pose, SimWorld};
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub struct SimPlugin;

impl Plugin for SimPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<SimState>()
            .add_event::<SimCommand>()
            .add_systems(Update, (shortcuts, handle_commands, advance).chain().before(crate::interaction::pointer_input));
    }
}

/// Slowest and fastest playback speeds, as multiples of real time.
pub const SPEED_RANGE: std::ops::RangeInclusive<f32> = 0.01..=5.0;

/// Wall-clock time the simulation may use per frame before it falls behind real time
/// rather than dragging the frame rate down.
const FRAME_BUDGET: Duration = Duration::from_millis(11);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SimMode {
    #[default]
    Edit,
    Playing,
    Paused,
}

#[derive(Event, Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimCommand {
    Play,
    Pause,
    /// Play if stopped or paused, pause if playing.
    Toggle,
    /// Stop and put everything back where it started.
    Reset,
}

#[derive(Resource)]
pub struct SimState {
    pub mode: SimMode,
    /// Requested playback speed, as a multiple of real time.
    pub speed: f32,
    /// Speed actually achieved lately; lower than `speed` when the scene is too heavy.
    pub achieved: f32,
    /// Simulated seconds since Play.
    pub time: f64,
    running: Option<Running>,
}

impl Default for SimState {
    fn default() -> Self {
        Self { mode: SimMode::Edit, speed: 1.0, achieved: 0.0, time: 0.0, running: None }
    }
}

struct Running {
    world: SimWorld,
    /// Entity of each simulated body, in the world's body order.
    bodies: Vec<Entity>,
    /// Entity and starting pose of each simulated joint, in the world's joint order.
    joints: Vec<(Entity, Transform)>,
    /// Where everything was when Play was pressed.
    rest: HashMap<Entity, Transform>,
    /// Simulated time still to be covered to catch up with the clock (negative when ahead).
    owed: f64,
}

impl SimState {
    /// True while playing or paused: the scene is not editable.
    pub fn is_active(&self) -> bool {
        self.mode != SimMode::Edit
    }

    /// The pose to save for an entity: where it was when Play was pressed, if a
    /// simulation is under way, otherwise where it is now.
    pub fn rest_pose(&self, entity: Entity, current: &Transform) -> Transform {
        self.running.as_ref().and_then(|r| r.rest.get(&entity)).copied().unwrap_or(*current)
    }

    /// Linear (cm/s) and angular (rad/s) velocity of a simulated body.
    pub fn velocity(&self, entity: Entity) -> Option<(Vec3, Vec3)> {
        let r = self.running.as_ref()?;
        let i = r.bodies.iter().position(|e| *e == entity)?;
        let (v, w) = r.world.body_velocity(i);
        Some((v.as_vec3(), w.as_vec3()))
    }

    /// Drop the simulation without restoring anything (the scene is being replaced).
    pub fn abort(&mut self) {
        self.running = None;
        self.mode = SimMode::Edit;
        self.time = 0.0;
        self.achieved = 0.0;
    }
}

type Movable = Or<(With<MagnetBody>, With<SolidBody>, With<Joint>)>;
/// Every body and pivot, with write access to its pose (for Reset).
type SceneQuery<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static mut Transform,
        Option<&'static Physical>,
        Option<&'static MagnetBody>,
        Option<&'static SolidBody>,
        Option<&'static Joint>,
    ),
    Movable,
>;

fn shortcuts(keys: Res<ButtonInput<KeyCode>>, ui: Res<UiState>, mut commands: EventWriter<SimCommand>) {
    if !ui.keyboard && keys.just_pressed(KeyCode::Space) {
        commands.write(SimCommand::Toggle);
    }
}

fn handle_commands(
    mut events: EventReader<SimCommand>,
    mut sim: ResMut<SimState>,
    current: Res<CurrentScene>,
    mut scene: SceneQuery,
) {
    for event in events.read() {
        let command = match (*event, sim.mode) {
            (SimCommand::Toggle, SimMode::Playing) => SimCommand::Pause,
            (SimCommand::Toggle, _) => SimCommand::Play,
            (other, _) => other,
        };
        match command {
            SimCommand::Play => {
                if sim.running.is_none() {
                    sim.running = Some(build(&scene, current.gravity, current.friction));
                    sim.time = 0.0;
                }
                sim.mode = SimMode::Playing;
            }
            SimCommand::Pause => {
                if sim.mode == SimMode::Playing {
                    sim.mode = SimMode::Paused;
                    sim.achieved = 0.0;
                }
            }
            SimCommand::Reset => {
                if let Some(running) = sim.running.take() {
                    for (entity, rest) in running.rest {
                        if let Ok((_, mut t, ..)) = scene.get_mut(entity) {
                            *t = rest;
                        }
                    }
                }
                sim.abort();
            }
            SimCommand::Toggle => unreachable!("resolved above"),
        }
    }
}

fn build(scene: &SceneQuery, gravity: bool, friction: bool) -> Running {
    let mut rest = HashMap::new();
    let links: Vec<(Entity, Option<Entity>)> =
        scene.iter().filter_map(|(e, _, p, ..)| p.map(|p| (e, p.glued_to))).collect();
    let groups = glue_groups(&links);

    let mut entities = Vec::new();
    let mut specs = Vec::new();
    for (entity, transform, physical, magnet, solid, _) in scene.iter() {
        let (shape, polarization) = match (magnet, solid) {
            (Some(m), _) => (BodyShape::Solid(m.shape), m.polarization()),
            (None, Some(s)) => (s.shape, DVec3::ZERO),
            (None, None) => continue,
        };
        let Some(physical) = physical else { continue };
        rest.insert(entity, *transform);
        entities.push(entity);
        specs.push(BodySpec {
            pose: pose_of(transform),
            shape,
            polarization,
            density: physical.density,
            friction: physical.friction,
            restitution: physical.restitution,
            immovable: physical.immovable,
            group: groups[&entity],
        });
    }
    let index: HashMap<Entity, usize> = entities.iter().enumerate().map(|(i, e)| (*e, i)).collect();

    let mut joint_entities = Vec::new();
    let mut joint_specs = Vec::new();
    for (entity, transform, _, _, _, joint) in scene.iter() {
        let Some(joint) = joint else { continue };
        rest.insert(entity, *transform);
        // A pivot that isn't attached to a body has nothing to hold.
        let Some(&body) = joint.body.and_then(|b| index.get(&b)) else { continue };
        let hinge = joint.kind == JointKind::Hinge;
        joint_entities.push((entity, *transform));
        joint_specs.push(JointSpec {
            kind: joint.kind,
            anchor: transform.translation.as_dvec3(),
            axis: joint_axis(transform).as_dvec3(),
            body,
            base: joint.base.and_then(|b| index.get(&b).copied()),
            // With friction off, pivots are ideal.
            damping: if friction { joint.damping } else { 0.0 },
            dry_friction: if friction { joint.dry_friction } else { 0.0 },
            limits: joint.limits.map(|l| if hinge { l.map(f64::to_radians) } else { l }),
            drive: joint.drive.map(|d| Drive {
                speed: if hinge { d.speed * std::f64::consts::TAU / 60.0 } else { d.speed },
                max_effort: d.max_effort,
            }),
        });
    }

    let gravity = if gravity { GRAVITY } else { DVec3::ZERO };
    let mut world = SimWorld::new(&specs, &joint_specs, gravity);
    world.set_air_drag(friction);
    Running { world, bodies: entities, joints: joint_entities, rest, owed: 0.0 }
}

fn advance(time: Res<Time>, mut sim: ResMut<SimState>, mut transforms: Query<&mut Transform, Movable>) {
    // No time passes between updates while a recorded frame is being read back.
    if sim.mode != SimMode::Playing || time.delta().is_zero() {
        return;
    }
    let speed = sim.speed.clamp(*SPEED_RANGE.start(), *SPEED_RANGE.end()) as f64;
    // A long frame (window drag, breakpoint) shouldn't turn into a burst of catch-up.
    let frame = time.delta_secs_f64().min(1.0 / 30.0);
    let Some(running) = sim.running.as_mut() else { return };

    // Take whole steps until the simulation has caught up with the clock. The last one
    // usually overshoots a little; that is carried over rather than trimmed, because
    // steps of irregular size integrate worse.
    running.owed += frame * speed;
    let started = Instant::now();
    let mut done = 0.0;
    while running.owed > 0.0 {
        if started.elapsed() >= FRAME_BUDGET {
            running.owed = 0.0; // too heavy to keep up: fall behind instead of stalling
            break;
        }
        let dt = running.world.step(MAX_DT);
        running.owed -= dt;
        done += dt;
    }

    for (i, entity) in running.bodies.iter().enumerate() {
        if let Ok(mut t) = transforms.get_mut(*entity) {
            write_pose(&mut t, &running.world.body_pose(i));
        }
    }
    for (i, (entity, start)) in running.joints.iter().enumerate() {
        if let Ok(mut t) = transforms.get_mut(*entity) {
            let motion = running.world.joint_motion(i);
            let pose = Pose::new(
                motion.to_world_point(start.translation.as_dvec3()),
                motion.rotation * start.rotation.as_dquat(),
            );
            write_pose(&mut t, &pose);
        }
    }

    sim.time = sim.running.as_ref().map_or(0.0, |r| r.world.time());
    let rate = if frame > 0.0 { (done / frame) as f32 } else { 0.0 };
    sim.achieved = if sim.achieved == 0.0 { rate } else { sim.achieved + 0.1 * (rate - sim.achieved) };
}

/// Copy a simulated pose onto an entity, leaving it untouched (and unflagged as
/// changed) if it hasn't visibly moved, so a scene at rest stops recomputing its field.
fn write_pose(t: &mut Mut<Transform>, pose: &Pose) {
    let (translation, rotation) = (pose.translation.as_vec3(), pose.rotation.as_quat());
    let moved = t.translation.distance_squared(translation) > 1e-10 || t.rotation.angle_between(rotation) > 1e-5;
    if moved {
        t.translation = translation;
        t.rotation = rotation;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::magnets::NameCounter;
    use crate::persistence::spawn_scene;
    use crate::presets::builtin_scenes;
    use bevy::ecs::system::RunSystemOnce;

    /// Load a built-in scene into a bare world and start a simulation of it.
    fn start(scene_name: &str) -> (World, Running) {
        start_with(scene_name, |_| {})
    }

    /// Like [`start`], after changing the scene.
    fn start_with(scene_name: &str, change: impl FnOnce(&mut crate::scene_file::SceneFile)) -> (World, Running) {
        let mut scene = builtin_scenes().iter().find(|s| s.name == scene_name).expect("built-in scene").clone();
        change(&mut scene);
        let scene = &scene;
        let mut world = World::new();
        let mut names = NameCounter::default();
        spawn_scene(&mut world.commands(), &mut names, scene);
        world.flush();
        let (gravity, friction) = (scene.gravity, !scene.frictionless);
        let running = world
            .run_system_once(move |scene: SceneQuery| build(&scene, gravity, friction))
            .expect("build system runs");
        (world, running)
    }

    fn body_named(world: &mut World, running: &Running, name: &str) -> usize {
        let entity = world
            .query::<(Entity, Option<&MagnetBody>, Option<&SolidBody>)>()
            .iter(world)
            .find(|(_, m, s)| m.map(|m| m.name.as_str()) == Some(name) || s.map(|s| s.name.as_str()) == Some(name))
            .map(|(e, _, _)| e)
            .unwrap_or_else(|| panic!("no body called {name}"));
        running.bodies.iter().position(|e| *e == entity).expect("body is simulated")
    }

    #[test]
    fn every_builtin_scene_plays_without_blowing_up() {
        for scene in builtin_scenes() {
            let (_, mut running) = start(&scene.name);
            running.world.advance(0.25);
            for i in 0..running.bodies.len() {
                let pose = running.world.body_pose(i);
                assert!(pose.translation.is_finite() && pose.rotation.is_finite(), "{}", scene.name);
                assert!(pose.translation.length() < 500.0, "{}: body flew off to {:?}", scene.name, pose.translation);
            }
        }
    }

    #[test]
    fn rotor_scene_turns_on_its_bearing_and_settles() {
        let (mut world, mut running) = start("Rotor on a bearing");
        let disc = body_named(&mut world, &running, "Rotor disc");
        let magnet = body_named(&mut world, &running, "Rotor magnet 1");
        let start_angle = {
            let p = running.world.body_pose(magnet).translation;
            p.z.atan2(p.x)
        };
        let mut fastest: f64 = 0.0;
        for _ in 0..400 {
            running.world.advance(0.02);
            fastest = fastest.max(running.world.body_velocity(disc).1.length());
        }
        let centre = running.world.body_pose(disc).translation;
        assert!(centre.length() < 0.02, "the bearing must hold the disc in place: {centre:?}");
        assert!(fastest > 1.0, "the rotor should have been set spinning, peak {fastest} rad/s");
        let p = running.world.body_pose(magnet).translation;
        assert!((p.z.atan2(p.x) - start_angle).abs() > 0.05, "the rotor should have turned");
        // Glued magnets keep their place on the disc.
        assert!((p.length() - (3.2f64 * 3.2 + 0.75 * 0.75).sqrt()).abs() < 1e-3, "{p:?}");
        assert!(running.world.body_velocity(disc).1.length() < 0.5, "bearing friction should have stopped it");
    }

    #[test]
    fn compass_needle_lines_up_with_the_field() {
        let (mut world, mut running) = start("Compass needle");
        let needle = body_named(&mut world, &running, "Needle");
        running.world.advance(6.0);
        let pose = running.world.body_pose(needle);
        assert!(pose.translation.length() < 0.02, "{:?}", pose.translation);
        let north = pose.rotation * DVec3::X;
        assert!(north.x > 0.99, "{north:?}");
    }

    #[test]
    fn magnetic_gears_drive_the_second_rotor_backwards() {
        let (mut world, mut running) = start("Magnetic gears");
        let (left, right) = (body_named(&mut world, &running, "Left rotor"), body_named(&mut world, &running, "Right rotor"));
        running.world.advance(3.0);
        let (wl, wr) = (running.world.body_velocity(left).1.y, running.world.body_velocity(right).1.y);
        let target = 30.0 * std::f64::consts::TAU / 60.0;
        assert!((wl - target).abs() < 0.15 * target, "motor should hold 30 rpm, got {wl} rad/s");
        assert!((wr + target).abs() < 0.3 * target, "driven rotor should counter-rotate at the same speed, got {wr} rad/s");
        // Neither rotor has left its bearing.
        assert!((running.world.body_pose(right).translation - DVec3::new(4.7, 0.0, 0.0)).length() < 0.02);
    }

    #[test]
    fn dropped_magnets_end_up_resting_on_the_ground() {
        let (_, mut running) = start("Magnets dropped on the ground");
        running.world.advance(3.0);
        for i in 0..running.bodies.len() {
            let y = running.world.body_pose(i).translation.y;
            assert!((-0.05..4.0).contains(&y), "body {i} at height {y}");
        }
    }

    #[test]
    fn gears_stay_still_without_their_motor() {
        // The example's motion all comes from the motor on the left bearing. Without it
        // nothing supplies energy, so nothing may move, with or without friction.
        for frictionless in [false, true] {
            let (mut world, mut running) = start_with("Magnetic gears", |s| {
                s.joints[0].drive = None;
                s.frictionless = frictionless;
            });
            let rotors = [body_named(&mut world, &running, "Left rotor"), body_named(&mut world, &running, "Right rotor")];
            running.world.advance(5.0);
            for r in rotors {
                let w = running.world.body_velocity(r).1.length();
                assert!(w < 1e-3, "frictionless={frictionless}: a rotor turns at {w} rad/s with no motor");
            }
        }
    }

    #[test]
    fn spiral_motor_never_completes_a_turn() {
        // The would-be perpetual motion machine: the spiral pulls the runner forward for
        // most of a turn, and the sticky point at its end takes all of that energy back.
        // However it is built, it must never get all the way round, with friction or
        // without.
        use std::f64::consts::{PI, TAU};
        for frictionless in [false, true] {
            let (mut world, mut running) = start_with("Spiral magnet motor", |s| s.frictionless = frictionless);
            let runner = body_named(&mut world, &running, "Runner");
            let angle = |r: &Running| {
                let p = r.world.body_pose(runner).translation;
                p.z.atan2(p.x)
            };
            let (mut last, mut travelled, mut furthest, mut least) = (angle(&running), 0.0f64, 0.0f64, 0.0f64);
            for _ in 0..600 {
                running.world.advance(0.005);
                let a = angle(&running);
                travelled += (a - last + PI).rem_euclid(TAU) - PI;
                last = a;
                furthest = furthest.max(travelled);
                least = least.min(travelled);
            }
            let degrees = furthest.to_degrees();
            assert!(degrees > 330.0, "frictionless={frictionless}: the ramp should carry it most of the way, got {degrees}°");
            assert!(degrees < 360.0, "frictionless={frictionless}: it got all the way round ({degrees}°)");
            assert!(least > -0.02, "frictionless={frictionless}: it fell back past its start");
        }
    }
}
