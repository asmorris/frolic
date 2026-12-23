//! Mouse / keyboard interaction with magnets, objects and pivots.
//!
//! * Click a body to select it, or its whole group if it is in one; double-click picks
//!   out just that member. ⌘/Ctrl-click adds to (or removes from) the selection;
//!   ⌘/Ctrl-drag on empty space draws a box that selects what's inside.
//! * Drag a selected body to move the whole selection horizontally; Shift: vertically;
//!   Alt/Option: rotate it about the body under the cursor. Whatever is glued to, or
//!   rides on a pivot of, a moving body comes along; what it is glued *to* stays put.
//! * With surface snapping on, a dragged body sits flush on any object under the
//!   cursor, and is glued to it when dropped (if glue-on-snap is on). With grid snapping
//!   on (G), the body's edges land on grid lines and rotations go in 15° steps.
//! * ⌘G groups the selection, ⇧⌘G ungroups it, ⌘D duplicates it (as a structure: glue,
//!   pivots and groups among the copies are kept).
//! * Drag empty space: orbit.  Right/middle-drag or Shift+drag empty space: pan.
//! * Click empty space: deselect.
//!
//! While the simulation is playing or paused, bodies can be selected but not edited.

use crate::bodies::{dependents, pick_shape, touches, Group, Joint, Physical, SceneObject, SolidBody};
use crate::camera::OrbitCamera;
use crate::magnets::{pose_of, ray_hit, MagnetBody, NameCounter, Selection};
use crate::persistence::Toasts;
use crate::sim::SimState;
use crate::ui::UiState;
use bevy::ecs::system::SystemParam;
use bevy::input::mouse::AccumulatedMouseMotion;
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use frolic_core::{BodyShape, Shape};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

pub struct InteractionPlugin;

impl Plugin for InteractionPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<DragState>()
            .init_resource::<EditSettings>()
            .add_event::<EditCommand>()
            .add_systems(Update, (pointer_input, keyboard_shortcuts, edit_commands).chain());
    }
}

/// Step for rotations while grid snapping is on.
pub const ANGLE_STEP_DEG: f32 = 15.0;
const DOUBLE_CLICK: Duration = Duration::from_millis(350);

#[derive(Resource, Clone, Debug, PartialEq)]
pub struct EditSettings {
    /// Dragged bodies line up with the grid, and rotations go in fixed steps.
    pub snap_to_grid: bool,
    /// Grid spacing in cm. The floor grid is drawn at 1 cm.
    pub grid: f32,
    /// Dragged bodies sit flush on objects under the cursor.
    pub snap_to_surfaces: bool,
    /// A body dropped onto an object is glued to it.
    pub glue_on_snap: bool,
}

impl Default for EditSettings {
    fn default() -> Self {
        Self { snap_to_grid: false, grid: 1.0, snap_to_surfaces: true, glue_on_snap: true }
    }
}

/// Edits on the selection that the panel and keyboard both trigger.
#[derive(Event, Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditCommand {
    Duplicate,
    Group,
    Ungroup,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum DragMode {
    #[default]
    None,
    /// The press started over the UI, or was a ⌘-click; ignore it in the 3D view.
    Ui,
    Orbit,
    Pan,
    Move {
        entity: Entity,
        plane_point: Vec3,
        plane_normal: Vec3,
        grab_offset: Vec3,
        vertical: bool,
    },
    Rotate {
        entity: Entity,
    },
    /// Rubber-band selection from this screen point.
    Box {
        start: Vec2,
    },
}

#[derive(Resource, Default, Debug)]
pub struct DragState {
    pub mode: DragMode,
    moved: f32,
    /// Everything that moves with the current drag.
    moving: Vec<Entity>,
    /// The object the dragged body is currently snapped onto.
    snapped_to: Option<Entity>,
    cursor: Vec2,
    /// Rotation not yet applied while rotating in steps (yaw, tilt), in radians.
    rotation_owed: Vec2,
    /// The last body pressed, and when, to recognise double-clicks.
    last_press: Option<(Entity, Duration)>,
    /// The current press is the second of a double-click.
    double: bool,
}

