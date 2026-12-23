//! Saving and loading scenes: native file dialogs, drag-and-drop, a command-line path,
//! keyboard shortcuts, unsaved-change tracking and the window title.

use crate::bodies::{Group, Joint, Material, Physical, SolidBody};
use crate::camera::OrbitCamera;
use crate::magnets::{MagnetBody, NameCounter, Selection};
use crate::scene_file::{slug, CameraDef, JointDef, MagnetDef, PhysicsDef, SceneFile, SolidDef, FILE_SUFFIX};
use crate::sim::SimState;
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy::tasks::{block_on, poll_once, IoTaskPool, Task};
use bevy::window::PrimaryWindow;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

pub struct PersistencePlugin;

impl Plugin for PersistencePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<CurrentScene>()
            .init_resource::<PendingLoad>()
            .init_resource::<Toasts>()
            .init_resource::<DialogTask>()
            .init_resource::<ShareCode>()
            .add_event::<SceneCommand>()
            .add_systems(Startup, open_from_command_line)
            .add_systems(
                Update,
                (shortcuts, drag_and_drop, handle_commands, poll_dialog).chain(),
            )
            .add_systems(PostUpdate, (track_changes, window_title).chain());
    }
}

/// What's currently open.
#[derive(Resource)]
pub struct CurrentScene {
    pub name: String,
    pub description: String,
    pub path: Option<PathBuf>,
    /// Whether gravity acts while the simulation runs.
    pub gravity: bool,
    /// Whether pivots have friction and bodies feel air drag while the simulation runs.
    pub friction: bool,
    /// Counts scene loads, so other systems can tell when a different scene was opened.
    pub generation: u64,
    /// The scene as last saved / loaded, for unsaved-change detection.
    baseline: Option<SceneFile>,
    needs_baseline: bool,
    dirty: bool,
}

impl Default for CurrentScene {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            path: None,
            gravity: false,
            friction: true,
            generation: 0,
            baseline: None,
            needs_baseline: false,
            dirty: false,
        }
    }
}

impl CurrentScene {
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }
}

// Loads are rare, so the size of the scene they carry doesn't matter.
#[allow(clippy::large_enum_variant)]
#[derive(Event, Clone)]
pub enum SceneCommand {
    /// Show the "Open scene" dialog.
    Open,
    /// Save to the current file, or ask for one.
    Save,
    /// Always ask for a file.
    SaveAs,
    /// Replace the current scene (asks first if there are unsaved changes, unless `force`).
    Load { scene: SceneFile, path: Option<PathBuf>, force: bool },
    /// Put the scene's share code in [`ShareCode`] for the UI to copy.
    Share,
}

/// A freshly made share code, waiting for the UI to put it on the clipboard.
#[derive(Resource, Default)]
pub struct ShareCode(pub Option<String>);

/// A load waiting for the user to confirm discarding unsaved changes.
#[derive(Resource, Default)]
pub struct PendingLoad(pub Option<(SceneFile, Option<PathBuf>)>);

#[derive(Resource, Default)]
pub struct Toasts {
    pub message: Option<(String, bool, Duration)>,
}

impl Toasts {
    pub fn info(&mut self, now: Duration, msg: impl Into<String>) {
        self.message = Some((msg.into(), false, now));
    }
    pub fn error(&mut self, now: Duration, msg: impl Into<String>) {
        self.message = Some((msg.into(), true, now));
    }
}

enum DialogOutcome {
    Opened(PathBuf, Result<SceneFile, String>),
    Saved { path: PathBuf, scene: SceneFile, result: Result<(), String> },
    Cancelled,
}

/// At most one native dialog at a time.
#[derive(Resource, Default)]
struct DialogTask(Option<Task<DialogOutcome>>);

