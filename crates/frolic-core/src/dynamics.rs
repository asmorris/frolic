//! Rigid-body motion under magnetic forces.
//!
//! [`SimWorld`] takes a plain description of the scene (bodies, which of them are glued
//! into rigid assemblies, and the pivots between them) and steps it forward in time.
//! Collisions, friction and joint constraints are solved by Rapier; the magnetic forces
//! and torques come from [`crate::force`] and are applied as external loads each step.
//!
//! Units: centimetres, grams and seconds inside the solver (so densities are g/cm³ and
//! gravity is 981 cm/s²). Joint damping, drive effort and the magnetic wrenches are
//! given in SI and converted here.

use crate::force::ForceModel;
use crate::magnet::Magnet;
use crate::shape::Shape;
use crate::source::Pose;
use glam::{DQuat, DVec3};
use rapier3d_f64::prelude as rp;

/// Standard gravity in cm/s², pointing down the world Y axis.
pub const GRAVITY: DVec3 = DVec3::new(0.0, -980.665, 0.0);

/// Longest step the solver will take, in seconds.
pub const MAX_DT: f64 = 1.0 / 240.0;
const MIN_DT: f64 = 2.0e-5;
/// Ratio between neighbouring step sizes the solver may use.
const STEP_LADDER: f64 = 1.25;
const SOLVER_ITERATIONS: usize = 8;

const NEWTON: f64 = 1.0e5; // dyn per N
const NEWTON_METRE: f64 = 1.0e7; // dyn·cm per N·m

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BodyShape {
    Solid(Shape),
    /// An infinite flat ground: everything below the body's local XZ plane is solid.
    Ground,
}

#[derive(Clone, Debug)]
pub struct BodySpec {
    pub pose: Pose,
    pub shape: BodyShape,
    /// Polarization `J` in tesla, local frame; zero for a non-magnetic body.
    pub polarization: DVec3,
    /// g/cm³.
    pub density: f64,
    pub friction: f64,
    pub restitution: f64,
    /// An immovable body pins its whole assembly in place.
    pub immovable: bool,
    /// Bodies sharing a group are glued together and move as one rigid assembly.
    pub group: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JointKind {
    /// Rotation about the axis (a bearing).
    Hinge,
    /// Translation along the axis (a rail).
    Slider,
}

/// A motor that pushes the joint toward a constant speed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drive {
    /// rad/s for a hinge, cm/s for a slider.
    pub speed: f64,
    /// The most torque (N·m) or force (N) the motor can deliver.
    pub max_effort: f64,
}

#[derive(Clone, Debug)]
pub struct JointSpec {
    pub kind: JointKind,
    /// World-space pivot point (cm) and axis direction at the start.
    pub anchor: DVec3,
    pub axis: DVec3,
    /// Index of the body that moves on the joint.
    pub body: usize,
    /// What it is mounted on: another body, or the fixed world.
    pub base: Option<usize>,
    /// Viscous friction: N·m·s/rad for a hinge, N·s/m for a slider.
    pub damping: f64,
    /// Dry (Coulomb) friction: the torque (N·m) or force (N) it takes to get the joint
    /// moving and to keep it moving, whatever the speed. This is what brings a free
    /// rotor to a definite stop.
    pub dry_friction: f64,
    /// Travel limits relative to the starting position: radians or cm.
    pub limits: Option<[f64; 2]>,
    pub drive: Option<Drive>,
}

struct Assembly {
    handle: rp::RigidBodyHandle,
    start: Pose,
    /// Distance from the centre of mass to the farthest point of the assembly.
    radius: f64,
    last_velocity: (DVec3, DVec3),
    /// Size of the magnetic force and torque on the assembly this step (dyn, dyn·cm).
    load: (f64, f64),
    /// Force and torque handed to the solver last step.
    applied: (DVec3, DVec3),
    /// Frontal area for air drag: that of a sphere of the assembly's volume (cm²).
    area: f64,
}

struct Member {
    assembly: usize,
    /// Pose relative to the assembly's rigid body.
    local: Pose,
}

pub struct SimWorld {
    pipeline: rp::PhysicsPipeline,
    params: rp::IntegrationParameters,
    islands: rp::IslandManager,
    broad_phase: rp::DefaultBroadPhase,
    narrow_phase: rp::NarrowPhase,
    bodies: rp::RigidBodySet,
    colliders: rp::ColliderSet,
    impulse_joints: rp::ImpulseJointSet,
    multibody_joints: rp::MultibodyJointSet,
    soft_bodies: rp::SoftBodySet,
    ccd: rp::CCDSolver,
    gravity: DVec3,

    assemblies: Vec<Assembly>,
    members: Vec<Member>,
    /// For each joint, the assembly it is mounted on (`None` = the world).
    joint_bases: Vec<Option<usize>>,
    magnets: Vec<Magnet>,
    /// Body index of each magnet.
    magnet_bodies: Vec<usize>,
    forces: ForceModel,
    /// Smallest dimension of any body: the length scale steps must resolve.
    feature: f64,
    time: f64,
    last_dt: f64,
    steps: u64,
    air_drag: bool,
}