impl DragState {
    /// True while bodies are being moved or rotated.
    pub fn is_manipulating(&self) -> bool {
        matches!(self.mode, DragMode::Move { .. } | DragMode::Rotate { .. })
    }

    /// The rubber band being drawn, as two screen corners.
    pub fn box_rect(&self) -> Option<(Vec2, Vec2)> {
        match self.mode {
            DragMode::Box { start } => Some((start, self.cursor)),
            _ => None,
        }
    }
}

/// The bodies and pivots of the scene, with what's needed to move them together.
#[derive(SystemParam)]
pub struct Bodies<'w, 's> {
    bodies: Query<'w, 's, (Entity, Option<&'static MagnetBody>, Option<&'static SolidBody>, &'static mut Physical)>,
    joints: Query<'w, 's, (Entity, &'static Joint)>,
    groups: Query<'w, 's, (Entity, &'static Group)>,
    transforms: Query<'w, 's, &'static mut Transform, SceneObject>,
}

/// A point on an object's surface under the cursor.
struct SurfaceHit {
    entity: Entity,
    point: Vec3,
    normal: Vec3,
    is_ground: bool,
}

impl Bodies<'_, '_> {
    /// Everything that moves when `roots` are dragged.
    fn moving(&self, roots: impl IntoIterator<Item = Entity>) -> HashSet<Entity> {
        let glue: Vec<_> = self.bodies.iter().map(|(e, _, _, p)| (e, p.glued_to)).collect();
        let joints: Vec<_> = self.joints.iter().map(|(e, j)| (e, j.body, j.base)).collect();
        dependents(roots, &glue, &joints)
    }

    /// `e` and everything in its group.
    fn group_members(&self, e: Entity) -> Vec<Entity> {
        match self.groups.get(e).ok().and_then(|(_, g)| g.0.clone()) {
            Some(name) => self.groups.iter().filter(|(_, g)| g.0.as_deref() == Some(&name)).map(|(m, _)| m).collect(),
            None => vec![e],
        }
    }

    fn translate(&mut self, set: &[Entity], delta: Vec3) {
        if delta == Vec3::ZERO {
            return;
        }
        for e in set {
            if let Ok(mut t) = self.transforms.get_mut(*e) {
                t.translation += delta;
            }
        }
    }

    /// Rotate `set` as one piece about `pivot`.
    fn rotate(&mut self, set: &[Entity], pivot: Vec3, q: Quat) {
        for e in set {
            if let Ok(mut t) = self.transforms.get_mut(*e) {
                t.translation = pivot + q * (t.translation - pivot);
                t.rotation = (q * t.rotation).normalize();
            }
        }
    }

    fn shape(&self, e: Entity) -> Option<Shape> {
        self.bodies.get(e).ok().and_then(|(_, m, s, _)| pick_shape(m, s))
    }

    /// The nearest body under a ray: `(entity, hit point, body position)`. The infinite
    /// ground is not pickable, so that it never gets in the way of orbiting.
    fn pick(&self, ray: Ray3d) -> Option<(Entity, Vec3, Vec3)> {
        self.bodies
            .iter()
            .filter_map(|(e, magnet, solid, _)| {
                let shape = pick_shape(magnet, solid)?;
                let t = self.transforms.get(e).ok()?;
                ray_hit(&shape, t, ray.origin, *ray.direction).map(|d| (e, d, t.translation))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(e, d, pos)| (e, ray.origin + *ray.direction * d, pos))
    }

    /// The nearest object surface (not a magnet) under a ray, skipping `exclude`.
    fn surface(&self, ray: Ray3d, exclude: &HashSet<Entity>) -> Option<SurfaceHit> {
        let dir = *ray.direction;
        self.bodies
            .iter()
            .filter(|(e, _, solid, _)| solid.is_some() && !exclude.contains(e))
            .filter_map(|(e, _, solid, _)| {
                let solid = solid?;
                let t = self.transforms.get(e).ok()?;
                match solid.shape {
                    BodyShape::Solid(shape) => {
                        let d = ray_hit(&shape, t, ray.origin, dir)?;
                        let point = ray.origin + dir * d;
                        let local = pose_of(t).to_local_point(point.as_dvec3());
                        let normal = t.rotation * shape.normal(local).as_vec3();
                        Some((d, SurfaceHit { entity: e, point, normal, is_ground: false }))
                    }
                    BodyShape::Ground => {
                        let n = t.rotation * Vec3::Y;
                        let denom = dir.dot(n);
                        if denom >= -1e-4 {
                            return None; // looking at it from below, or edge-on
                        }
                        let d = (t.translation - ray.origin).dot(n) / denom;
                        (d > 0.0).then(|| (d, SurfaceHit { entity: e, point: ray.origin + dir * d, normal: n, is_ground: true }))
                    }
                }
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, hit)| hit)
    }
}

/// Half the size of a body's world-space bounding box.
fn world_half_extents(shape: &Shape, rotation: Quat) -> Vec3 {
    let h = shape.half_extents().as_vec3();
    let m = Mat3::from_quat(rotation);
    m.x_axis.abs() * h.x + m.y_axis.abs() * h.y + m.z_axis.abs() * h.z
}

/// Move `centre` so that, along each axis in `axes`, the low edge of a box of half-size
/// `half` around it sits on a grid line. A 1 × 1 cm cube then fills exactly one cell.
fn snap_edges(centre: Vec3, half: Vec3, grid: f32, axes: [bool; 3]) -> Vec3 {
    let mut c = centre;
    for i in 0..3 {
        if axes[i] {
            c[i] = ((c[i] - half[i]) / grid).round() * grid + half[i];
        }
    }
    c
}

#[allow(clippy::too_many_arguments)]
pub fn pointer_input(
    buttons: Res<ButtonInput<MouseButton>>,
    keys: Res<ButtonInput<KeyCode>>,
    motion: Res<AccumulatedMouseMotion>,
    ui: Res<UiState>,
    edit: Res<EditSettings>,
    sim: Res<SimState>,
    time: Res<Time>,
    windows: Query<&Window, With<PrimaryWindow>>,
    cameras: Query<(&Camera, &GlobalTransform), With<OrbitCamera>>,
    mut drag: ResMut<DragState>,
    mut selection: ResMut<Selection>,
    mut toasts: ResMut<Toasts>,
    mut bodies: Bodies,
) {
    let Ok(window) = windows.single() else { return };
    let Ok((camera, cam_tf)) = cameras.single() else { return };
    let cursor = window.cursor_position();
    if let Some(c) = cursor {
        drag.cursor = c;
    }
    let ray = cursor.and_then(|c| camera.viewport_to_world(cam_tf, c).ok());
    let shift = keys.any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight]);
    let alt = keys.any_pressed([KeyCode::AltLeft, KeyCode::AltRight]);
    let cmd = keys.any_pressed([KeyCode::SuperLeft, KeyCode::SuperRight, KeyCode::ControlLeft, KeyCode::ControlRight]);
    let editable = !sim.is_active();
    let now = time.elapsed();
    selection.retain(|e| bodies.transforms.contains(*e));

    // --- Press ---------------------------------------------------------------------
    if buttons.just_pressed(MouseButton::Left) && drag.mode == DragMode::None {
        drag.moved = 0.0;
        drag.snapped_to = None;
        drag.rotation_owed = Vec2::ZERO;
        let hit = if ui.pointer_over { None } else { ray.and_then(|ray| bodies.pick(ray)) };
        drag.double = hit.is_some_and(|(e, ..)| drag.last_press.is_some_and(|(last, at)| last == e && now - at < DOUBLE_CLICK));
        drag.last_press = hit.map(|(e, ..)| (e, now));
        // A double-click picks out one member of a group; otherwise groups act as one.
        let members = |e: Entity, double: bool| if double { vec![e] } else { bodies.group_members(e) };
        drag.mode = if ui.pointer_over {
            DragMode::Ui
        } else {
            match hit {
                Some((entity, _, _)) if cmd => {
                    let group = members(entity, drag.double);
                    if selection.contains(entity) {
                        selection.retain(|e| !group.contains(e));
                    } else {
                        for m in group {
                            selection.add(m);
                        }
                        selection.add(entity);
                    }
                    DragMode::Ui
                }
                Some((entity, point, pos)) => {
                    if drag.double {
                        selection.set(Some(entity));
                    } else if !selection.contains(entity) {
                        // Pressing on something unselected selects it (and its group).
                        selection.clear();
                        for m in members(entity, false) {
                            selection.add(m);
                        }
                        selection.add(entity);
                    } else {
                        // Pressing on something selected drags the whole selection.
                        selection.add(entity); // make it the primary
                    }
                    if !editable {
                        // Selecting is fine while the simulation runs; moving is not.
                        if shift { DragMode::Pan } else { DragMode::Orbit }
                    } else {
                        drag.moving = bodies.moving(selection.entities().iter().copied()).into_iter().collect();
                        if alt {
                            DragMode::Rotate { entity }
                        } else if shift {
                            // Vertical plane through the grab point, facing the camera.
                            let fwd = cam_tf.forward().as_vec3();
                            let normal = Vec3::new(fwd.x, 0.0, fwd.z).normalize_or(Vec3::Z);
                            DragMode::Move { entity, plane_point: point, plane_normal: normal, grab_offset: point - pos, vertical: true }
                        } else {
                            DragMode::Move { entity, plane_point: point, plane_normal: Vec3::Y, grab_offset: point - pos, vertical: false }
                        }
                    }
                }
                None if cmd => DragMode::Box { start: drag.cursor },
                None if shift => DragMode::Pan,
                None => DragMode::Orbit,
            }
        };
    }
    if (buttons.just_pressed(MouseButton::Right) || buttons.just_pressed(MouseButton::Middle))
        && drag.mode == DragMode::None
    {
        drag.mode = if ui.pointer_over { DragMode::Ui } else { DragMode::Pan };
    }

    drag.moved += motion.delta.length();

    // --- Drag ----------------------------------------------------------------------
    match drag.mode {
        // Play was pressed mid-drag: let go.
        DragMode::Move { .. } | DragMode::Rotate { .. } if !editable => drag.mode = DragMode::Orbit,
        DragMode::Move { entity, plane_point, plane_normal, grab_offset, vertical } => {
            let Some(ray) = ray else { return };
            let Ok(current) = bodies.transforms.get(entity).copied() else { return };
            let moving: HashSet<Entity> = drag.moving.iter().copied().collect();
            let shape = bodies.shape(entity);
            let half = shape.map_or(Vec3::ZERO, |s| world_half_extents(&s, current.rotation));

            // Snapped placement: the body sits on the surface under the cursor.
            let snapped = if edit.snap_to_surfaces && !vertical && drag.moved > 0.0 {
                bodies.surface(ray, &moving).and_then(|hit| {
                    let down = current.rotation.inverse() * -hit.normal;
                    let lift = shape?.support(down.as_dvec3()) as f32;
                    let mut at = hit.point + hit.normal * lift;
                    if edit.snap_to_grid {
                        // Line up along the surface, then put it back on the surface.
                        let along = [0, 1, 2].map(|i| hit.normal[i].abs() < 0.7);
                        let snapped = snap_edges(at, half, edit.grid, along);
                        at = snapped - hit.normal * (snapped - at).dot(hit.normal);
                    }
                    Some((at, hit))
                })
            } else {
                None
            };
            let target = match &snapped {
                Some((at, _)) => Some(*at),
                None => {
                    let denom = ray.direction.dot(plane_normal);
                    let dist = if denom.abs() > 1e-4 { (plane_point - ray.origin).dot(plane_normal) / denom } else { -1.0 };
                    (dist > 0.0).then(|| {
                        let target = ray.origin + *ray.direction * dist - grab_offset;
                        let mut new = current.translation;
                        if vertical {
                            new.y = target.y;
                        } else {
                            new.x = target.x;
                            new.z = target.z;
                        }
                        if edit.snap_to_grid {
                            new = snap_edges(new, half, edit.grid, [!vertical, vertical, !vertical]);
                        }
                        new
                    })
                }
            };
            // Only gluable objects count as a snap target to glue to (not the ground).
            drag.snapped_to = snapped.as_ref().filter(|(_, hit)| !hit.is_ground).map(|(_, hit)| hit.entity);
            if let Some(target) = target {
                let set = drag.moving.clone();
                bodies.translate(&set, target - current.translation);
            }
        }
        DragMode::Rotate { entity } => {
            let d = motion.delta * 0.01;
            let turn = if edit.snap_to_grid {
                // Apply whole steps only, carrying the remainder.
                let step = ANGLE_STEP_DEG.to_radians();
                drag.rotation_owed += d;
                let steps = (drag.rotation_owed / step).trunc();
                drag.rotation_owed -= steps * step;
                steps * step
            } else {
                d
            };
            if turn != Vec2::ZERO {
                if let Ok(pivot) = bodies.transforms.get(entity).map(|t| t.translation) {
                    let right = cam_tf.right().as_vec3();
                    let q = Quat::from_axis_angle(Vec3::Y, turn.x) * Quat::from_axis_angle(right, turn.y);
                    let set = drag.moving.clone();
                    bodies.rotate(&set, pivot, q);
                }
            }
        }
        _ => {}
    }

    // --- Release -------------------------------------------------------------------
    let any_down = buttons.any_pressed([MouseButton::Left, MouseButton::Right, MouseButton::Middle]);
    if !any_down && drag.mode != DragMode::None {
        let clicked = drag.moved < 3.0;
        match drag.mode {
            DragMode::Orbit if clicked => selection.clear(), // simple click on empty space
            // A plain click on one of several selected things selects just it (or its group).
            DragMode::Move { entity, .. } | DragMode::Rotate { entity } if clicked => {
                selection.clear();
                for m in if drag.double { vec![entity] } else { bodies.group_members(entity) } {
                    selection.add(m);
                }
                selection.add(entity);
            }
            DragMode::Move { entity, .. } => {
                if let (true, Some(target)) = (edit.glue_on_snap, drag.snapped_to) {
                    glue_dropped(&mut bodies, selection.entities(), entity, target, &mut toasts, now);
                }
            }
            DragMode::Box { start } => {
                let (lo, hi) = (start.min(drag.cursor), start.max(drag.cursor));
                // Everything whose centre is inside the box (and their groups), except
                // the infinite ground.
                let inside: Vec<Entity> = bodies
                    .bodies
                    .iter()
                    .map(|(e, ..)| e)
                    .chain(bodies.joints.iter().map(|(e, _)| e))
                    .filter(|e| bodies.bodies.get(*e).map_or(true, |(_, m, s, _)| pick_shape(m, s).is_some()))
                    .filter(|e| {
                        let Ok(t) = bodies.transforms.get(*e) else { return false };
                        camera
                            .world_to_viewport(cam_tf, t.translation)
                            .is_ok_and(|p| p.cmpge(lo).all() && p.cmple(hi).all())
                    })
                    .flat_map(|e| bodies.group_members(e))
                    .collect();
                for e in inside {
                    selection.add(e);
                }
            }
            _ => {}
        }
        drag.mode = DragMode::None;
        drag.snapped_to = None;
        drag.moving.clear();
    }
}

/// Glue a body dropped onto `target` to it, along with any other selected bodies that
/// ended up resting on it too.
fn glue_dropped(bodies: &mut Bodies, selected: &[Entity], grabbed: Entity, target: Entity, toasts: &mut Toasts, now: Duration) {
    let target_shape = bodies.shape(target);
    let Ok(target_t) = bodies.transforms.get(target).copied() else { return };
    let mut glued = Vec::new();
    for &e in selected.iter().filter(|e| **e != target) {
        let (Some(shape), Ok(t)) = (bodies.shape(e), bodies.transforms.get(e).copied()) else { continue };
        if e != grabbed && !touches(&shape, &t, target_shape.as_ref(), &target_t) {
            continue;
        }
        if let Ok((_, magnet, solid, mut physical)) = bodies.bodies.get_mut(e) {
            if physical.glued_to != Some(target) {
                physical.glued_to = Some(target);
                glued.push(magnet.map(|m| m.name.clone()).or(solid.map(|s| s.name.clone())).unwrap_or_default());
            }
        }
    }
    let target_name = bodies.bodies.get(target).ok().and_then(|(_, _, s, _)| s.map(|s| s.name.clone())).unwrap_or_default();
    match glued.as_slice() {
        [] => {}
        [one] => toasts.info(now, format!("Glued {one} to {target_name}")),
        many => toasts.info(now, format!("Glued {} bodies to {target_name}", many.len())),
    }
}

#[allow(clippy::too_many_arguments)]
fn keyboard_shortcuts(
    keys: Res<ButtonInput<KeyCode>>,
    ui: Res<UiState>,
    sim: Res<SimState>,
    time: Res<Time>,
    mut edit: ResMut<EditSettings>,
    mut toasts: ResMut<Toasts>,
    mut selection: ResMut<Selection>,
    mut commands: Commands,
    mut edits: EventWriter<EditCommand>,
    mut bodies: Bodies,
    mut cameras: Query<&mut OrbitCamera>,
) {
    if ui.keyboard {
        return;
    }
    let cmd = keys.any_pressed([KeyCode::SuperLeft, KeyCode::SuperRight, KeyCode::ControlLeft, KeyCode::ControlRight]);
    let shift = keys.any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight]);
    if cmd && keys.just_pressed(KeyCode::KeyA) {
        selection.clear();
        let all: Vec<Entity> = bodies.bodies.iter().map(|(e, ..)| e).collect();
        for e in all {
            selection.add(e);
        }
        return;
    }
    if !cmd && keys.just_pressed(KeyCode::KeyG) {
        edit.snap_to_grid = !edit.snap_to_grid;
        let state = if edit.snap_to_grid { "on" } else { "off" };
        toasts.info(time.elapsed(), format!("Grid snapping {state}"));
        return;
    }
    selection.retain(|e| bodies.transforms.contains(*e));
    if selection.is_empty() {
        return;
    }
    let Some(primary) = selection.primary() else { return };
    let selected: Vec<Entity> = selection.entities().to_vec();