/// Read access to everything that is saved in a scene file.
#[derive(SystemParam)]
pub struct SceneReader<'w, 's> {
    magnets: Query<'w, 's, (Entity, &'static MagnetBody, &'static Transform, &'static Physical)>,
    solids: Query<'w, 's, (Entity, &'static SolidBody, &'static Transform, &'static Physical)>,
    joints: Query<'w, 's, (Entity, &'static Joint, &'static Transform)>,
    groups: Query<'w, 's, &'static Group>,
    sim: Res<'w, SimState>,
}

impl SceneReader<'_, '_> {
    fn group_of(&self, e: Entity) -> Option<String> {
        self.groups.get(e).ok().and_then(|g| g.0.clone())
    }

    /// Snapshot the world as a scene file. While a simulation is running this is the
    /// layout it started from, not the current instant.
    pub fn capture(&self, current: &CurrentScene, camera: Option<&OrbitCamera>) -> SceneFile {
        self.capture_ordered(current, camera).0
    }

    /// [`Self::capture`], plus the entity behind each magnet, solid and joint of the file,
    /// in file order (the order [`spawn_scene`] returns them in).
    pub fn capture_ordered(&self, current: &CurrentScene, camera: Option<&OrbitCamera>) -> (SceneFile, Vec<Entity>) {
        let mut scene = SceneFile::new(current.name.clone());
        scene.description = current.description.clone();
        scene.gravity = current.gravity;
        scene.frictionless = !current.friction;
        let rest = |e: Entity, t: &Transform| self.sim.rest_pose(e, t);
        let by_position = |a: &[f32; 3], b: &[f32; 3]| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal);

        // Stable order so saving twice produces identical files.
        let mut magnets: Vec<(Entity, MagnetDef, &Physical)> =
            self.magnets.iter().map(|(e, b, t, p)| (e, MagnetDef::from_ecs(b, &rest(e, t)), p)).collect();
        magnets.sort_by(|a, b| a.1.name.cmp(&b.1.name).then(by_position(&a.1.position, &b.1.position)));
        let mut solids: Vec<(Entity, SolidDef, &Physical, Material)> =
            self.solids.iter().map(|(e, b, t, p)| (e, SolidDef::from_ecs(b, &rest(e, t)), p, b.material)).collect();
        solids.sort_by(|a, b| a.1.name.cmp(&b.1.name).then(by_position(&a.1.position, &b.1.position)));
        let mut joints: Vec<(Entity, &Joint, Transform)> = self.joints.iter().map(|(e, j, t)| (e, j, rest(e, t))).collect();
        joints.sort_by(|a, b| {
            a.1.name.cmp(&b.1.name).then(by_position(&a.2.translation.to_array(), &b.2.translation.to_array()))
        });
        let order: Vec<Entity> =
            magnets.iter().map(|m| m.0).chain(solids.iter().map(|s| s.0)).chain(joints.iter().map(|j| j.0)).collect();

        // Bodies are numbered in file order; only those something points at keep their id.
        let ids: HashMap<Entity, u32> =
            magnets.iter().map(|m| m.0).chain(solids.iter().map(|s| s.0)).zip(1..).collect();
        let id = |e: Option<Entity>| e.and_then(|e| ids.get(&e).copied());
        let referenced: HashSet<u32> = magnets
            .iter()
            .map(|m| m.2.glued_to)
            .chain(solids.iter().map(|s| s.2.glued_to))
            .chain(joints.iter().flat_map(|(_, j, _)| [j.body, j.base]))
            .filter_map(id)
            .collect();
        let own_id = |e: Entity| ids.get(&e).copied().filter(|i| referenced.contains(i));

        scene.magnets = magnets
            .into_iter()
            .map(|(e, mut def, p)| {
                def.id = own_id(e);
                def.physics = PhysicsDef::from_ecs(p, &Physical::MAGNET, id(p.glued_to));
                def.group = self.group_of(e);
                def
            })
            .collect();
        scene.solids = solids
            .into_iter()
            .map(|(e, mut def, p, material)| {
                def.id = own_id(e);
                def.physics = PhysicsDef::from_ecs(p, &Physical::of(material), id(p.glued_to));
                def.group = self.group_of(e);
                def
            })
            .collect();
        scene.joints = joints
            .into_iter()
            .map(|(e, j, t)| JointDef { group: self.group_of(e), ..JointDef::from_ecs(j, &t, id(j.body), id(j.base)) })
            .collect();

        scene.camera = camera.map(|c| CameraDef {
            focus: c.focus.to_array().map(|x| (x * 1e3).round() / 1e3),
            yaw_deg: (c.yaw.to_degrees() * 10.0).round() / 10.0,
            pitch_deg: (c.pitch.to_degrees() * 10.0).round() / 10.0,
            distance: (c.radius * 100.0).round() / 100.0,
        });
        (scene, order)
    }
}

/// Spawn a scene's magnets, solids and pivots, wiring up glue and pivot links. Returns
/// the new entities in file order: magnets, then solids, then pivots.
pub fn spawn_scene(cmds: &mut Commands, names: &mut NameCounter, scene: &SceneFile) -> Vec<Entity> {
    let mut spawned = Vec::new();
    let mut by_id: HashMap<u32, Entity> = HashMap::new();
    let mut glue: Vec<(Entity, Physical, Option<u32>)> = Vec::new();
    for g in scene.magnets.iter().map(|m| &m.group).chain(scene.solids.iter().map(|s| &s.group)).chain(scene.joints.iter().map(|j| &j.group)).flatten() {
        names.observe(g);
    }
    for m in &scene.magnets {
        names.observe(&m.name);
        let entity = cmds.spawn((m.to_ecs(), Group(m.group.clone()))).id();
        spawned.push(entity);
        by_id.extend(m.id.map(|id| (id, entity)));
        glue.push((entity, PhysicsDef::apply(&m.physics, Physical::MAGNET), m.physics.and_then(|p| p.glued_to)));
    }
    for o in &scene.solids {
        names.observe(&o.name);
        let (body, transform) = o.to_ecs();
        let default = Physical::of(body.material);
        let entity = cmds.spawn((body, transform, Group(o.group.clone()))).id();
        spawned.push(entity);
        by_id.extend(o.id.map(|id| (id, entity)));
        glue.push((entity, PhysicsDef::apply(&o.physics, default), o.physics.and_then(|p| p.glued_to)));
    }
    let resolve = |id: Option<u32>| id.and_then(|id| by_id.get(&id).copied());
    for (entity, mut physical, glued_to) in glue {
        physical.glued_to = resolve(glued_to).filter(|target| *target != entity);
        cmds.entity(entity).insert(physical);
    }
    for j in &scene.joints {
        names.observe(&j.name);
        let (mut joint, transform) = j.to_ecs();
        joint.body = resolve(j.body);
        joint.base = resolve(j.base);
        spawned.push(cmds.spawn((joint, transform, Group(j.group.clone()))).id());
    }
    spawned
}

fn open_from_command_line(mut commands: EventWriter<SceneCommand>, mut toasts: ResMut<Toasts>) {
    let Some(arg) = std::env::args().skip(1).find(|a| !a.starts_with('-')) else { return };
    let path = PathBuf::from(arg);
    match SceneFile::read(&path) {
        Ok(scene) => {
            commands.write(SceneCommand::Load { scene, path: Some(path), force: true });
        }
        Err(e) => toasts.error(Duration::ZERO, format!("Couldn't open {}: {e}", path.display())),
    }
}

fn shortcuts(keys: Res<ButtonInput<KeyCode>>, mut commands: EventWriter<SceneCommand>) {
    let cmd = keys.any_pressed([KeyCode::SuperLeft, KeyCode::SuperRight, KeyCode::ControlLeft, KeyCode::ControlRight]);
    if !cmd {
        return;
    }
    let shift = keys.any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight]);
    if keys.just_pressed(KeyCode::KeyS) {
        commands.write(if shift { SceneCommand::SaveAs } else { SceneCommand::Save });
    } else if keys.just_pressed(KeyCode::KeyO) {
        commands.write(SceneCommand::Open);
    }
}