impl SimWorld {
    pub fn new(specs: &[BodySpec], joints: &[JointSpec], gravity: DVec3) -> Self {
        let mut bodies = rp::RigidBodySet::new();
        let mut colliders = rp::ColliderSet::new();
        let mut impulse_joints = rp::ImpulseJointSet::new();

        // One rigid body per glued assembly.
        let mut group_ids: Vec<usize> = specs.iter().map(|s| s.group).collect();
        group_ids.sort_unstable();
        group_ids.dedup();
        let mut assemblies = Vec::with_capacity(group_ids.len());
        let mut fixed = Vec::with_capacity(group_ids.len());
        for &g in &group_ids {
            let in_group = || specs.iter().filter(move |s| s.group == g);
            let pinned = in_group().any(|s| s.immovable || s.shape == BodyShape::Ground);
            let start = in_group().next().expect("group has a member").pose;
            let builder = if pinned { rp::RigidBodyBuilder::fixed() } else { rp::RigidBodyBuilder::dynamic() };
            let handle = bodies.insert(builder.pose(to_rapier(&start)).can_sleep(false).ccd_enabled(true));
            assemblies.push(Assembly { handle, start, radius: 1.0, last_velocity: (DVec3::ZERO, DVec3::ZERO), load: (0.0, 0.0), applied: (DVec3::ZERO, DVec3::ZERO), area: 0.0 });
            fixed.push(pinned);
        }

        let mut members = Vec::with_capacity(specs.len());
        let mut feature = f64::INFINITY;
        for spec in specs {
            let assembly = group_ids.binary_search(&spec.group).expect("known group");
            let local = relative(&assemblies[assembly].start, &spec.pose);
            let (builder, placed) = match spec.shape {
                BodyShape::Solid(shape) => {
                    feature = feature.min(2.0 * shape.half_extents().min_element());
                    match shape {
                        Shape::Cuboid { size } => (rp::ColliderBuilder::cuboid(0.5 * size.x, 0.5 * size.y, 0.5 * size.z), local),
                        Shape::Sphere { radius } => (rp::ColliderBuilder::ball(radius), local),
                        Shape::Ring { .. } | Shape::Torus { .. } => {
                            (rp::ColliderBuilder::new(holed_collider(&shape)), local)
                        }
                        Shape::Arc { inner_radius, outer_radius, height, angle } => {
                            (rp::ColliderBuilder::new(arc_collider(inner_radius, outer_radius, height, angle)), local)
                        }
                        // Rapier's cylinders lie along Y, ours along Z.
                        Shape::Cylinder { radius, height } => (
                            rp::ColliderBuilder::cylinder(0.5 * height, radius),
                            compose(&local, &Pose::new(DVec3::ZERO, DQuat::from_rotation_x(std::f64::consts::FRAC_PI_2))),
                        ),
                    }
                }
                BodyShape::Ground => (rp::ColliderBuilder::new(rp::SharedShape::halfspace(rp::Vector::Y)), local),
            };
            let collider = builder
                .position(to_rapier(&placed))
                .density(spec.density.max(1e-6))
                .friction(spec.friction.max(0.0))
                .restitution(spec.restitution.clamp(0.0, 1.0));
            colliders.insert_with_parent(collider, assemblies[assembly].handle, &mut bodies);
            members.push(Member { assembly, local });
        }
        let feature = if feature.is_finite() { feature.max(0.05) } else { 1.0 };

        for (i, a) in assemblies.iter_mut().enumerate() {
            let com = from_rapier_vec(bodies[a.handle].center_of_mass());
            a.radius = specs
                .iter()
                .zip(&members)
                .filter(|(_, m)| m.assembly == i)
                .filter_map(|(s, _)| match s.shape {
                    BodyShape::Solid(shape) => Some((s.pose.translation - com).length() + shape.bounding_radius()),
                    BodyShape::Ground => None,
                })
                .fold(feature, f64::max);
            let volume: f64 = specs
                .iter()
                .zip(&members)
                .filter(|(_, m)| m.assembly == i)
                .filter_map(|(s, _)| match s.shape {
                    BodyShape::Solid(shape) => Some(shape.volume()),
                    BodyShape::Ground => None,
                })
                .sum();
            a.area = std::f64::consts::PI * (0.75 * volume / std::f64::consts::PI).powf(2.0 / 3.0);
        }

        // Joints. The joint frame's X axis is the hinge / slide axis.
        let world = bodies.insert(rp::RigidBodyBuilder::fixed());
        let mut joint_bases = Vec::with_capacity(joints.len());
        for j in joints {
            let body = members[j.body].assembly;
            let base = j.base.map(|b| members[b].assembly);
            joint_bases.push(base);
            let base_fixed = base.is_none_or(|b| fixed[b]);
            if Some(body) == base || (fixed[body] && base_fixed) {
                continue; // nothing can move
            }
            let axis = j.axis.try_normalize().unwrap_or(DVec3::Y);
            let frame = Pose::new(j.anchor, DQuat::from_rotation_arc(DVec3::X, axis));
            let (base_handle, base_pose) = match base {
                Some(b) => (assemblies[b].handle, assemblies[b].start),
                None => (world, Pose::default()),
            };
            let (free, mut joint): (rp::JointAxis, rp::GenericJoint) = match j.kind {
                JointKind::Hinge => (rp::JointAxis::AngX, rp::RevoluteJointBuilder::new(rp::Vector::X).build().into()),
                JointKind::Slider => (rp::JointAxis::LinX, rp::PrismaticJointBuilder::new(rp::Vector::X).build().into()),
            };
            joint.local_frame1 = to_rapier(&relative(&base_pose, &frame));
            joint.local_frame2 = to_rapier(&relative(&assemblies[body].start, &frame));
            joint.set_contacts_enabled(false);
            if let Some([lo, hi]) = j.limits {
                joint.set_limits(free, [lo.min(hi), lo.max(hi)]);
            }
            // SI → cgs for the motor terms.
            let (effort_unit, rate_unit) = match j.kind {
                JointKind::Hinge => (NEWTON_METRE, NEWTON_METRE),
                JointKind::Slider => (NEWTON, 1.0e3),
            };
            match j.drive {
                Some(drive) if drive.max_effort > 0.0 => {
                    // Stiff enough to hit full effort when a few percent off the target speed.
                    let max = drive.max_effort * effort_unit;
                    let gain = max / (0.02 * drive.speed.abs()).max(1e-3);
                    joint.set_motor_model(free, rp::MotorModel::ForceBased);
                    joint.set_motor_velocity(free, drive.speed, gain);
                    joint.set_motor_max_force(free, max);
                }
                _ if j.damping > 0.0 => {
                    joint.set_motor_model(free, rp::MotorModel::ForceBased);
                    joint.set_motor_velocity(free, 0.0, j.damping * rate_unit);
                }
                _ => {}
            }
            let frames = (joint.local_frame1, joint.local_frame2);
            impulse_joints.insert(base_handle, assemblies[body].handle, joint, true);

            // Dry friction lives on a second joint between the same two bodies that
            // constrains nothing except, through a motor, the joint's free axis: it holds
            // that axis still with at most the friction torque or force. Below that the
            // joint sticks; above it, it slips against a constant resistance.
            if j.dry_friction > 0.0 {
                let max = j.dry_friction * effort_unit;
                let mut friction =
                    rp::GenericJoint { local_frame1: frames.0, local_frame2: frames.1, ..Default::default() };
                friction.set_contacts_enabled(false);
                friction.set_motor_model(free, rp::MotorModel::ForceBased);
                // Full friction once slipping faster than about a millimetre or a
                // milliradian per second.
                friction.set_motor_velocity(free, 0.0, max / 1.0e-3);
                friction.set_motor_max_force(free, max);
                impulse_joints.insert(base_handle, assemblies[body].handle, friction, true);
            }
        }

        // Magnets. Those in pinned assemblies can't respond to each other, so they share
        // one force group and their mutual pairs are never evaluated.
        let (mut magnets, mut magnet_bodies, mut magnet_groups) = (Vec::new(), Vec::new(), Vec::new());
        for (i, spec) in specs.iter().enumerate() {
            if let BodyShape::Solid(shape) = spec.shape {
                if spec.polarization.length_squared() > 0.0 {
                    magnets.push(Magnet::new(shape, spec.pose, spec.polarization));
                    magnet_bodies.push(i);
                    let a = members[i].assembly;
                    magnet_groups.push(if fixed[a] { usize::MAX } else { a });
                }
            }
        }
        let forces = ForceModel::new(&magnets, &magnet_groups, 0.01);

        let params = rp::IntegrationParameters {
            // Bodies here are centimetre-sized; this scales Rapier's tolerances to match
            // (0.1 mm of allowed overlap).
            length_unit: 10.0,
            num_solver_iterations: SOLVER_ITERATIONS,
            // Recycled contacts keep stale anchor points. Under the clamping force of two
            // magnets in contact that leaks angular momentum and spins stuck pairs up.
            contact_recycling: false,
            ..Default::default()
        };

        Self {
            pipeline: rp::PhysicsPipeline::new(),
            params,
            islands: rp::IslandManager::new(),
            broad_phase: rp::DefaultBroadPhase::new(),
            narrow_phase: rp::NarrowPhase::new(),
            bodies,
            colliders,
            impulse_joints,
            multibody_joints: rp::MultibodyJointSet::new(),
            soft_bodies: rp::SoftBodySet::new(),
            ccd: rp::CCDSolver::new(),
            gravity,
            assemblies,
            members,
            joint_bases,
            magnets,
            magnet_bodies,
            forces,
            feature,
            time: 0.0,
            last_dt: MAX_DT,
            steps: 0,
            air_drag: false,
        }
    }