    if keys.just_pressed(KeyCode::Escape) {
        selection.clear();
    } else if keys.just_pressed(KeyCode::KeyF) {
        // Focus on the middle of the selection.
        let points: Vec<Vec3> = selected.iter().filter_map(|e| bodies.transforms.get(*e).ok()).map(|t| t.translation).collect();
        if let Ok(mut cam) = cameras.single_mut() {
            cam.focus = points.iter().sum::<Vec3>() / points.len().max(1) as f32;
        }
    } else if sim.is_active() {
        // The rest are edits.
    } else if keys.any_just_pressed([KeyCode::Delete, KeyCode::Backspace]) {
        for e in selected {
            commands.entity(e).despawn();
        }
        selection.clear();
    } else if keys.any_just_pressed([KeyCode::KeyQ, KeyCode::KeyE]) && !cmd {
        let angle = if keys.just_pressed(KeyCode::KeyQ) { ANGLE_STEP_DEG } else { -ANGLE_STEP_DEG };
        let set: Vec<Entity> = bodies.moving(selected).into_iter().collect();
        if let Ok(pivot) = bodies.transforms.get(primary).map(|t| t.translation) {
            bodies.rotate(&set, pivot, Quat::from_rotation_y(angle.to_radians()));
        }
    } else if cmd && keys.just_pressed(KeyCode::KeyD) {
        edits.write(EditCommand::Duplicate);
    } else if cmd && keys.just_pressed(KeyCode::KeyG) {
        edits.write(if shift { EditCommand::Ungroup } else { EditCommand::Group });
    }
}