fn drag_and_drop(
    mut drops: EventReader<FileDragAndDrop>,
    mut commands: EventWriter<SceneCommand>,
    mut toasts: ResMut<Toasts>,
    time: Res<Time>,
) {
    for event in drops.read() {
        if let FileDragAndDrop::DroppedFile { path_buf, .. } = event {
            match SceneFile::read(path_buf) {
                Ok(scene) => {
                    commands.write(SceneCommand::Load { scene, path: Some(path_buf.clone()), force: false });
                }
                Err(e) => toasts.error(time.elapsed(), format!("Couldn't open {}: {e}", file_name(path_buf))),
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_commands(
    mut events: EventReader<SceneCommand>,
    mut cmds: Commands,
    mut current: ResMut<CurrentScene>,
    mut pending: ResMut<PendingLoad>,
    mut toasts: ResMut<Toasts>,
    mut dialog: ResMut<DialogTask>,
    mut names: ResMut<NameCounter>,
    mut selection: ResMut<Selection>,
    mut share: ResMut<ShareCode>,
    time: Res<Time>,
    reader: SceneReader,
    entities: Query<Entity, SceneEntity>,
    mut cameras: Query<&mut OrbitCamera>,
    mut sim_commands: EventWriter<crate::sim::SimCommand>,
) {
    let now = time.elapsed();
    // Spawns are deferred until the end of the frame, so a Load can't see (or despawn)
    // what an earlier Load in the same frame spawned. Only the last one counts.
    let mut batch: Vec<SceneCommand> = events.read().cloned().collect();
    if let Some(last) = batch.iter().rposition(|e| matches!(e, SceneCommand::Load { .. })) {
        let mut i = 0;
        batch.retain(|e| {
            i += 1;
            !matches!(e, SceneCommand::Load { .. }) || i - 1 == last
        });
    }
    for event in batch {
        match event {
            SceneCommand::Open => {
                if dialog.0.is_some() {
                    continue;
                }
                let start_dir = current.path.as_ref().and_then(|p| p.parent().map(|d| d.to_path_buf()));
                dialog.0 = Some(IoTaskPool::get().spawn(async move {
                    let mut d = rfd::AsyncFileDialog::new()
                        .set_title("Open Frolic scene")
                        .add_filter("Frolic scene", &["json"]);
                    if let Some(dir) = start_dir {
                        d = d.set_directory(dir);
                    }
                    match d.pick_file().await {
                        Some(handle) => {
                            let path = handle.path().to_path_buf();
                            let result = SceneFile::read(&path).map_err(|e| e.to_string());
                            DialogOutcome::Opened(path, result)
                        }
                        None => DialogOutcome::Cancelled,
                    }
                }));
            }
            SceneCommand::Save if current.path.is_some() => {
                let path = current.path.clone().unwrap();
                let scene = reader.capture(&current, cameras.single().ok());
                match std::fs::write(&path, scene.to_json()) {
                    Ok(()) => {
                        current.baseline = Some(without_camera(scene));
                        current.dirty = false;
                        toasts.info(now, format!("Saved {}", file_name(&path)));
                    }
                    Err(e) => toasts.error(now, format!("Couldn't save {}: {e}", file_name(&path))),
                }
            }
            SceneCommand::Save | SceneCommand::SaveAs => {
                if dialog.0.is_some() {
                    continue;
                }
                let scene = reader.capture(&current, cameras.single().ok());
                let suggested = current
                    .path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| format!("{}{FILE_SUFFIX}", slug(&current.name)));
                let start_dir = current.path.as_ref().and_then(|p| p.parent().map(|d| d.to_path_buf()));
                dialog.0 = Some(IoTaskPool::get().spawn(async move {
                    let mut d = rfd::AsyncFileDialog::new()
                        .set_title("Save Frolic scene")
                        .add_filter("Frolic scene", &["json"])
                        .set_file_name(suggested);
                    if let Some(dir) = start_dir {
                        d = d.set_directory(dir);
                    }
                    match d.save_file().await {
                        Some(handle) => {
                            let path = handle.path().to_path_buf();
                            let result = std::fs::write(&path, scene.to_json()).map_err(|e| e.to_string());
                            DialogOutcome::Saved { path, scene, result }
                        }
                        None => DialogOutcome::Cancelled,
                    }
                }));
            }
            SceneCommand::Load { scene, path, force } => {
                if current.dirty && !force {
                    pending.0 = Some((scene, path));
                    continue;
                }
                pending.0 = None;
                // Replace the world. A running simulation belongs to the old scene; Reset
                // drops it (its restore is harmless, the old bodies are going away).
                sim_commands.write(crate::sim::SimCommand::Reset);
                for e in &entities {
                    cmds.entity(e).despawn();
                }
                *names = NameCounter::default();
                spawn_scene(&mut cmds, &mut names, &scene);
                selection.clear();
                if let (Some(c), Ok(mut cam)) = (scene.camera, cameras.single_mut()) {
                    cam.focus = Vec3::from_array(c.focus);
                    cam.yaw = c.yaw_deg.to_radians();
                    cam.pitch = c.pitch_deg.to_radians().clamp(-1.55, 1.55);
                    cam.radius = c.distance.clamp(1.5, 300.0);
                }
                current.name = scene.name.clone();
                current.description = scene.description.clone();
                current.gravity = scene.gravity;
                current.friction = !scene.frictionless;
                current.generation += 1;
                if let Some(p) = &path {
                    toasts.info(now, format!("Opened {}", file_name(p)));
                }
                current.path = path;
                current.baseline = None;
                current.needs_baseline = true;
                current.dirty = false;
            }
            SceneCommand::Share => {
                share.0 = Some(reader.capture(&current, cameras.single().ok()).to_share_code());
            }
        }
    }
}

fn poll_dialog(
    mut dialog: ResMut<DialogTask>,
    mut current: ResMut<CurrentScene>,
    mut toasts: ResMut<Toasts>,
    mut commands: EventWriter<SceneCommand>,
    time: Res<Time>,
) {
    let Some(task) = dialog.0.as_mut() else { return };
    let Some(outcome) = block_on(poll_once(task)) else { return };
    dialog.0 = None;
    let now = time.elapsed();
    match outcome {
        DialogOutcome::Opened(path, Ok(scene)) => {
            commands.write(SceneCommand::Load { scene, path: Some(path), force: false });
        }
        DialogOutcome::Opened(path, Err(e)) => toasts.error(now, format!("Couldn't open {}: {e}", file_name(&path))),
        DialogOutcome::Saved { path, scene, result: Ok(()) } => {
            toasts.info(now, format!("Saved {}", file_name(&path)));
            current.path = Some(path);
            current.baseline = Some(without_camera(scene));
            current.dirty = false;
        }
        DialogOutcome::Saved { path, result: Err(e), .. } => {
            toasts.error(now, format!("Couldn't save {}: {e}", file_name(&path)))
        }
        DialogOutcome::Cancelled => {}
    }
}

/// Everything that belongs to the scene and is replaced when another one loads.
pub type SceneEntity = Or<(With<MagnetBody>, With<SolidBody>, With<Joint>)>;
pub type SceneChanges =
    (SceneEntity, Or<(Changed<Transform>, Changed<MagnetBody>, Changed<SolidBody>, Changed<Joint>, Changed<Physical>, Changed<Group>)>);

/// Recompute the unsaved-changes flag whenever something that's saved changes.
#[allow(clippy::too_many_arguments)]
pub fn track_changes(
    mut current: ResMut<CurrentScene>,
    changed: Query<(), SceneChanges>,
    mut removed_magnets: RemovedComponents<MagnetBody>,
    mut removed_solids: RemovedComponents<SolidBody>,
    mut removed_joints: RemovedComponents<Joint>,
    reader: SceneReader,
    sim: Res<SimState>,
    mut was_active: Local<bool>,
) {
    let removed = removed_magnets.read().count() + removed_solids.read().count() + removed_joints.read().count();
    // Bodies moving under simulation aren't edits; what would be saved is the layout
    // Play started from, which can't change until Reset. Re-check once it ends.
    let ended = std::mem::replace(&mut *was_active, sim.is_active()) && !sim.is_active();
    if sim.is_active() && !current.needs_baseline {
        return;
    }
    let something_changed = !changed.is_empty() || removed > 0 || current.is_changed() || ended;
    if !something_changed && !current.needs_baseline {
        return;
    }
    // Camera moves aren't "changes" worth nagging about.
    let snapshot = reader.capture(&current, None);
    let cur = current.bypass_change_detection();
    if cur.needs_baseline {
        cur.baseline = Some(snapshot);
        cur.needs_baseline = false;
        cur.dirty = false;
    } else {
        cur.dirty = cur.baseline.as_ref() != Some(&snapshot);
    }
}

fn window_title(current: Res<CurrentScene>, mut windows: Query<&mut Window, With<PrimaryWindow>>) {
    let Ok(mut window) = windows.single_mut() else { return };
    let name = if current.name.is_empty() { "Untitled" } else { &current.name };
    let title = format!("{name}{} — Frolic", if current.dirty { " •" } else { "" });
    if window.title != title {
        window.title = title;
    }
}

fn without_camera(mut s: SceneFile) -> SceneFile {
    s.camera = None;
    s
}

fn file_name(p: &std::path::Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}