    /// Turn air resistance on or off (off by default).
    pub fn set_air_drag(&mut self, on: bool) {
        self.air_drag = on;
    }

    /// Simulated seconds since the start.
    pub fn time(&self) -> f64 {
        self.time
    }

    /// Number of magnet pairs whose interaction is evaluated every step.
    pub fn interacting_pairs(&self) -> usize {
        self.forces.pair_count()
    }

    pub fn body_pose(&self, body: usize) -> Pose {
        let m = &self.members[body];
        compose(&from_rapier(self.bodies[self.assemblies[m.assembly].handle].position()), &m.local)
    }

    /// Linear (cm/s) and angular (rad/s) velocity of the assembly a body belongs to.
    pub fn body_velocity(&self, body: usize) -> (DVec3, DVec3) {
        let rb = &self.bodies[self.assemblies[self.members[body].assembly].handle];
        (from_rapier_vec(rb.linvel()), from_rapier_vec(rb.angvel()))
    }

    /// How far the thing a joint is mounted on has moved since the start: apply this to
    /// the joint's starting pose to get its current one. Identity for world mounts.
    pub fn joint_motion(&self, joint: usize) -> Pose {
        match self.joint_bases[joint] {
            Some(a) => {
                let asm = &self.assemblies[a];
                compose(&from_rapier(self.bodies[asm.handle].position()), &inverse(&asm.start))
            }
            None => Pose::default(),
        }
    }