#[allow(clippy::too_many_arguments)]
fn edit_commands(
    mut events: EventReader<EditCommand>,
    mut commands: Commands,
    mut names: ResMut<NameCounter>,
    mut selection: ResMut<Selection>,
    mut toasts: ResMut<Toasts>,
    sim: Res<SimState>,
    time: Res<Time>,
    bodies: Bodies,
) {
    for event in events.read() {
        if sim.is_active() || selection.is_empty() {
            continue;
        }
        let selected = selection.entities().to_vec();
        match event {
            EditCommand::Duplicate => {
                let copies = duplicate_set(&mut commands, &mut names, &bodies, &selected);
                selection.clear();
                for c in copies {
                    selection.add(c);
                }
            }
            EditCommand::Group => {
                let name = names.next("Group");
                for e in &selected {
                    commands.entity(*e).insert(Group(Some(name.clone())));
                }
                toasts.info(time.elapsed(), format!("Grouped {} as {name}: click any of them to select them all", selected.len()));
            }
            EditCommand::Ungroup => {
                for e in &selected {
                    commands.entity(*e).insert(Group(None));
                }
                toasts.info(time.elapsed(), "Ungrouped");
            }
        }
    }
}

fn copy_name(names: &mut NameCounter, name: &str, fallback: &str) -> String {
    let base = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ');
    names.next(if base.is_empty() { fallback } else { base })
}

