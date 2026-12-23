//! Undo and redo (⌘Z / Ctrl+Z, ⇧⌘Z / Ctrl+Y).
//!
//! The history is a list of snapshots of the scene in its save-file form, which already
//! holds everything an edit can change: bodies, glue, pivots, names, gravity. A snapshot
//! is taken whenever an edit has *finished*: not while a drag, a slider or a text field
//! is still in use, so a whole drag undoes in one step. Undoing respawns the scene from
//! the previous snapshot and restores what was selected then.

use crate::interaction::DragState;
use crate::magnets::{NameCounter, Selection};
use crate::persistence::{spawn_scene, CurrentScene, SceneChanges, SceneEntity, SceneReader, Toasts};
use crate::scene_file::SceneFile;
use crate::sim::SimState;
use crate::ui::UiState;
use bevy::prelude::*;

pub struct HistoryPlugin;

impl Plugin for HistoryPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<History>()
            .add_event::<HistoryCommand>()
            .add_systems(Update, (shortcuts, apply).chain())
            .add_systems(PostUpdate, record.after(crate::persistence::track_changes));
    }
}

/// How many steps back the history goes.
const DEPTH: usize = 200;

#[derive(Event, Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryCommand {
    Undo,
    Redo,
}

#[derive(Clone)]
struct Snapshot {
    scene: SceneFile,
    /// Positions in the file's order (magnets, solids, pivots) of what was selected.
    selected: Vec<usize>,
}

#[derive(Resource, Default)]
pub struct History {
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// The scene as of the last finished edit.
    current: Option<Snapshot>,
    /// Something changed since `current` was taken.
    pending: bool,
    /// The scene was just replaced by an undo or redo: take it as `current` without
    /// recording an edit.
    resync: bool,
    generation: u64,
}

impl History {
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
}

fn shortcuts(keys: Res<ButtonInput<KeyCode>>, ui: Res<UiState>, mut commands: EventWriter<HistoryCommand>) {
    // Inside a text field, ⌘Z belongs to the text field.
    if ui.keyboard {
        return;
    }
    let cmd = keys.any_pressed([KeyCode::SuperLeft, KeyCode::SuperRight, KeyCode::ControlLeft, KeyCode::ControlRight]);
    let shift = keys.any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight]);
    if cmd && keys.just_pressed(KeyCode::KeyZ) {
        commands.write(if shift { HistoryCommand::Redo } else { HistoryCommand::Undo });
    } else if cmd && keys.just_pressed(KeyCode::KeyY) {
        commands.write(HistoryCommand::Redo);
    }
}

/// Whether an edit may still be in progress, so it's too early to record it.
fn editing(drag: &DragState, buttons: &ButtonInput<MouseButton>, ui: &UiState) -> bool {
    drag.is_manipulating() || buttons.pressed(MouseButton::Left) || ui.keyboard
}

#[allow(clippy::too_many_arguments)]
fn record(
    mut history: ResMut<History>,
    current: Res<CurrentScene>,
    reader: SceneReader,
    sim: Res<SimState>,
    drag: Res<DragState>,
    buttons: Res<ButtonInput<MouseButton>>,
    ui: Res<UiState>,
    selection: Res<Selection>,
    changed: Query<(), SceneChanges>,
    mut removed: RemovedComponents<Transform>,
) {
    if current.generation != history.generation {
        // A different scene was opened: its history starts afresh.
        *history = History { generation: current.generation, resync: true, ..default() };
    }
    // Bodies moving under simulation aren't edits; the layout can't be edited until Reset.
    if sim.is_active() {
        return;
    }
    if !changed.is_empty() || removed.read().count() > 0 || current.is_changed() {
        history.pending = true;
    }
    if !(history.pending || history.resync || history.current.is_none()) || editing(&drag, &buttons, &ui) {
        return;
    }
    history.pending = false;
    let (scene, order) = reader.capture_ordered(&current, None);
    let selected = selection.entities().iter().filter_map(|e| order.iter().position(|o| o == e)).collect();
    let snapshot = Snapshot { scene, selected };
    if history.resync || history.current.is_none() {
        history.resync = false;
        history.current = Some(snapshot);
        return;
    }
    if history.current.as_ref().is_some_and(|c| c.scene == snapshot.scene) {
        // Only the selection changed: keep it with the current state.
        history.current = Some(snapshot);
        return;
    }
    if let Some(previous) = history.current.replace(snapshot) {
        history.undo.push(previous);
        if history.undo.len() > DEPTH {
            history.undo.remove(0);
        }
        history.redo.clear();
    }
}