    /// Advance by one step of at most `max_dt` seconds and return the step taken. The
    /// step shrinks automatically when bodies move fast or are pushed hard. Pass
    /// [`MAX_DT`] unless there is a reason to force smaller steps: steps of steady size
    /// integrate more accurately than ones cut to fit a deadline.
    pub fn step(&mut self, max_dt: f64) -> f64 {
        // Magnetic loads at the current poses.
        for (k, &body) in self.magnet_bodies.iter().enumerate() {
            self.magnets[k].pose = self.body_pose(body);
        }
        let wrenches = self.forces.wrenches(&self.magnets);
        for a in &mut self.assemblies {
            a.load = (0.0, 0.0);
        }
        if self.air_drag {
            self.apply_air_drag();
        }
        for (w, &body) in wrenches.iter().zip(&self.magnet_bodies) {
            if w.force.is_finite() && w.torque.is_finite() {
                let a = &mut self.assemblies[self.members[body].assembly];
                a.load.0 += w.force.length() * NEWTON;
                a.load.1 += w.torque.length() * NEWTON_METRE;
            }
        }

        // Step size: the smallest body must not be crossed in a step, and the magnetic
        // "spring" between nearby magnets (stiffness ~ force / size) must be resolved.
        let mut dt = max_dt.min(MAX_DT);
        let budget = 0.25 * self.feature;
        for a in &self.assemblies {
            let rb = &self.bodies[a.handle];
            if !rb.is_dynamic() {
                continue;
            }
            let (lin, ang) = (from_rapier_vec(rb.linvel()), from_rapier_vec(rb.angvel()));
            let speed = lin.length() + ang.length() * a.radius;
            if speed > 0.0 {
                dt = dt.min(budget / speed);
            }
            let applied = (a.load.0 + a.load.1 / a.radius) / rb.mass().max(1e-9);
            let observed =
                ((lin - a.last_velocity.0).length() + (ang - a.last_velocity.1).length() * a.radius) / self.last_dt;
            let accel = observed.max(applied);
            if accel > 0.0 {
                dt = dt.min((budget / accel).sqrt());
            }
        }
        // Shrink at once when needed, but grow back gently: a step that swings with the
        // phase of an oscillation bleeds energy out of it.
        let dt = if self.steps > 0 { dt.min(1.1 * self.last_dt) } else { dt };
        // Snap to a ladder of step sizes, so that small fluctuations in the estimate
        // above don't turn into a step that jitters from one moment to the next.
        let rung = (MAX_DT / dt.clamp(MIN_DT, MAX_DT)).log(STEP_LADDER).ceil();
        let dt = (MAX_DT / STEP_LADDER.powf(rung)).max(MIN_DT).min(max_dt.max(MIN_DT));

        for a in &mut self.assemblies {
            let rb = &self.bodies[a.handle];
            a.last_velocity = (from_rapier_vec(rb.linvel()), from_rapier_vec(rb.angvel()));
        }

        // Net magnetic force and torque (about the centre of mass) on each assembly.
        let mut net = vec![(DVec3::ZERO, DVec3::ZERO); self.assemblies.len()];
        for ((w, magnet), &body) in wrenches.iter().zip(&self.magnets).zip(&self.magnet_bodies) {
            if !(w.force.is_finite() && w.torque.is_finite()) {
                continue;
            }
            let a = self.members[body].assembly;
            let com = from_rapier_vec(self.bodies[self.assemblies[a].handle].center_of_mass());
            let force = w.force * NEWTON;
            net[a].0 += force;
            net[a].1 += w.torque * NEWTON_METRE + (magnet.pose.translation - com).cross(force);
        }

        // Rapier holds an applied load fixed over its substeps while the positions move
        // underneath it. Fed the raw magnetic load, that acts like a force that lags the
        // motion: anything oscillating in a field gains energy every swing. Working
        // through the substep arithmetic, a step moves a body by `(v + β·f·dt)·dt` with
        // β = (k+1)/2k for k substeps. Choosing the applied load `f` so that
        // `β·f·dt + (1-β)·f_prev·dt_prev` equals the true load times the time between
        // the midpoints of the two steps turns the whole thing into a leapfrog
        // integrator, which is time-reversible and keeps energy where it belongs. For a
        // steady load `f` is simply the load itself, so magnets resting against each
        // other see a constant force, as they should.
        let beta = (SOLVER_ITERATIONS + 1) as f64 / (2 * SOLVER_ITERATIONS) as f64;
        for (a, (force, torque)) in self.assemblies.iter_mut().zip(net) {
            let rb = &mut self.bodies[a.handle];
            if !rb.is_dynamic() {
                continue;
            }
            let shape = |load: DVec3, previous: DVec3| {
                if self.steps == 0 {
                    load / (2.0 * beta)
                } else {
                    (load * 0.5 * (self.last_dt + dt) - (1.0 - beta) * previous * self.last_dt) / (beta * dt)
                }
            };
            a.applied = (shape(force, a.applied.0), shape(torque, a.applied.1));
            rb.reset_forces(false);
            rb.reset_torques(false);
            rb.add_force(to_rapier_vec(a.applied.0), false);
            rb.add_torque(to_rapier_vec(a.applied.1), false);
        }

        // Magnets clamp together with thousands of g; keep contacts as stiff as the step
        // allows so they don't sink into each other.
        self.params.dt = dt;
        let stiffness = (0.25 * SOLVER_ITERATIONS as f64 / dt).clamp(60.0, 2.0e4);
        self.params.contact_softness.natural_frequency = stiffness;
        self.params.static_contact_softness.natural_frequency = stiffness;

        self.pipeline.step(
            to_rapier_vec(self.gravity),
            &self.params,
            &mut self.islands,
            &mut self.broad_phase,
            &mut self.narrow_phase,
            &mut self.bodies,
            &mut self.colliders,
            &mut self.impulse_joints,
            &mut self.multibody_joints,
            &mut self.soft_bodies,
            &mut self.ccd,
            &(),
            &(),
        );
        self.time += dt;
        self.last_dt = dt;
        self.steps += 1;
        dt
    }