/// Copy a set of bodies and pivots as one structure, placed beside the original. Pivots
/// that hold selected bodies come along even if not selected themselves. Glue and pivot
/// links between copied things point at the copies; links to things outside the set
/// stay as they were. Copied groups become new groups. Returns the copies.
fn duplicate_set(commands: &mut Commands, names: &mut NameCounter, bodies: &Bodies, selected: &[Entity]) -> Vec<Entity> {
    let mut set: Vec<Entity> = selected.to_vec();
    let inside = |e: Option<Entity>, set: &[Entity]| e.is_none_or(|e| set.contains(&e));
    for (j, joint) in bodies.joints.iter() {
        if !set.contains(&j) && joint.body.is_some() && inside(joint.body, &set) && inside(joint.base, &set) {
            set.push(j);
        }
    }

    // Offset the copy along +Z by the depth of the whole structure.
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for e in &set {
        let Ok(t) = bodies.transforms.get(*e) else { continue };
        let half = bodies.shape(*e).map_or(Vec3::ZERO, |s| world_half_extents(&s, t.rotation));
        lo = lo.min(t.translation - half);
        hi = hi.max(t.translation + half);
    }
    let offset = Vec3::Z * if lo.z <= hi.z { hi.z - lo.z + 0.5 } else { 2.0 };

    let map: HashMap<Entity, Entity> = set.iter().map(|e| (*e, commands.spawn_empty().id())).collect();
    let remap = |e: Option<Entity>| e.map(|e| map.get(&e).copied().unwrap_or(e));
    let mut new_groups: HashMap<String, String> = HashMap::new();
    let mut taken: HashSet<String> = bodies.groups.iter().filter_map(|(_, g)| g.0.clone()).collect();
    let mut copies = Vec::new();
    for e in &set {
        let Ok(t) = bodies.transforms.get(*e) else { continue };
        let transform = Transform { translation: t.translation + offset, ..*t };
        let group = bodies.groups.get(*e).ok().and_then(|(_, g)| g.0.clone()).map(|g| {
            new_groups
                .entry(g.clone())
                .or_insert_with(|| {
                    // Never reuse a name in use: that would merge the copy into another group.
                    let mut name = copy_name(names, &g, "Group");
                    while taken.contains(&name) {
                        name = copy_name(names, &g, "Group");
                    }
                    taken.insert(name.clone());
                    name
                })
                .clone()
        });
        let target = map[e];
        if let Ok((_, magnet, solid, physical)) = bodies.bodies.get(*e) {
            let physical = Physical { glued_to: remap(physical.glued_to), ..physical.clone() };
            if let Some(m) = magnet {
                let body = MagnetBody { name: copy_name(names, &m.name, "Magnet"), ..m.clone() };
                commands.entity(target).insert((body, physical, transform, Group(group)));
            } else if let Some(s) = solid {
                let body = SolidBody { name: copy_name(names, &s.name, "Object"), ..s.clone() };
                commands.entity(target).insert((body, physical, transform, Group(group)));
            }
        } else if let Ok((_, joint)) = bodies.joints.get(*e) {
            let joint = Joint { name: copy_name(names, &joint.name, "Pivot"), body: remap(joint.body), base: remap(joint.base), ..joint.clone() };
            commands.entity(target).insert((joint, transform, Group(group)));
        }
        if selected.contains(e) {
            copies.push(target);
        }
    }
    copies
}