#[allow(clippy::too_many_arguments)]
fn apply(
    mut events: EventReader<HistoryCommand>,
    mut history: ResMut<History>,
    mut commands: Commands,
    mut current: ResMut<CurrentScene>,
    mut names: ResMut<NameCounter>,
    mut selection: ResMut<Selection>,
    mut toasts: ResMut<Toasts>,
    sim: Res<SimState>,
    time: Res<Time>,
    entities: Query<Entity, SceneEntity>,
) {
    for command in events.read() {
        if sim.is_active() {
            toasts.info(time.elapsed(), "Reset the simulation to undo or redo edits");
            continue;
        }
        let Some(now) = history.current.clone() else { continue };
        let target = match command {
            HistoryCommand::Undo => history.undo.pop().inspect(|_| history.redo.push(now)),
            HistoryCommand::Redo => history.redo.pop().inspect(|_| history.undo.push(now)),
        };
        let Some(target) = target else {
            let what = if *command == HistoryCommand::Undo { "undo" } else { "redo" };
            toasts.info(time.elapsed(), format!("Nothing to {what}"));
            continue;
        };

        for e in &entities {
            commands.entity(e).despawn();
        }
        *names = NameCounter::default();
        let spawned = spawn_scene(&mut commands, &mut names, &target.scene);
        selection.clear();
        for i in &target.selected {
            if let Some(e) = spawned.get(*i) {
                selection.add(*e);
            }
        }
        // Scene-wide settings are part of the history too; the file it was saved to isn't.
        current.name = target.scene.name.clone();
        current.description = target.scene.description.clone();
        current.gravity = target.scene.gravity;
        current.friction = !target.scene.frictionless;
        history.current = Some(target);
        history.resync = true;
        history.pending = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::magnets::MagnetBody;
    use crate::presets::builtin_scenes;

    fn app() -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<History>()
            .init_resource::<CurrentScene>()
            .init_resource::<SimState>()
            .init_resource::<DragState>()
            .init_resource::<ButtonInput<MouseButton>>()
            .init_resource::<UiState>()
            .init_resource::<Selection>()
            .init_resource::<Toasts>()
            .init_resource::<NameCounter>()
            .add_event::<HistoryCommand>()
            .add_systems(Update, apply)
            .add_systems(PostUpdate, record);
        let scene = builtin_scenes().iter().find(|s| s.name == "Two bars, attracting").unwrap().clone();
        let world = app.world_mut();
        let mut names = NameCounter::default();
        spawn_scene(&mut world.commands(), &mut names, &scene);
        world.flush();
        app.update();
        app
    }

    fn positions(app: &mut App) -> Vec<(String, Vec3)> {
        let world = app.world_mut();
        let mut v: Vec<_> =
            world.query::<(&MagnetBody, &Transform)>().iter(world).map(|(m, t)| (m.name.clone(), t.translation)).collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    fn nudge(app: &mut App, name: &str, by: Vec3) {
        let world = app.world_mut();
        let mut q = world.query::<(&MagnetBody, &mut Transform)>();
        for (m, mut t) in q.iter_mut(world) {
            if m.name == name {
                t.translation += by;
            }
        }
        app.update();
    }

    fn command(app: &mut App, c: HistoryCommand) {
        app.world_mut().send_event(c);
        app.update();
        app.update();
    }

    #[test]
    fn undo_and_redo_step_through_edits() {
        let mut app = app();
        let start = positions(&mut app);
        nudge(&mut app, "Bar 1", Vec3::X);
        let one = positions(&mut app);
        nudge(&mut app, "Bar 2", Vec3::Z * 2.0);
        let two = positions(&mut app);
        assert_ne!(start, one);

        command(&mut app, HistoryCommand::Undo);
        assert_eq!(positions(&mut app), one);
        command(&mut app, HistoryCommand::Undo);
        assert_eq!(positions(&mut app), start);
        assert!(!app.world().resource::<History>().can_undo());
        command(&mut app, HistoryCommand::Redo);
        assert_eq!(positions(&mut app), one);
        command(&mut app, HistoryCommand::Redo);
        assert_eq!(positions(&mut app), two);
        assert!(!app.world().resource::<History>().can_redo());

        // A new edit after undoing discards the redo branch.
        command(&mut app, HistoryCommand::Undo);
        nudge(&mut app, "Bar 1", Vec3::Y);
        assert!(!app.world().resource::<History>().can_redo());
        assert!(app.world().resource::<History>().can_undo());
    }

    #[test]
    fn a_drag_is_one_step() {
        let mut app = app();
        let start = positions(&mut app);
        // Hold the mouse down through several moves, as during a drag.
        app.world_mut().resource_mut::<ButtonInput<MouseButton>>().press(MouseButton::Left);
        for _ in 0..5 {
            nudge(&mut app, "Bar 1", Vec3::X * 0.3);
        }
        app.world_mut().resource_mut::<ButtonInput<MouseButton>>().release(MouseButton::Left);
        app.update();
        command(&mut app, HistoryCommand::Undo);
        assert_eq!(positions(&mut app), start);
        assert!(!app.world().resource::<History>().can_undo());
    }
}