    /// Step until at least `duration` simulated seconds have passed. Steps are never cut
    /// short to land exactly on the mark, so this may overshoot by part of a step.
    pub fn advance(&mut self, duration: f64) {
        let end = self.time + duration;
        while self.time < end {
            self.step(MAX_DT);
        }
    }
}

impl SimWorld {
    /// Quadratic air drag, `F = ½ρC_d·A·v²`, applied through the solver's (implicit,
    /// unconditionally stable) damping with a coefficient that follows the speed. For
    /// spinning, the parts of a body moving fastest are at its rim, so the drag torque is
    /// taken as that of a tenth of its frontal area moving at rim speed: a rough figure,
    /// but air is a small effect next to bearing friction at these sizes.
    fn apply_air_drag(&mut self) {
        const RHO_AIR: f64 = 1.2e-3; // g/cm³
        const DRAG_COEFFICIENT: f64 = 1.0;
        for a in &self.assemblies {
            let rb = &mut self.bodies[a.handle];
            if !rb.is_dynamic() {
                continue;
            }
            let mass = rb.mass().max(1e-9);
            let inertia = {
                let i = rb.mass_properties().local_mprops.principal_inertia();
                ((i.x + i.y + i.z) / 3.0).max(1e-12)
            };
            let (v, w) = (from_rapier_vec(rb.linvel()).length(), from_rapier_vec(rb.angvel()).length());
            let k = 0.5 * RHO_AIR * DRAG_COEFFICIENT * a.area;
            rb.set_linear_damping(k * v / mass);
            rb.set_angular_damping(0.1 * k * a.radius.powi(3) * w / inertia);
        }
    }
}

/// A shape with a hole can't be one convex piece: build it from convex wedges going
/// round its axis (local Z).
fn holed_collider(shape: &Shape) -> rp::SharedShape {
    const SEGMENTS: usize = 24;
    let mut parts = Vec::with_capacity(SEGMENTS);
    for k in 0..SEGMENTS {
        let (u0, u1) = (
            std::f64::consts::TAU * k as f64 / SEGMENTS as f64,
            std::f64::consts::TAU * (k + 1) as f64 / SEGMENTS as f64,
        );
        let mut points = Vec::new();
        for u in [u0, u1] {
            let (s, c) = u.sin_cos();
            match *shape {
                Shape::Ring { inner_radius, outer_radius, height } => {
                    for r in [inner_radius, outer_radius] {
                        for z in [-0.5 * height, 0.5 * height] {
                            points.push(rp::Vector::new(r * c, r * s, z));
                        }
                    }
                }
                Shape::Torus { major_radius, minor_radius } => {
                    for i in 0..12 {
                        let v = std::f64::consts::TAU * i as f64 / 12.0;
                        // Circumscribe the tube's 12-gon so the collider isn't undersized.
                        let a = minor_radius / (std::f64::consts::PI / 12.0).cos();
                        let rho = major_radius + a * v.cos();
                        points.push(rp::Vector::new(rho * c, rho * s, a * v.sin()));
                    }
                }
                _ => unreachable!("only shapes with holes are built from wedges"),
            }
        }
        if let Some(hull) = rp::SharedShape::convex_hull(&points) {
            parts.push((rp::Pose::identity(), hull));
        }
    }
    rp::SharedShape::compound(parts)
}

/// An arc segment curves, so it can't be one convex piece either: build it from convex
/// wedges no wider than 7.5°, their outer faces pushed out to circumscribe the arc.
fn arc_collider(inner_radius: f64, outer_radius: f64, height: f64, angle: f64) -> rp::SharedShape {
    let segments = (angle / 7.5f64.to_radians()).ceil().max(1.0) as usize;
    let step = angle / segments as f64;
    let outer = outer_radius / (0.5 * step).cos();
    let c = crate::shape::arc_centroid(inner_radius, outer_radius, angle);
    let mut parts = Vec::with_capacity(segments);
    for k in 0..segments {
        let mut points = Vec::with_capacity(8);
        for u in [-0.5 * angle + k as f64 * step, -0.5 * angle + (k + 1) as f64 * step] {
            let (s, cs) = u.sin_cos();
            for r in [inner_radius, outer] {
                for z in [-0.5 * height, 0.5 * height] {
                    points.push(rp::Vector::new(r * cs - c, r * s, z));
                }
            }
        }
        if let Some(hull) = rp::SharedShape::convex_hull(&points) {
            parts.push((rp::Pose::identity(), hull));
        }
    }
    rp::SharedShape::compound(parts)
}

fn compose(a: &Pose, b: &Pose) -> Pose {
    Pose::new(a.to_world_point(b.translation), (a.rotation * b.rotation).normalize())
}

fn inverse(p: &Pose) -> Pose {
    let rotation = p.rotation.inverse();
    Pose::new(rotation * -p.translation, rotation)
}

/// `pose` expressed in the frame of `parent`.
fn relative(parent: &Pose, pose: &Pose) -> Pose {
    compose(&inverse(parent), pose)
}