#[cfg(test)]
mod tests {
    use super::*;
    use frolic_core::JointKind;

    #[test]
    fn grid_snapping_puts_edges_on_lines() {
        // A 1 cm cube lands in a cell; a 4 × 1 bar lands on whole cells too.
        let half = Vec3::splat(0.5);
        let close = |a: Vec3, b: Vec3| assert!((a - b).length() < 1e-5, "{a} vs {b}");
        close(snap_edges(Vec3::new(0.3, 0.0, 2.2), half, 1.0, [true, false, true]), Vec3::new(0.5, 0.0, 2.5));
        let bar = Shape::Cuboid { size: bevy::math::DVec3::new(4.0, 1.0, 1.0) };
        let turned = world_half_extents(&bar, Quat::from_rotation_y(std::f32::consts::FRAC_PI_2));
        assert!((turned - Vec3::new(0.5, 0.5, 2.0)).length() < 1e-5);
        close(snap_edges(Vec3::new(0.1, 0.0, 0.4), turned, 1.0, [true, false, true]), Vec3::new(0.5, 0.0, 0.0));
    }

    #[test]
    fn duplicating_a_structure_rewires_the_copy() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<NameCounter>()
            .init_resource::<Selection>()
            .init_resource::<Toasts>()
            .init_resource::<SimState>()
            .add_event::<EditCommand>()
            .add_systems(Update, edit_commands);
        let world = app.world_mut();
        let disc = world
            .spawn((
                SolidBody { name: "Disc 1".into(), shape: BodyShape::Solid(Shape::Cylinder { radius: 3.0, height: 0.4 }), material: crate::bodies::Material::Wood },
                Group(Some("Rotor 1".into())),
            ))
            .id();
        let magnet = world
            .spawn((
                MagnetBody::new("Cube 1", Shape::Cuboid { size: bevy::math::DVec3::splat(1.0) }, bevy::math::DVec3::X),
                Physical { glued_to: Some(disc), ..Physical::MAGNET },
                Transform::from_xyz(2.0, 0.7, 0.0),
                Group(Some("Rotor 1".into())),
            ))
            .id();
        let bearing = world.spawn(Joint::new("Hinge 1", JointKind::Hinge, Some(disc))).id();
        let mut selection = world.resource_mut::<Selection>();
        selection.add(disc);
        selection.add(magnet);
        world.send_event(EditCommand::Duplicate);
        app.update();