// Rapier uses a newer glam than the rest of the workspace, so convert by component.
fn to_rapier_vec(v: DVec3) -> rp::Vector {
    rp::Vector::new(v.x, v.y, v.z)
}

fn from_rapier_vec(v: rp::Vector) -> DVec3 {
    DVec3::new(v.x, v.y, v.z)
}

fn to_rapier(p: &Pose) -> rp::Pose {
    let r = p.rotation;
    rp::Pose::from_parts(to_rapier_vec(p.translation), rp::Rotation::from_xyzw(r.x, r.y, r.z, r.w))
}

fn from_rapier(p: &rp::Pose) -> Pose {
    let r = p.rotation;
    Pose::new(from_rapier_vec(p.translation), DQuat::from_xyzw(r.x, r.y, r.z, r.w))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NDFEB_N42_BR as BR;
    use glam::Vec3Swizzles;

    fn body(shape: Shape, at: DVec3, j: DVec3, group: usize) -> BodySpec {
        BodySpec {
            pose: Pose::new(at, DQuat::IDENTITY),
            shape: BodyShape::Solid(shape),
            polarization: j,
            density: 7.5,
            friction: 0.4,
            restitution: 0.1,
            immovable: false,
            group,
        }
    }

    fn cube(at: DVec3, j: DVec3, group: usize) -> BodySpec {
        body(Shape::Cuboid { size: DVec3::splat(1.0) }, at, j, group)
    }

    fn hinge(body: usize, anchor: DVec3, axis: DVec3) -> JointSpec {
        JointSpec { kind: JointKind::Hinge, anchor, axis, body, base: None, damping: 0.0, dry_friction: 0.0, limits: None, drive: None }
    }

    #[test]
    fn attracting_magnets_snap_together_and_stay_put() {
        let specs = [cube(DVec3::X * -1.5, DVec3::X * BR, 0), cube(DVec3::X * 1.5, DVec3::X * BR, 1)];
        let mut world = SimWorld::new(&specs, &[], DVec3::ZERO);
        world.advance(1.0);
        let (a, b) = (world.body_pose(0).translation, world.body_pose(1).translation);
        let gap = (b - a).length();
        assert!((gap - 1.0).abs() < 0.03, "centres should end one cube apart, got {gap}");
        // Equal masses pulled by equal and opposite forces: the midpoint doesn't move.
        assert!((a + b).length() < 1e-3, "{a:?} {b:?}");
        let (v, w) = world.body_velocity(0);
        assert!(v.length() < 0.2 && w.length() < 0.2, "should have come to rest: {v:?} {w:?}");
    }

    #[test]
    fn repelling_magnets_fly_apart() {
        let specs = [cube(DVec3::X * -0.8, DVec3::X * BR, 0), cube(DVec3::X * 0.8, -DVec3::X * BR, 1)];
        let mut world = SimWorld::new(&specs, &[], DVec3::ZERO);
        world.advance(0.05);
        let gap = world.body_pose(1).translation.x - world.body_pose(0).translation.x;
        assert!(gap > 3.0, "{gap}");
    }

    #[test]
    fn glued_bodies_move_as_one_and_feel_no_mutual_force() {
        // Two repelling magnets glued to a wooden plate: nothing should move at all.
        let mut plate = body(Shape::Cuboid { size: DVec3::new(6.0, 0.4, 2.0) }, DVec3::Y * -0.7, DVec3::ZERO, 0);
        plate.density = 0.6;
        let specs = [plate, cube(DVec3::X * -0.6, DVec3::X * BR, 0), cube(DVec3::X * 0.6, -DVec3::X * BR, 0)];
        let mut world = SimWorld::new(&specs, &[], DVec3::ZERO);
        assert_eq!(world.interacting_pairs(), 0);
        world.advance(0.1);
        for (i, s) in specs.iter().enumerate() {
            assert!((world.body_pose(i).translation - s.pose.translation).length() < 1e-9);
        }
    }

    #[test]
    fn immovable_bodies_never_move() {
        let mut anchor = cube(DVec3::ZERO, DVec3::X * BR, 0);
        anchor.immovable = true;
        let specs = [anchor, cube(DVec3::X * 2.5, DVec3::X * BR, 1)];
        let mut world = SimWorld::new(&specs, &[], GRAVITY);
        world.advance(0.3);
        assert_eq!(world.body_pose(0).translation, DVec3::ZERO);
        // The free magnet was pulled in against gravity and is hanging on.
        let p = world.body_pose(1).translation;
        assert!((p.x - 1.0).abs() < 0.05 && p.y.abs() < 0.3, "{p:?}");
    }

    #[test]
    fn free_bodies_fall_and_land_on_the_ground() {
        let ground = BodySpec {
            pose: Pose::default(),
            shape: BodyShape::Ground,
            polarization: DVec3::ZERO,
            density: 1.0,
            friction: 0.5,
            restitution: 0.0,
            immovable: true,
            group: 0,
        };
        let mut world = SimWorld::new(&[ground, cube(DVec3::Y * 3.0, DVec3::ZERO, 1)], &[], GRAVITY);
        world.advance(0.05);
        // Free fall: y = y0 - g t²/2.
        let expect = 3.0 - 0.5 * 980.665 * world.time() * world.time();
        assert!((world.body_pose(1).translation.y - expect).abs() < 0.02);
        world.advance(1.0);
        assert!((world.body_pose(1).translation.y - 0.5).abs() < 0.02, "{:?}", world.body_pose(1));
    }

    #[test]
    fn hinged_magnet_turns_like_a_compass_needle() {
        // A needle pivoted at its centre, pointing across the field of a big fixed magnet.
        let mut big = body(Shape::Cuboid { size: DVec3::new(4.0, 1.0, 1.0) }, DVec3::X * -6.0, DVec3::X * BR, 0);
        big.immovable = true;
        let mut needle = body(Shape::Cuboid { size: DVec3::new(2.0, 0.3, 0.3) }, DVec3::ZERO, DVec3::X * BR, 1);
        needle.pose.rotation = DQuat::from_rotation_y(1.4); // far from aligned
        let mut pivot = hinge(1, DVec3::ZERO, DVec3::Y);
        pivot.damping = 2.0e-5;
        let mut world = SimWorld::new(&[big, needle], &[pivot], GRAVITY);
        world.advance(3.0);
        let pose = world.body_pose(1);
        assert!(pose.translation.length() < 0.02, "the pivot must hold: {:?}", pose.translation);
        let north = pose.rotation * DVec3::X;
        assert!(north.x > 0.995, "needle should settle along the field, got {north:?}");
        assert!(north.y.abs() < 0.01, "and stay in the hinge plane");
    }

    #[test]
    fn frictionless_hinge_keeps_its_energy() {
        // The same needle with no bearing friction must keep swinging just as hard:
        // the integrator may neither damp the motion nor pump it up.
        let mut big = body(Shape::Cuboid { size: DVec3::new(4.0, 1.0, 1.0) }, DVec3::X * -6.0, DVec3::X * BR, 0);
        big.immovable = true;
        let mut needle = body(Shape::Cuboid { size: DVec3::new(2.0, 0.3, 0.3) }, DVec3::ZERO, DVec3::X * BR, 1);
        needle.pose.rotation = DQuat::from_rotation_y(1.4);
        let mut world = SimWorld::new(&[big, needle], &[hinge(1, DVec3::ZERO, DVec3::Y)], DVec3::ZERO);
        let peak_speed = |world: &mut SimWorld, duration: f64| {
            let (end, mut peak) = (world.time() + duration, 0.0f64);
            while world.time() < end {
                world.step(1.0);
                peak = peak.max(world.body_velocity(1).1.length());
            }
            peak
        };
        let early = peak_speed(&mut world, 0.5);
        world.advance(4.0);
        let late = peak_speed(&mut world, 0.5);
        assert!(early > 10.0, "{early}");
        assert!((late / early - 1.0).abs() < 0.03, "peak speed went from {early} to {late} rad/s");
    }

    #[test]
    fn dry_friction_stops_a_spinning_rotor_at_the_rate_it_should() {
        // A disc spun up on a bearing with only dry friction decelerates uniformly:
        // α = τ / I, so it stops after t = ω₀·I / τ.
        let mut disc = body(Shape::Cylinder { radius: 2.0, height: 0.5 }, DVec3::ZERO, DVec3::ZERO, 0);
        disc.pose.rotation = DQuat::from_rotation_x(-std::f64::consts::FRAC_PI_2);
        let mut bearing = hinge(0, DVec3::ZERO, DVec3::Y);
        bearing.dry_friction = 1.0e-4;
        let mut world = SimWorld::new(&[disc], &[bearing], GRAVITY);
        let rb = &mut world.bodies[world.assemblies[0].handle];
        rb.set_angvel(rp::Vector::new(0.0, 10.0, 0.0), true);
        let mass_kg = 7.5 * std::f64::consts::PI * 4.0 * 0.5 / 1000.0;
        let inertia = 0.5 * mass_kg * 0.02f64.powi(2); // kg·m²
        let stop = 10.0 * inertia / 1.0e-4;
        world.advance(0.5 * stop);
        let w = world.body_velocity(0).1.y;
        assert!((w - 5.0).abs() < 0.15, "halfway to the stop it should be at half speed, got {w}");
        world.advance(0.6 * stop);
        assert!(world.body_velocity(0).1.length() < 1e-3, "and then stop dead");
        // Stiction: a torque below the friction doesn't start it.
        let rb = &mut world.bodies[world.assemblies[0].handle];
        rb.add_torque(rp::Vector::new(0.0, 0.5e-4 * NEWTON_METRE, 0.0), true);
        world.step(MAX_DT);
        world.advance(0.2);
        assert!(world.body_velocity(0).1.length() < 1e-3);
    }

    #[test]
    fn air_drag_slows_a_falling_body_toward_terminal_velocity() {
        let ball = body(Shape::Sphere { radius: 1.0 }, DVec3::ZERO, DVec3::ZERO, 0);
        let mut light = ball.clone();
        light.density = 0.02; // a polystyrene ball
        for (spec, drag) in [(light.clone(), false), (light, true)] {
            let mut world = SimWorld::new(&[spec], &[], GRAVITY);
            world.set_air_drag(drag);
            world.advance(1.0);
            let v = -world.body_velocity(0).0.y;
            // Terminal velocity: m g = ½ ρ Cd π r² v².
            let terminal = (2.0 * 0.02 * 4.0 / 3.0 * std::f64::consts::PI * 980.665 / (1.2e-3 * std::f64::consts::PI)).sqrt();
            if drag {
                assert!(v < terminal * 1.02 && v > 0.8 * terminal, "{v} vs terminal {terminal}");
            } else {
                assert!((v - 980.665 * world.time()).abs() < 5.0, "{v}");
            }
        }
    }

    #[test]
    fn a_ball_drops_through_a_donut_but_lands_on_its_rim() {
        let mut donut = body(Shape::Ring { inner_radius: 1.0, outer_radius: 2.0, height: 0.5 }, DVec3::ZERO, DVec3::ZERO, 0);
        donut.immovable = true;
        donut.pose.rotation = DQuat::from_rotation_x(-std::f64::consts::FRAC_PI_2); // lying flat
        let through = body(Shape::Sphere { radius: 0.4 }, DVec3::Y * 2.0, DVec3::ZERO, 1);
        let onto = body(Shape::Sphere { radius: 0.4 }, DVec3::new(1.5, 2.0, 0.0), DVec3::ZERO, 2);
        let mut world = SimWorld::new(&[donut, through, onto], &[], GRAVITY);
        world.advance(0.6);
        assert!(world.body_pose(1).translation.y < -0.5, "{:?}", world.body_pose(1).translation);
        let rest = world.body_pose(2).translation;
        assert!((rest.y - 0.65).abs() < 0.08, "should rest on the rim: {rest:?}");
    }

    #[test]
    fn slider_only_moves_along_its_axis_and_respects_limits() {
        let mut pull = cube(DVec3::new(4.0, 0.0, 1.5), DVec3::X * BR, 0);
        pull.immovable = true;
        let rail = JointSpec {
            kind: JointKind::Slider,
            anchor: DVec3::ZERO,
            axis: DVec3::X,
            body: 1,
            base: None,
            damping: 0.0,
            dry_friction: 0.0,
            limits: Some([-1.0, 1.0]),
            drive: None,
        };
        let mut world = SimWorld::new(&[pull, cube(DVec3::ZERO, DVec3::X * BR, 1)], &[rail], GRAVITY);
        world.advance(1.0);
        let pose = world.body_pose(1);
        assert!(pose.translation.x > 0.9 && pose.translation.x < 1.05, "{:?}", pose.translation);
        assert!(pose.translation.yz().length() < 0.02, "{:?}", pose.translation);
        assert!(pose.rotation.angle_between(DQuat::IDENTITY) < 0.02);
    }

    #[test]
    fn driven_hinge_reaches_its_speed_and_a_joint_can_ride_on_another_body() {
        // A carriage on a rail, carrying a motorised rotor.
        let carriage = body(Shape::Cuboid { size: DVec3::new(2.0, 0.5, 2.0) }, DVec3::ZERO, DVec3::ZERO, 0);
        let rotor = body(Shape::Cylinder { radius: 1.0, height: 0.4 }, DVec3::Y * 1.0, DVec3::ZERO, 1);
        let rail = JointSpec {
            kind: JointKind::Slider,
            anchor: DVec3::ZERO,
            axis: DVec3::X,
            body: 0,
            base: None,
            damping: 0.0,
            dry_friction: 0.0,
            limits: None,
            drive: Some(Drive { speed: 5.0, max_effort: 1.0 }),
        };
        let mut spin = hinge(1, DVec3::Y * 1.0, DVec3::Y);
        spin.base = Some(0);
        spin.drive = Some(Drive { speed: 20.0, max_effort: 0.01 });
        let mut world = SimWorld::new(&[carriage, rotor], &[rail, spin], GRAVITY);
        world.advance(1.0);
        let (v, w) = world.body_velocity(1);
        assert!((w.y - 20.0).abs() < 0.5, "{w:?}");
        assert!((v.x - 5.0).abs() < 0.2, "{v:?}");
        // The rotor's bearing travelled with the carriage.
        let carried = world.joint_motion(1).translation;
        assert!((carried - world.body_pose(0).translation).length() < 1e-6);
        assert!((world.body_pose(1).translation - world.body_pose(0).translation - DVec3::Y).length() < 0.02);
    }

    #[test]
    fn rotor_ring_settles_facing_a_fixed_magnet() {
        // Four magnets glued round a wooden disc on a bearing; a fixed magnet off to one
        // side makes the rotor swing round until a magnet faces it, and the bearing's
        // friction brings it to rest there.
        let mut specs = vec![body(Shape::Cylinder { radius: 2.5, height: 0.4 }, DVec3::ZERO, DVec3::ZERO, 0)];
        specs[0].pose.rotation = DQuat::from_rotation_x(-std::f64::consts::FRAC_PI_2); // lie flat
        specs[0].density = 0.6;
        for k in 0..4 {
            let angle = std::f64::consts::FRAC_PI_2 * k as f64 + 0.5;
            let dir = DVec3::new(angle.cos(), 0.0, angle.sin());
            let mut m = cube(dir * 2.0 + DVec3::Y * 0.7, DVec3::X * BR, 0);
            m.pose.rotation = DQuat::from_rotation_arc(DVec3::X, dir); // north outward
            specs.push(m);
        }
        let mut stator = cube(DVec3::new(4.5, 0.7, 0.0), DVec3::X * BR, 1); // south pole faces the rotor
        stator.immovable = true;
        specs.push(stator);
        let mut bearing = hinge(0, DVec3::ZERO, DVec3::Y);
        bearing.damping = 1.0e-4;
        let mut world = SimWorld::new(&specs, &[bearing], GRAVITY);
        assert_eq!(world.interacting_pairs(), 4);
        world.advance(4.0);
        // One of the rotor magnets has lined up with the stator.
        let best = (1..5).map(|i| world.body_pose(i).translation.xz().normalize().x).fold(f64::MIN, f64::max);
        assert!(best > 0.995, "{best}");
        assert!(world.body_pose(0).translation.length() < 0.02);
        assert!(world.body_velocity(0).1.length() < 0.5);
    }
}