        let world = app.world_mut();
        let copies = world.resource::<Selection>().entities().to_vec();
        assert_eq!(copies.len(), 2);
        assert!(!copies.contains(&disc) && !copies.contains(&magnet));
        let new_disc = copies.iter().copied().find(|e| world.get::<SolidBody>(*e).is_some()).unwrap();
        let new_magnet = copies.iter().copied().find(|e| world.get::<MagnetBody>(*e).is_some()).unwrap();
        // The copied magnet is glued to the copied disc, not the original.
        assert_eq!(world.get::<Physical>(new_magnet).unwrap().glued_to, Some(new_disc));
        // The disc's bearing came along, carrying the copy.
        let joints: Vec<Joint> = world.query::<&Joint>().iter(world).cloned().collect();
        assert_eq!(joints.len(), 2);
        assert!(joints.iter().any(|j| j.body == Some(new_disc)));
        assert!(world.get::<Joint>(bearing).unwrap().body == Some(disc));
        // A new group, placed clear of the original.
        let group = world.get::<Group>(new_disc).unwrap().0.clone().unwrap();
        assert_ne!(group, "Rotor 1");
        assert_eq!(world.get::<Group>(new_magnet).unwrap().0.as_deref(), Some(group.as_str()));
        let (a, b) = (world.get::<Transform>(disc).unwrap().translation, world.get::<Transform>(new_disc).unwrap().translation);
        // The structure (an upright disc and a cube) is 1 cm deep along Z; the copy sits
        // just past it.
        assert!(((b - a).z - 1.5).abs() < 1e-5, "{a} {b}");
    }
}
