//! The side panel: scene files and sharing, the simulation controls, adding and editing
//! magnets, solid objects and pivots, and field-line settings.

use crate::bodies::{joint_axis, pick_shape, touches, Group, Joint, JointDrive, Material, Physical, SolidBody};
use crate::camera::OrbitCamera;
use crate::field::{field_color, FieldLines, TraceSettings, ViewSettings};
use crate::history::{History, HistoryCommand};
use crate::interaction::{DragState, EditCommand, EditSettings};
use crate::magnets::{euler_yxz, MagnetBody, NameCounter, Selection};
use crate::persistence::{CurrentScene, PendingLoad, SceneCommand, ShareCode, Toasts};
use crate::presets::{builtin_scenes, MagnetKind, SolidKind, DEFAULT_SCENE};
use crate::scene_file::SceneFile;
use crate::sim::{SimCommand, SimMode, SimState, SPEED_RANGE};
use crate::theme::{self, row, section, segmented, slider, split, subhead, ERROR, FAINT, MUTED, ROW_H, TEXT, WARN};
use bevy::ecs::system::SystemParam;
use bevy::math::DVec3;
use bevy::prelude::*;
use bevy_egui::egui::{self, vec2, Align, Color32, Layout, Margin, RichText};
use bevy_egui::{EguiContextPass, EguiContexts};
use frolic_core::{BodyShape, JointKind, Shape};
use std::collections::HashMap;
use std::time::Duration;

pub struct UiPlugin;

impl Plugin for UiPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<UiState>()
            .init_resource::<RingPreview>()
            .add_systems(EguiContextPass, side_panel.run_if(crate::record::show_panel))
            .add_systems(Update, draw_ring_preview);
    }
}

/// Whether egui is using the pointer / keyboard this frame (3D input backs off).
#[derive(Resource)]
pub struct UiState {
    pub pointer_over: bool,
    pub keyboard: bool,
    example: Option<usize>,
    paste: String,
    themed: bool,
    ring_count: usize,
    ring_alternate: bool,
    ring_radius: f32,
    ring_facing: RingFacing,
    /// The magnet the ring settings were last set up for.
    ring_for: Option<Entity>,
}

/// Which way the magnets of a new ring point their north poles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RingFacing {
    /// As the original magnet does now, turned with the ring.
    AsIs,
    /// Away from the centre.
    Outward,
    /// Along the ring's axis.
    AlongAxis,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            pointer_over: false,
            keyboard: false,
            example: None,
            paste: String::new(),
            themed: false,
            ring_count: 8,
            ring_alternate: true,
            ring_radius: 3.0,
            ring_facing: RingFacing::Outward,
            ring_for: None,
        }
    }
}

/// Scene-file state used by the panel.
#[derive(SystemParam)]
struct FileUi<'w> {
    current: ResMut<'w, CurrentScene>,
    pending: ResMut<'w, PendingLoad>,
    toasts: ResMut<'w, Toasts>,
    commands: EventWriter<'w, SceneCommand>,
    share: ResMut<'w, ShareCode>,
    time: Res<'w, Time>,
}

#[derive(SystemParam)]
struct SimUi<'w> {
    state: ResMut<'w, SimState>,
    commands: EventWriter<'w, SimCommand>,
}

type NotABody = (Without<MagnetBody>, Without<SolidBody>);

/// Everything in the scene that the panel lists and edits.
#[derive(SystemParam)]
struct SceneUi<'w, 's> {
    magnets: Query<'w, 's, (Entity, &'static mut MagnetBody, &'static mut Transform, &'static mut Physical)>,
    solids:
        Query<'w, 's, (Entity, &'static mut SolidBody, &'static mut Transform, &'static mut Physical), Without<MagnetBody>>,
    joints: Query<'w, 's, (Entity, &'static mut Joint, &'static mut Transform), NotABody>,
    groups: Query<'w, 's, (Entity, &'static mut Group)>,
}

/// What the panel needs to know about a body other than the one being edited.
struct BodyInfo {
    name: String,
    position: Vec3,
    rotation: Quat,
    /// Bounding radius (0 for the ground).
    radius: f32,
    /// The axis a bearing through this body would naturally have, in world space.
    axis: Vec3,
}

/// The axis a body would naturally spin about: a cylinder's own axis, a plate's thin
/// direction.
fn natural_axis(shape: Option<Shape>) -> Vec3 {
    match shape {
        Some(Shape::Cylinder { .. } | Shape::Ring { .. } | Shape::Torus { .. } | Shape::Arc { .. }) => Vec3::Z,
        Some(Shape::Cuboid { size }) => {
            let thin = (0..3).min_by(|&a, &b| size[a].total_cmp(&size[b])).unwrap_or(1);
            [Vec3::X, Vec3::Y, Vec3::Z][thin]
        }
        _ => Vec3::Y,
    }
}

impl SceneUi<'_, '_> {
    fn infos(&self) -> HashMap<Entity, BodyInfo> {
        let info = |name: &str, shape: Option<Shape>, t: &Transform| BodyInfo {
            name: name.to_string(),
            position: t.translation,
            rotation: t.rotation,
            radius: shape.map_or(0.0, |s| s.bounding_radius() as f32),
            axis: t.rotation * natural_axis(shape),
        };
        let magnets = self.magnets.iter().map(|(e, b, t, _)| (e, info(&b.name, Some(b.shape), t)));
        let solids = self.solids.iter().map(|(e, b, t, _)| (e, info(&b.name, pick_shape(None, Some(b)), t)));
        magnets.chain(solids).collect()
    }
}

const NORTH: Color32 = Color32::from_rgb(220, 60, 50);
const SOUTH: Color32 = Color32::from_rgb(60, 110, 225);

#[allow(clippy::too_many_arguments)]
fn side_panel(
    mut contexts: EguiContexts,
    mut commands: Commands,
    mut ui_state: ResMut<UiState>,
    mut selection: ResMut<Selection>,
    mut names: ResMut<NameCounter>,
    mut trace: ResMut<TraceSettings>,
    mut view: ResMut<ViewSettings>,
    mut edit: ResMut<EditSettings>,
    lines: Res<FieldLines>,
    mut file: FileUi,
    mut sim: SimUi,
    mut scene: SceneUi,
    mut cameras: Query<&mut OrbitCamera>,
    drag: Res<DragState>,
    (history, mut history_commands): (Res<History>, EventWriter<HistoryCommand>),
    (mut edit_commands, mut ring_preview): (EventWriter<EditCommand>, ResMut<RingPreview>),
) {
    ring_preview.0 = None;
    let ctx = contexts.ctx_mut().clone();
    // ⌘/Ctrl-click in a list adds to the selection instead of replacing it.
    let extend = ctx.input(|i| i.modifiers.command);
    if !ui_state.themed {
        theme::apply(&ctx);
        ui_state.themed = true;
    }
    let now = file.time.elapsed();
    // A share code requested last frame is ready to copy.
    if let Some(code) = file.share.0.take() {
        let len = code.len();
        ctx.copy_text(code);
        file.toasts.info(now, format!("Share code copied to the clipboard ({len} characters)"));
    }
    let infos = scene.infos();
    let group_of: HashMap<Entity, String> = scene.groups.iter().filter_map(|(e, g)| g.0.clone().map(|g| (e, g))).collect();
    let detail = |e: Entity, kind: &str| match group_of.get(&e) {
        Some(g) => format!("{kind} · {g}"),
        None => kind.to_string(),
    };
    let mut body_names: Vec<(Entity, String)> = infos.iter().map(|(e, i)| (*e, i.name.clone())).collect();
    body_names.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    // While the simulation is playing or paused the scene can be looked at but not edited.
    let active = sim.state.is_active();

    let frame = egui::Frame::side_top_panel(&ctx.style()).inner_margin(Margin { left: 18, right: 18, top: 16, bottom: 12 });
    egui::SidePanel::left("frolic_panel")
        .resizable(true)
        .default_width(340.0)
        .width_range(300.0..=520.0)
        .frame(frame)
        .show(&ctx, |ui| {
            // Header.
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(RichText::new("Frolic").size(20.0).strong().color(TEXT));
                ui.label(RichText::new("Magnetic field simulator").size(12.0).color(MUTED));
            });
            ui.add_space(10.0);

            // Status line, pinned to the bottom.
            egui::TopBottomPanel::bottom("frolic_status")
                .frame(egui::Frame::new().inner_margin(Margin { top: 8, ..Margin::ZERO }))
                .show_separator_line(true)
                .show_inside(ui, |ui| {
                    let status = if lines.busy { "updating…" } else if lines.interactive { "preview" } else { "ready" };
                    ui.label(
                        RichText::new(format!(
                            "{} lines · {} points · {:.1} ms · {status}",
                            lines.lines.len(),
                            lines.point_count,
                            lines.compute_time.as_secs_f64() * 1e3
                        ))
                        .size(11.0)
                        .color(FAINT),
                    );
                });

            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                // Leave a gutter for the scrollbar.
                ui.set_max_width(ui.available_width() - 8.0);

                // ------------------------------------------------------------ Scene
                section(ui, "Scene", true, |ui| {
                    let mut name = file.current.name.clone();
                    ui.add(
                        egui::TextEdit::singleline(&mut name)
                            .hint_text("Untitled scene")
                            .font(egui::FontId::proportional(15.0))
                            .margin(vec2(8.0, 6.0))
                            .desired_width(f32::INFINITY),
                    );
                    if name != file.current.name {
                        file.current.name = name;
                    }
                    let mut desc = file.current.description.clone();
                    ui.add(
                        egui::TextEdit::multiline(&mut desc)
                            .hint_text("Add a description…")
                            .margin(vec2(8.0, 6.0))
                            .desired_rows(2)
                            .desired_width(f32::INFINITY),
                    );
                    if desc != file.current.description {
                        file.current.description = desc;
                    }

                    let location = match &file.current.path {
                        Some(p) => p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                        None => "Not saved yet".into(),
                    };
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if file.current.is_dirty() {
                            ui.label(RichText::new("●").size(9.0).color(WARN));
                            ui.label(RichText::new(format!("Unsaved changes · {location}")).size(11.5).color(MUTED));
                        } else {
                            ui.label(RichText::new(location).size(11.5).color(FAINT));
                        }
                    });

                    ui.horizontal(|ui| {
                        ui.spacing_mut().button_padding.x = 6.0;
                        let w = split(ui, 4);
                        let b = |ui: &mut egui::Ui, label: &str, hint: &str| {
                            let r = ui.add_sized([w, ROW_H], egui::Button::new(label));
                            if hint.is_empty() { r } else { r.on_hover_text(hint) }
                        };
                        if b(ui, "New", "").clicked() {
                            file.commands.write(SceneCommand::Load { scene: SceneFile::new("Untitled"), path: None, force: false });
                        }
                        if b(ui, "Open…", "⌘O / Ctrl+O, or drop a file on the window").clicked() {
                            file.commands.write(SceneCommand::Open);
                        }
                        if b(ui, "Save", "⌘S / Ctrl+S").clicked() {
                            file.commands.write(SceneCommand::Save);
                        }
                        if b(ui, "Save as…", "⇧⌘S / Shift+Ctrl+S").clicked() {
                            file.commands.write(SceneCommand::SaveAs);
                        }
                    });

                    ui.horizontal(|ui| {
                        let w = split(ui, 2);
                        let undo = ui.add_enabled_ui(history.can_undo() && !active, |ui| ui.add_sized([w, ROW_H], egui::Button::new("Undo"))).inner;
                        if undo.on_hover_text("⌘Z / Ctrl+Z").clicked() {
                            history_commands.write(HistoryCommand::Undo);
                        }
                        let redo = ui.add_enabled_ui(history.can_redo() && !active, |ui| ui.add_sized([w, ROW_H], egui::Button::new("Redo"))).inner;
                        if redo.on_hover_text("⇧⌘Z / Ctrl+Y").clicked() {
                            history_commands.write(HistoryCommand::Redo);
                        }
                    });

                    subhead(ui, "Examples");
                    ui.horizontal(|ui| {
                        let examples = builtin_scenes();
                        let idx = ui_state.example.get_or_insert(DEFAULT_SCENE);
                        let open_w = 64.0;
                        egui::ComboBox::from_id_salt("examples")
                            .width(ui.available_width() - open_w - ui.spacing().item_spacing.x)
                            .height(320.0)
                            .selected_text(examples[*idx].name.as_str())
                            .show_ui(ui, |ui| {
                                for (i, s) in examples.iter().enumerate() {
                                    ui.selectable_value(idx, i, s.name.as_str()).on_hover_text(&s.description);
                                }
                            });
                        if ui.add_sized([open_w, ROW_H], egui::Button::new("Open")).clicked() {
                            file.commands.write(SceneCommand::Load { scene: examples[*idx].clone(), path: None, force: false });
                        }
                    });
                });

                // ------------------------------------------------------------ Simulation
                section(ui, "Simulation", true, |ui| {
                    let mode = sim.state.mode;
                    ui.horizontal(|ui| {
                        let w = split(ui, 2);
                        let (label, command) = match mode {
                            SimMode::Edit => ("▶  Play", SimCommand::Play),
                            SimMode::Paused => ("▶  Resume", SimCommand::Play),
                            SimMode::Playing => ("⏸  Pause", SimCommand::Pause),
                        };
                        if ui.add_sized([w, ROW_H + 4.0], egui::Button::new(RichText::new(label).strong())).on_hover_text("Space").clicked() {
                            sim.commands.write(command);
                        }
                        let reset = ui
                            .add_enabled_ui(active, |ui| ui.add_sized([w, ROW_H + 4.0], egui::Button::new("⏹  Reset")))
                            .inner
                            .on_hover_text("Stop and put everything back where it started");
                        if reset.clicked() {
                            sim.commands.write(SimCommand::Reset);
                        }
                    });
                    let mut speed = sim.state.speed;
                    row(ui, "Speed", |ui| {
                        slider(ui, egui::Slider::new(&mut speed, SPEED_RANGE).logarithmic(true).suffix("×").max_decimals(3))
                    })
                    .on_hover_text("1× is real time");
                    row(ui, "", |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        for preset in [0.01, 0.1, 0.5, 1.0, 2.0, 5.0] {
                            if ui.small_button(format!("{preset}×")).clicked() {
                                speed = preset;
                            }
                        }
                    });
                    if speed != sim.state.speed {
                        sim.state.speed = speed;
                    }
                    ui.add_enabled_ui(!active, |ui| {
                        let mut gravity = file.current.gravity;
                        ui.checkbox(&mut gravity, "Gravity").on_hover_text("9.81 m/s² downward. Add a Ground for things to land on.");
                        if gravity != file.current.gravity {
                            file.current.gravity = gravity;
                        }
                        let mut friction = file.current.friction;
                        ui.checkbox(&mut friction, "Friction and air drag").on_hover_text(
                            "Pivots resist turning and sliding (each pivot's friction settings), and moving bodies feel air resistance. Turn off for an ideal, lossless world: a spinning rotor never stops. Surface friction between bodies in contact is always on.",
                        );
                        if friction != file.current.friction {
                            file.current.friction = friction;
                        }
                    });
                    match mode {
                        SimMode::Edit => {
                            ui.label(
                                RichText::new("Press Play to let everything move under the magnetic forces. Reset returns to this layout.")
                                    .size(11.5)
                                    .color(FAINT),
                            );
                        }
                        SimMode::Paused => {
                            ui.label(RichText::new(format!("Paused at {:.2} s", sim.state.time)).size(11.5).color(MUTED));
                        }
                        SimMode::Playing => {
                            let (achieved, wanted) = (sim.state.achieved, sim.state.speed);
                            let behind = achieved < 0.9 * wanted;
                            let text = if behind {
                                format!("{:.2} s · running at {achieved:.2}× (too heavy for {wanted}×)", sim.state.time)
                            } else {
                                format!("{:.2} s · running at {wanted}×", sim.state.time)
                            };
                            ui.label(RichText::new(text).size(11.5).color(if behind { WARN } else { MUTED }));
                        }
                    }
                });

                // ------------------------------------------------------------ Magnets
                section(ui, "Magnets", true, |ui| {
                    let mut list: Vec<(Entity, String, Shape)> = scene.magnets.iter().map(|(e, b, _, _)| (e, b.name.clone(), b.shape)).collect();
                    list.sort_by(|a, b| a.1.cmp(&b.1));
                    if list.is_empty() {
                        ui.label(RichText::new("No magnets yet. Add one below.").color(MUTED));
                    }
                    ui.scope(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for (e, name, shape) in list {
                            let selected = selection.contains(e);
                            if theme::list_item(ui, selected, &name, &detail(e, shape.name())).clicked() {
                                selection.click(e, extend, true);
                            }
                        }
                    });

                    ui.add_space(2.0);
                    ui.add_enabled_ui(!active, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            ui.label(RichText::new("Add").color(MUTED));
                            for kind in MagnetKind::ALL {
                                if ui.button(format!("+ {}", kind.label())).clicked() {
                                    let body = kind.body(&mut names);
                                    let focus = cameras.single().map(|c| c.focus).unwrap_or_default();
                                    let pos = free_spot(focus, body.shape.bounding_radius() as f32, &infos);
                                    let e = commands
                                        .spawn((body, Transform::from_translation(pos).with_rotation(kind.default_rotation())))
                                        .id();
                                    selection.set(Some(e));
                                }
                            }
                        });
                    });
                });

                // ------------------------------------------------------------ Objects
                section(ui, "Objects", true, |ui| {
                    let mut list: Vec<(Entity, String, &'static str)> =
                        scene.solids.iter().map(|(e, b, _, _)| (e, b.name.clone(), b.shape_name())).collect();
                    list.sort_by(|a, b| a.1.cmp(&b.1));
                    if list.is_empty() {
                        ui.label(
                            RichText::new("Non-magnetic things to glue magnets to, pivot, or collide with.").size(11.5).color(FAINT),
                        );
                    }
                    ui.scope(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for (e, name, kind) in list {
                            let selected = selection.contains(e);
                            if theme::list_item(ui, selected, &name, &detail(e, kind)).clicked() {
                                selection.click(e, extend, true);
                            }
                        }
                    });
                    ui.add_space(2.0);
                    ui.add_enabled_ui(!active, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            ui.label(RichText::new("Add").color(MUTED));
                            for kind in SolidKind::ALL {
                                if ui.button(format!("+ {}", kind.label())).clicked() {
                                    let body = kind.body(&mut names);
                                    let focus = cameras.single().map(|c| c.focus).unwrap_or_default();
                                    let pos = match pick_shape(None, Some(&body)) {
                                        Some(shape) => free_spot(focus, shape.bounding_radius() as f32, &infos),
                                        // The ground goes under everything already there.
                                        None => {
                                            let lowest = infos.values().map(|i| i.position.y - i.radius).fold(0.0, f32::min);
                                            Vec3::new(0.0, (lowest - 0.5).floor(), 0.0)
                                        }
                                    };
                                    if body.is_ground() && !file.current.gravity {
                                        file.current.gravity = true;
                                        file.toasts.info(now, "Gravity turned on, so things can rest on the ground");
                                    }
                                    let physical = Physical { immovable: body.is_ground(), ..Physical::of(body.material) };
                                    let transform = Transform::from_translation(pos).with_rotation(kind.default_rotation());
                                    selection.set(Some(commands.spawn((body, physical, transform)).id()));
                                }
                            }
                        });
                    });
                });

                // ------------------------------------------------------------ Pivots
                section(ui, "Pivots", true, |ui| {
                    let mut list: Vec<(Entity, String, &'static str)> =
                        scene.joints.iter().map(|(e, j, _)| (e, j.name.clone(), j.kind_label())).collect();
                    list.sort_by(|a, b| a.1.cmp(&b.1));
                    if list.is_empty() {
                        ui.label(
                            RichText::new("A hinge lets a body spin like a rotor on a bearing; a slider lets it travel along a rail.")
                                .size(11.5)
                                .color(FAINT),
                        );
                    }
                    ui.scope(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for (e, name, kind) in list {
                            let selected = selection.contains(e);
                            if theme::list_item(ui, selected, &name, &detail(e, kind)).clicked() {
                                selection.click(e, extend, true);
                            }
                        }
                    });
                    ui.add_space(2.0);
                    ui.add_enabled_ui(!active, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            ui.label(RichText::new("Add").color(MUTED));
                            // With a body selected, the new pivot goes through its centre.
                            let on = selection.primary().filter(|e| infos.contains_key(e));
                            for (kind, label) in [(JointKind::Hinge, "Hinge"), (JointKind::Slider, "Slider")] {
                                let hint = match on.and_then(|e| infos.get(&e)) {
                                    Some(info) => format!("Through the centre of {}", info.name),
                                    None => "Select a body first to attach the pivot to it".to_string(),
                                };
                                if ui.button(format!("+ {label}")).on_hover_text(hint).clicked() {
                                    let focus = cameras.single().map(|c| c.focus).unwrap_or_default();
                                    selection.set(Some(spawn_joint(&mut commands, &mut names, kind, on, &infos, focus)));
                                }
                            }
                        });
                    });
                });

                // ------------------------------------------------------------ Groups
                let mut groups: Vec<(String, Vec<Entity>)> = Vec::new();
                for (e, g) in &group_of {
                    match groups.iter_mut().find(|(name, _)| name == g) {
                        Some((_, members)) => members.push(*e),
                        None => groups.push((g.clone(), vec![*e])),
                    }
                }
                groups.sort_by(|a, b| a.0.cmp(&b.0));
                if !groups.is_empty() {
                    section(ui, "Groups", true, |ui| {
                        ui.scope(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            for (name, members) in &groups {
                                let selected = members.iter().all(|m| selection.contains(*m));
                                let count = format!("{} item{}", members.len(), if members.len() == 1 { "" } else { "s" });
                                if theme::list_item(ui, selected, name, &count).clicked() {
                                    if !extend {
                                        selection.clear();
                                    }
                                    for m in members {
                                        selection.add(*m);
                                    }
                                }
                            }
                        });
                        ui.label(
                            RichText::new("Clicking any member in the view selects its whole group; double-click to pick out one.")
                                .size(11.5)
                                .color(FAINT),
                        );
                    });
                }

                // ------------------------------------------------------------ Inspector
                if selection.len() > 1 {
                    section(ui, &format!("{} selected", selection.len()), true, |ui| {
                        ui.add_enabled_ui(!active, |ui| {
                            multi_inspector(ui, &mut selection, &mut scene, &body_names, &mut commands, &mut file.toasts, now, &mut edit_commands);
                        });
                    });
                } else if let Some(entity) = selection.single() {
                    let motion = sim.state.velocity(entity);
                    if let Ok((_, mut body, mut transform, mut physical)) = scene.magnets.get_mut(entity) {
                        let mut actions = Actions::default();
                        let mut ring = false;
                        let parent = physical.glued_to.and_then(|e| infos.get(&e));
                        if ui_state.ring_for != Some(entity) {
                            // A different magnet: start the ring where this one already is.
                            ui_state.ring_for = Some(entity);
                            let (centre, axis) = ring_centre(&transform, parent);
                            let arm = transform.translation - centre;
                            let radial = (arm - axis * arm.dot(axis)).length();
                            ui_state.ring_radius = if radial > 0.05 { (radial * 100.0).round() / 100.0 } else { 3.0 };
                        }
                        section(ui, "Selected magnet", true, |ui| {
                            motion_readout(ui, active, motion);
                            ui.add_enabled_ui(!active, |ui| {
                                let (mut b, mut t, mut p) = (body.clone(), *transform, physical.clone());
                                inspector(ui, &mut b, &mut t);
                                if b.remanence != body.remanence {
                                    // The material buttons change what the magnet is made of.
                                    if let Some(density) = magnet_density(b.remanence) {
                                        p.density = density;
                                    }
                                }
                                physical_rows(ui, &mut p, Some(b.shape.volume()), entity, &body_names);
                                ui.add_space(4.0);
                                let open = egui::CollapsingHeader::new(RichText::new("Make a ring").strong().color(TEXT))
                                    .id_salt("make_ring")
                                    .show(ui, |ui| {
                                        let around = match parent {
                                            Some(p) => format!("Around the centre of {}, on its axis.", p.name),
                                            None => "Around the scene's vertical axis. Glue the magnet to a disc or plate to ring it round that instead.".to_string(),
                                        };
                                        ui.label(RichText::new(around).size(11.5).color(FAINT));
                                        row(ui, "Magnets", |ui| ui.add(egui::DragValue::new(&mut ui_state.ring_count).range(2..=128).speed(0.1)));
                                        row(ui, "Radius", |ui| {
                                            ui.add(egui::DragValue::new(&mut ui_state.ring_radius).range(0.1..=200.0).speed(0.02).max_decimals(2).suffix(" cm"))
                                        })
                                        .on_hover_text("From the ring's centre to each magnet's centre");
                                        let spacing = std::f32::consts::TAU * ui_state.ring_radius / ui_state.ring_count.max(1) as f32;
                                        let width = 2.0 * b.shape.half_extents().max_element() as f32;
                                        let crowded = spacing < width;
                                        row(ui, "", |ui| {
                                            let text = format!("{spacing:.2} cm between centres");
                                            ui.label(RichText::new(text).size(11.5).color(if crowded { WARN } else { FAINT }));
                                        });
                                        row(ui, "North", |ui| {
                                            let f = ui_state.ring_facing;
                                            let opts = [
                                                ("Outward", f == RingFacing::Outward),
                                                ("Along axis", f == RingFacing::AlongAxis),
                                                ("As now", f == RingFacing::AsIs),
                                            ];
                                            if let Some(i) = segmented(ui, &opts) {
                                                ui_state.ring_facing = [RingFacing::Outward, RingFacing::AlongAxis, RingFacing::AsIs][i];
                                            }
                                        });
                                        row(ui, "", |ui| ui.checkbox(&mut ui_state.ring_alternate, "Alternate poles"));
                                        ring = ui
                                            .add_sized([ui.available_width(), ROW_H], egui::Button::new(format!("Make ring of {}", ui_state.ring_count)))
                                            .on_hover_text("Moves this magnet onto the ring and adds the rest, as a group. They keep this magnet's glue.")
                                            .clicked();
                                        if crowded {
                                            ui.label(RichText::new("The magnets will overlap at this radius.").size(11.5).color(WARN));
                                        }
                                    })
                                    .body_returned
                                    .is_some();
                                if open {
                                    let plan = ring_plan(&t, &b, parent, &ui_state);
                                    ring_preview.0 = Some((plan, b.shape, b.direction.normalize_or_zero().as_vec3()));
                                }
                                actions = action_buttons(ui, Some("Add hinge"));
                                if b != *body {
                                    *body = b;
                                }
                                if t != *transform {
                                    *transform = t;
                                }
                                if p != *physical {
                                    *physical = p;
                                }
                            });
                        });
                        let (body, transform, physical) = (body.clone(), *transform, physical.clone());
                        if actions.focus {
                            if let Ok(mut cam) = cameras.single_mut() {
                                cam.focus = transform.translation;
                            }
                        }
                        if actions.duplicate {
                            edit_commands.write(EditCommand::Duplicate);
                        }
                        if actions.pivot {
                            let j = spawn_joint(&mut commands, &mut names, JointKind::Hinge, Some(entity), &infos, Vec3::ZERO);
                            selection.set(Some(j));
                        }
                        if ring {
                            let parent = physical.glued_to.and_then(|e| infos.get(&e));
                            let plan = ring_plan(&transform, &body, parent, &ui_state);
                            let group = names.next("Ring");
                            let base = body.name.trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ').to_string();
                            selection.clear();
                            for (k, (pose, flip)) in plan.poses.iter().zip(&plan.flips).enumerate() {
                                let member = if k == 0 {
                                    // The original magnet becomes the first of the ring.
                                    if let Ok((_, _, mut t, _)) = scene.magnets.get_mut(entity) {
                                        *t = *pose;
                                    }
                                    commands.entity(entity).insert(Group(Some(group.clone())));
                                    entity
                                } else {
                                    let mut copy = body.clone();
                                    copy.name = names.next(if base.is_empty() { "Magnet" } else { &base });
                                    if *flip {
                                        copy.direction = -copy.direction;
                                    }
                                    commands.spawn((copy, physical.clone(), *pose, Group(Some(group.clone())))).id()
                                };
                                selection.add(member);
                            }
                            selection.add(entity);
                            let n = plan.poses.len();
                            if ui_state.ring_alternate && n % 2 == 1 {
                                file.toasts.info(now, "An odd number of magnets can't alternate all the way round: two neighbours match");
                            } else {
                                file.toasts.info(now, format!("Made {group}: {n} magnets, grouped and selected"));
                            }
                        }
                        if actions.delete {
                            commands.entity(entity).despawn();
                            selection.clear();
                        }
                    } else if let Ok((_, mut body, mut transform, mut physical)) = scene.solids.get_mut(entity) {
                        let mut actions = Actions::default();
                        let mut glue_touching = false;
                        section(ui, "Selected object", true, |ui| {
                            motion_readout(ui, active, motion);
                            ui.add_enabled_ui(!active, |ui| {
                                let (mut b, mut t, mut p) = (body.clone(), *transform, physical.clone());
                                solid_inspector(ui, &mut b, &mut t, &mut p);
                                if b.is_ground() {
                                    ui.label(RichText::new("The ground is infinite and never moves.").size(11.5).color(FAINT));
                                    contact_rows(ui, &mut p);
                                } else {
                                    let volume = pick_shape(None, Some(&b)).map(|s| s.volume());
                                    physical_rows(ui, &mut p, volume, entity, &body_names);
                                    ui.add_space(4.0);
                                    glue_touching = ui
                                        .add_sized([ui.available_width(), ROW_H], egui::Button::new("Glue magnets touching it"))
                                        .on_hover_text("Glue every magnet resting on or against this object to it, so they move with it as one piece")
                                        .clicked();
                                }
                                actions = action_buttons(ui, (!b.is_ground()).then_some("Add hinge"));
                                if b != *body {
                                    *body = b;
                                }
                                if t != *transform {
                                    *transform = t;
                                }
                                if p != *physical {
                                    *physical = p;
                                }
                            });
                        });
                        let (body, transform) = (body.clone(), *transform);
                        if glue_touching {
                            let shape = pick_shape(None, Some(&body));
                            let mut count = 0;
                            for (_, magnet, t, mut p) in scene.magnets.iter_mut() {
                                if p.glued_to != Some(entity) && touches(&magnet.shape, &t, shape.as_ref(), &transform) {
                                    p.glued_to = Some(entity);
                                    count += 1;
                                }
                            }
                            let message = match count {
                                0 => "No unglued magnets are touching it".to_string(),
                                1 => format!("Glued 1 magnet to {}", body.name),
                                n => format!("Glued {n} magnets to {}", body.name),
                            };
                            file.toasts.info(now, message);
                        }
                        if actions.focus {
                            if let Ok(mut cam) = cameras.single_mut() {
                                cam.focus = transform.translation;
                            }
                        }
                        if actions.duplicate {
                            edit_commands.write(EditCommand::Duplicate);
                        }
                        if actions.pivot {
                            let j = spawn_joint(&mut commands, &mut names, JointKind::Hinge, Some(entity), &infos, Vec3::ZERO);
                            selection.set(Some(j));
                        }
                        if actions.delete {
                            commands.entity(entity).despawn();
                            selection.clear();
                        }
                    } else if let Ok((_, mut joint, mut transform)) = scene.joints.get_mut(entity) {
                        let mut actions = Actions::default();
                        section(ui, "Selected pivot", true, |ui| {
                            ui.add_enabled_ui(!active, |ui| {
                                let (mut j, mut t) = (joint.clone(), *transform);
                                joint_inspector(ui, &mut j, &mut t, &body_names, &infos);
                                actions = action_buttons(ui, None);
                                if j != *joint {
                                    *joint = j;
                                }
                                if t != *transform {
                                    *transform = t;
                                }
                            });
                        });
                        if actions.focus {
                            if let Ok(mut cam) = cameras.single_mut() {
                                cam.focus = transform.translation;
                            }
                        }
                        if actions.delete {
                            commands.entity(entity).despawn();
                            selection.clear();
                        }
                    }
                }

                // ------------------------------------------------------------ Field lines
                section(ui, "Field lines", true, |ui| {
                    let mut v = view.clone();
                    let mut tr = trace.clone();
                    ui.checkbox(&mut v.show_lines, "Show field lines");
                    ui.add_enabled_ui(v.show_lines, |ui| {
                        row(ui, "Lines", |ui| slider(ui, egui::Slider::new(&mut tr.line_count, 10..=800).logarithmic(true)));
                        row(ui, "Extent", |ui| slider(ui, egui::Slider::new(&mut tr.extent, 1.5..=8.0).max_decimals(1)))
                            .on_hover_text("How far lines are followed, relative to the size of the scene.");
                        row(ui, "Accuracy", |ui| slider(ui, egui::Slider::new(&mut tr.quality, 0.5..=3.0).max_decimals(1)))
                            .on_hover_text("Smaller integration steps (slower, smoother lines).");
                        row(ui, "Width", |ui| {
                            slider(ui, egui::Slider::new(&mut v.line_width, 0.5..=5.0).max_decimals(1).suffix(" px"))
                        });
                        row(ui, "Arrows", |ui| {
                            ui.checkbox(&mut v.show_arrows, "");
                            ui.add_enabled(
                                v.show_arrows,
                                egui::DragValue::new(&mut v.arrow_spacing)
                                    .range(0.5..=10.0)
                                    .speed(0.05)
                                    .prefix("every ")
                                    .suffix(" cm"),
                            );
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Colour").color(MUTED));
                            ui.label(RichText::new("field strength |B|").size(11.5).color(FAINT));
                        });
                        legend(ui, &mut v);
                    });
                    view.set_if_neq(v);
                    trace.set_if_neq(tr);
                });

                // ------------------------------------------------------------ Display
                section(ui, "Display", false, |ui| {
                    let mut v = view.clone();
                    ui.checkbox(&mut v.show_grid, "Floor grid").on_hover_text("1 cm cells");
                    ui.checkbox(&mut v.show_magnetization, "Magnetization arrows");
                    view.set_if_neq(v);
                    let mut e = edit.clone();
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut e.snap_to_grid, "Snap to grid every")
                            .on_hover_text("G. Dragged bodies line their edges up with the grid, and rotate in 15° steps.");
                        ui.add_enabled(e.snap_to_grid, egui::DragValue::new(&mut e.grid).range(0.05..=10.0).speed(0.01).suffix(" cm"));
                    });
                    ui.checkbox(&mut e.snap_to_surfaces, "Snap onto objects when dragging")
                        .on_hover_text("A dragged body sits flush on whatever object is under the cursor");
                    ui.add_enabled_ui(e.snap_to_surfaces, |ui| {
                        ui.checkbox(&mut e.glue_on_snap, "Glue when dropped onto an object")
                            .on_hover_text("So it moves with the object when the simulation runs");
                    });
                    edit.set_if_neq(e);
                });

                // ------------------------------------------------------------ Share
                section(ui, "Share", false, |ui| {
                    ui.label(
                        RichText::new("A share code is the whole scene as one line of text: paste it into a chat, an issue, anywhere.")
                            .color(MUTED),
                    );
                    if ui.add_sized([ui.available_width(), ROW_H], egui::Button::new("Copy share code")).clicked() {
                        file.commands.write(SceneCommand::Share);
                    }
                    ui.add_space(4.0);
                    ui.add(
                        egui::TextEdit::multiline(&mut ui_state.paste)
                            .hint_text("Paste a share code (FROLIC1:…) or scene JSON")
                            .margin(vec2(8.0, 6.0))
                            .desired_rows(2)
                            .desired_width(f32::INFINITY),
                    );
                    let enabled = !ui_state.paste.trim().is_empty();
                    if ui.add_enabled(enabled, egui::Button::new("Open pasted scene").min_size(vec2(0.0, ROW_H))).clicked() {
                        match SceneFile::parse_any(&ui_state.paste) {
                            Ok(scene) => {
                                file.commands.write(SceneCommand::Load { scene, path: None, force: false });
                                ui_state.paste.clear();
                            }
                            Err(e) => file.toasts.error(now, format!("Couldn't open that: {e}")),
                        }
                    }
                    ui.label(
                        RichText::new("Scene files (.frolic.json) can be shared directly too. To add one to the public gallery, open a pull request adding it to the repo's scenes/ folder.")
                            .size(11.5)
                            .color(FAINT),
                    );
                });

                // ------------------------------------------------------------ Help
                section(ui, "Controls", false, |ui| {
                    egui::Grid::new("controls").num_columns(2).spacing(vec2(12.0, 8.0)).show(ui, |ui| {
                        for (k, d) in [
                            ("Space", "play / pause the simulation"),
                            ("Drag", "slide the selection, with whatever is glued to it"),
                            ("⌘ / Ctrl + click", "add to or remove from the selection"),
                            ("⌘ / Ctrl + drag", "select everything in a box"),
                            ("⌘A / Ctrl+A", "select all"),
                            ("⌘Z / Ctrl+Z", "undo (⇧ to redo)"),
                            ("Shift + drag", "move it up / down"),
                            ("⌥ / Alt + drag", "rotate it"),
                            ("Drag empty space", "orbit the camera"),
                            ("Right-drag", "pan"),
                            ("Scroll / pinch", "zoom"),
                            ("Q  E", "turn selection 15°"),
                            ("F", "focus camera on selection"),
                            ("⌘D / Ctrl+D", "duplicate selection"),
                            ("⌘G / Ctrl+G", "group selection (⇧ to ungroup)"),
                            ("Double-click", "pick one member out of a group"),
                            ("G", "grid snapping on / off"),
                            ("Delete", "remove selection"),
                        ] {
                            theme::kbd(ui, k);
                            ui.label(RichText::new(d).color(MUTED));
                            ui.end_row();
                        }
                    });
                });
            });
        });

    // Confirm before replacing unsaved work.
    if let Some((scene, _)) = &file.pending.0 {
        let incoming = if scene.name.is_empty() { "Untitled".to_string() } else { scene.name.clone() };
        let current = if file.current.name.is_empty() { "Untitled".to_string() } else { file.current.name.clone() };
        let mut decision = None;
        egui::Window::new("Unsaved changes")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(&ctx, |ui| {
                ui.label(format!("“{current}” has unsaved changes."));
                ui.label(RichText::new(format!("Discard them and open “{incoming}”?")).color(MUTED));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Discard and open").color(ERROR)).clicked() {
                        decision = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        decision = Some(false);
                    }
                });
            });
        match decision {
            Some(true) => {
                if let Some((scene, path)) = file.pending.0.take() {
                    file.commands.write(SceneCommand::Load { scene, path, force: true });
                }
            }
            Some(false) => file.pending.0 = None,
            None => {}
        }
    }

    // Transient notification.
    if let Some((msg, is_error, at)) = &file.toasts.message {
        let ttl = if *is_error { Duration::from_secs(8) } else { Duration::from_secs(4) };
        if now.saturating_sub(*at) < ttl {
            egui::Area::new(egui::Id::new("toast"))
                .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -24.0])
                .interactable(false)
                .show(&ctx, |ui| {
                    egui::Frame::popup(ui.style()).inner_margin(Margin::symmetric(14, 10)).show(ui, |ui| {
                        let text = RichText::new(msg.as_str());
                        ui.label(if *is_error { text.color(ERROR) } else { text });
                    });
                });
        }
    }

    // The rubber band of a box selection.
    if let Some((a, b)) = drag.box_rect() {
        let rect = egui::Rect::from_two_pos(egui::pos2(a.x, a.y), egui::pos2(b.x, b.y));
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("box_select")));
        painter.rect_filled(rect, 2, Color32::from_rgba_unmultiplied(255, 216, 77, 18));
        painter.rect_stroke(rect, 2, egui::Stroke::new(1.0, Color32::from_rgb(255, 216, 77)), egui::StrokeKind::Inside);
    }

    ui_state.pointer_over = ctx.is_pointer_over_area() || ctx.wants_pointer_input();
    ui_state.keyboard = ctx.wants_keyboard_input();
}

fn inspector(ui: &mut egui::Ui, b: &mut MagnetBody, t: &mut Transform) {
    // Tighter padding so three value boxes fit on one row.
    ui.spacing_mut().button_padding.x = 6.0;
    row(ui, "Name", |ui| ui.add(egui::TextEdit::singleline(&mut b.name).margin(vec2(8.0, 4.0)).desired_width(f32::INFINITY)));
    shape_rows(ui, &mut b.shape);
    placement_rows(ui, t);

    // Magnetization.
    subhead(ui, "Magnetization");
    row(ui, "Strength", |ui| slider(ui, egui::Slider::new(&mut b.remanence, 0.0..=1.5).suffix(" T").max_decimals(2)))
        .on_hover_text("Remanence Br");
    row(ui, "Material", |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
            for (label, hint, br) in [
                ("Ferrite", "Ferrite, 0.4 T", 0.4),
                ("AlNiCo", "AlNiCo, 1.2 T", 1.2),
                ("N35", "NdFeB N35, 1.2 T", 1.2),
                ("N42", "NdFeB N42, 1.3 T", 1.3),
                ("N52", "NdFeB N52, 1.45 T", 1.45),
            ] {
                if ui.small_button(label).on_hover_text(hint).clicked() {
                    b.remanence = br;
                }
            }
        });
    });
    row(ui, "North", |ui| {
        let dirs = [
            ("+X", DVec3::X),
            ("−X", DVec3::NEG_X),
            ("+Y", DVec3::Y),
            ("−Y", DVec3::NEG_Y),
            ("+Z", DVec3::Z),
            ("−Z", DVec3::NEG_Z),
        ];
        let opts: Vec<(&str, bool)> =
            dirs.iter().map(|(l, d)| (*l, (b.direction.normalize_or_zero() - *d).length() < 1e-6)).collect();
        if let Some(i) = segmented(ui, &opts) {
            b.direction = dirs[i].1;
        }
    });
    row(ui, "Custom", |ui| {
        let mut d = b.direction;
        let mut c = false;
        let w = split(ui, 3);
        for (axis, v) in ["x ", "y ", "z "].into_iter().zip([&mut d.x, &mut d.y, &mut d.z]) {
            c |= ui
                .add_sized([w, ROW_H], egui::DragValue::new(v).speed(0.01).range(-1.0..=1.0).prefix(axis).max_decimals(2))
                .changed();
        }
        if c && d.length() > 1e-3 {
            b.direction = d;
        }
    });
    row(ui, "", |ui| {
        if ui.small_button("Flip N / S").clicked() {
            b.direction = -b.direction;
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new("south").size(11.5).color(MUTED));
            ui.label(RichText::new("■").color(SOUTH));
            ui.label(RichText::new("north").size(11.5).color(MUTED));
            ui.label(RichText::new("■").color(NORTH));
        });
    });

}

/// Density (g/cm³) that goes with the remanence presets in the magnet inspector.
fn magnet_density(remanence: f64) -> Option<f64> {
    [(0.4, 4.9), (1.2, 7.4), (1.3, 7.5), (1.45, 7.6)].into_iter().find(|(br, _)| *br == remanence).map(|(_, d)| d)
}

fn shape_rows(ui: &mut egui::Ui, shape: &mut Shape) {
    let r = shape.bounding_radius() / 2.0;
    let shapes = [
        ("Block", Shape::Cuboid { size: DVec3::splat(r * 1.6) }),
        ("Cylinder", Shape::Cylinder { radius: r, height: 2.0 * r }),
        ("Sphere", Shape::Sphere { radius: r }),
        ("Donut", Shape::Ring { inner_radius: 0.4 * r, outer_radius: r, height: 0.5 * r }),
        ("Torus", Shape::Torus { major_radius: 0.7 * r, minor_radius: 0.3 * r }),
        ("Arc", Shape::Arc { inner_radius: 1.4 * r, outer_radius: 2.0 * r, height: r, angle: std::f64::consts::FRAC_PI_3 }),
    ];
    // Two rows of three, so that every name fits.
    for (label, choices) in [("Shape", &shapes[..3]), ("", &shapes[3..])] {
        row(ui, label, |ui| {
            let same = |s: &Shape| std::mem::discriminant(&*shape) == std::mem::discriminant(s);
            let opts: Vec<(&str, bool)> = choices.iter().map(|(l, s)| (*l, same(s))).collect();
            if let Some(i) = segmented(ui, &opts) {
                if !same(&choices[i].1) {
                    *shape = choices[i].1;
                }
            }
        });
    }
    match shape {
        Shape::Cuboid { size } => {
            row(ui, "Size", |ui| {
                let w = split(ui, 3);
                for (axis, v) in ["x ", "y ", "z "].into_iter().zip([&mut size.x, &mut size.y, &mut size.z]) {
                    ui.add_sized([w, ROW_H], len(v).prefix(axis));
                }
            });
        }
        Shape::Cylinder { radius, height } => {
            row(ui, "Radius", |ui| ui.add(len(radius).suffix(" cm")));
            row(ui, "Height", |ui| ui.add(len(height).suffix(" cm")));
        }
        Shape::Sphere { radius } => {
            row(ui, "Radius", |ui| ui.add(len(radius).suffix(" cm")));
        }
        Shape::Ring { inner_radius, outer_radius, height } => {
            row(ui, "Outer radius", |ui| ui.add(len(outer_radius).suffix(" cm")));
            row(ui, "Hole radius", |ui| ui.add(len(inner_radius).suffix(" cm")));
            row(ui, "Height", |ui| ui.add(len(height).suffix(" cm")));
            // Keep a wall at least 0.05 cm thick.
            *inner_radius = inner_radius.min(*outer_radius - 0.05).max(0.01);
        }
        Shape::Torus { major_radius, minor_radius } => {
            row(ui, "Ring radius", |ui| ui.add(len(major_radius).suffix(" cm")))
                .on_hover_text("From the centre of the hole to the centre of the tube");
            row(ui, "Tube radius", |ui| ui.add(len(minor_radius).suffix(" cm")));
            // The tube mustn't swallow the hole.
            *minor_radius = minor_radius.min(*major_radius - 0.05).max(0.01);
        }
        Shape::Arc { inner_radius, outer_radius, height, angle } => {
            row(ui, "Outer radius", |ui| ui.add(len(outer_radius).suffix(" cm")))
                .on_hover_text("Radii are measured from the centre of the ring the arc is cut from");
            row(ui, "Inner radius", |ui| ui.add(len(inner_radius).suffix(" cm")));
            row(ui, "Height", |ui| ui.add(len(height).suffix(" cm")));
            let mut degrees = angle.to_degrees();
            let span = egui::DragValue::new(&mut degrees).range(1.0..=359.0).speed(0.5).max_decimals(1).suffix("°");
            if row(ui, "Angle", |ui| ui.add(span)).changed() {
                *angle = degrees.to_radians();
            }
            // Keep a wall at least 0.05 cm thick.
            *inner_radius = inner_radius.min(*outer_radius - 0.05).max(0.01);
        }
    }
}

fn position_row(ui: &mut egui::Ui, t: &mut Transform) {
    row(ui, "Position", |ui| {
        let w = split(ui, 3);
        for (axis, v) in ["x ", "y ", "z "].into_iter().zip(t.translation.as_mut()) {
            ui.add_sized([w, ROW_H], egui::DragValue::new(v).speed(0.02).prefix(axis).max_decimals(2));
        }
    });
}

fn placement_rows(ui: &mut egui::Ui, t: &mut Transform) {
    subhead(ui, "Placement");
    position_row(ui, t);
    let (yaw, pitch, roll) = euler_yxz(t.rotation);
    let mut deg = [yaw.to_degrees(), pitch.to_degrees(), roll.to_degrees()];
    let mut changed = false;
    for (label, v) in ["Yaw", "Pitch", "Roll"].into_iter().zip(deg.iter_mut()) {
        changed |= row(ui, label, |ui| slider(ui, egui::Slider::new(v, -180.0..=180.0).suffix("°").max_decimals(1)))
            .changed();
    }
    if changed {
        t.rotation = Quat::from_euler(EulerRot::YXZ, deg[0].to_radians(), deg[1].to_radians(), deg[2].to_radians());
    }
    row(ui, "", |ui| {
        if ui.small_button("Reset rotation").clicked() {
            t.rotation = Quat::IDENTITY;
        }
        if ui.small_button("Drop to floor").on_hover_text("Set y = 0").clicked() {
            t.translation.y = 0.0;
        }
    });
}

/// How a body behaves when the simulation runs: mass, whether it can move, what it is
/// glued to, and how it behaves in contact.
fn physical_rows(ui: &mut egui::Ui, p: &mut Physical, volume: Option<f64>, me: Entity, bodies: &[(Entity, String)]) {
    subhead(ui, "Physics");
    row(ui, "Motion", |ui| {
        if let Some(i) = segmented(ui, &[("Free to move", !p.immovable), ("Immovable", p.immovable)]) {
            p.immovable = i == 1;
        }
    });
    row(ui, "Glued to", |ui| {
        let current = p.glued_to.and_then(|e| bodies.iter().find(|(b, _)| *b == e)).map_or("Nothing", |(_, n)| n.as_str());
        egui::ComboBox::from_id_salt("glued_to").width(ui.available_width()).height(420.0).selected_text(current).show_ui(ui, |ui| {
            ui.selectable_value(&mut p.glued_to, None, "Nothing");
            for (e, name) in bodies.iter().filter(|(e, _)| *e != me) {
                ui.selectable_value(&mut p.glued_to, Some(*e), name.as_str());
            }
        });
    });
    if p.glued_to.is_some() {
        ui.label(
            RichText::new("Glued bodies move as one rigid piece. If any of them is immovable, none of them moves.")
                .size(11.5)
                .color(FAINT),
        );
    }
    row(ui, "Density", |ui| {
        ui.add(egui::DragValue::new(&mut p.density).range(0.05..=25.0).speed(0.01).max_decimals(2).suffix(" g/cm³"));
        if let Some(v) = volume {
            ui.label(RichText::new(format_mass(v * p.density)).color(MUTED));
        }
    });
    contact_rows(ui, p);
}

fn contact_rows(ui: &mut egui::Ui, p: &mut Physical) {
    row(ui, "Friction", |ui| slider(ui, egui::Slider::new(&mut p.friction, 0.0..=1.5).max_decimals(2)))
        .on_hover_text("How much surfaces grip when they slide against each other");
    row(ui, "Bounce", |ui| slider(ui, egui::Slider::new(&mut p.restitution, 0.0..=1.0).max_decimals(2)))
        .on_hover_text("0: collisions are dead stops. 1: perfectly elastic.");
}

fn format_mass(grams: f64) -> String {
    if grams >= 1000.0 {
        format!("{:.2} kg", grams / 1000.0)
    } else if grams >= 10.0 {
        format!("{grams:.0} g")
    } else {
        format!("{grams:.1} g")
    }
}

fn solid_inspector(ui: &mut egui::Ui, b: &mut SolidBody, t: &mut Transform, p: &mut Physical) {
    ui.spacing_mut().button_padding.x = 6.0;
    row(ui, "Name", |ui| ui.add(egui::TextEdit::singleline(&mut b.name).margin(vec2(8.0, 4.0)).desired_width(f32::INFINITY)));
    if let BodyShape::Solid(shape) = &mut b.shape {
        shape_rows(ui, shape);
    }
    row(ui, "Material", |ui| {
        let before = b.material;
        egui::ComboBox::from_id_salt("material").width(ui.available_width()).selected_text(b.material.label()).show_ui(ui, |ui| {
            for m in Material::ALL {
                ui.selectable_value(&mut b.material, m, m.label());
            }
        });
        if b.material != before {
            // Take on the new material's weight and feel; keep how the body is attached.
            *p = Physical { immovable: p.immovable, glued_to: p.glued_to, ..Physical::of(b.material) };
        }
    });
    placement_rows(ui, t);
}

fn joint_inspector(
    ui: &mut egui::Ui,
    j: &mut Joint,
    t: &mut Transform,
    bodies: &[(Entity, String)],
    infos: &HashMap<Entity, BodyInfo>,
) {
    ui.spacing_mut().button_padding.x = 6.0;
    let hinge = j.kind == JointKind::Hinge;
    row(ui, "Name", |ui| ui.add(egui::TextEdit::singleline(&mut j.name).margin(vec2(8.0, 4.0)).desired_width(f32::INFINITY)));
    row(ui, "Type", |ui| {
        if let Some(i) = segmented(ui, &[("Hinge (spins)", hinge), ("Slider (slides)", !hinge)]) {
            let kind = [JointKind::Hinge, JointKind::Slider][i];
            if kind != j.kind {
                // Friction, limits and motor settings mean different things for the two.
                *j = Joint { name: j.name.clone(), base: j.base, ..Joint::new("", kind, j.body) };
            }
        }
    });
    let name_of = |e: Option<Entity>, none: &'static str| {
        e.and_then(|e| bodies.iter().find(|(b, _)| *b == e)).map_or(none, |(_, n)| n.as_str()).to_string()
    };
    row(ui, "Moves", |ui| {
        egui::ComboBox::from_id_salt("joint_body").width(ui.available_width()).selected_text(name_of(j.body, "Nothing yet")).show_ui(ui, |ui| {
            ui.selectable_value(&mut j.body, None, "Nothing yet");
            for (e, name) in bodies {
                ui.selectable_value(&mut j.body, Some(*e), name.as_str());
            }
        });
    });
    row(ui, "Mounted on", |ui| {
        egui::ComboBox::from_id_salt("joint_base").width(ui.available_width()).selected_text(name_of(j.base, "The world (fixed)")).show_ui(ui, |ui| {
            ui.selectable_value(&mut j.base, None, "The world (fixed)");
            for (e, name) in bodies.iter().filter(|(e, _)| Some(*e) != j.body) {
                ui.selectable_value(&mut j.base, Some(*e), name.as_str());
            }
        });
    });
    if j.base == j.body {
        j.base = None;
    }

    subhead(ui, "Placement");
    position_row(ui, t);
    row(ui, "", |ui| {
        let target = j.body.and_then(|e| infos.get(&e));
        if ui.add_enabled(target.is_some(), egui::Button::new("Centre on its body").small()).clicked() {
            if let Some(info) = target {
                t.translation = info.position;
            }
        }
    });
    let axis = joint_axis(t);
    row(ui, "Axis", |ui| {
        let dirs = [("X", Vec3::X), ("Y", Vec3::Y), ("Z", Vec3::Z)];
        let opts: Vec<(&str, bool)> = dirs.iter().map(|(l, d)| (*l, axis.dot(*d).abs() > 0.9999)).collect();
        if let Some(i) = segmented(ui, &opts) {
            t.rotation = Quat::from_rotation_arc(Vec3::Y, dirs[i].1);
        }
    });
    row(ui, "Custom", |ui| {
        let mut d = axis;
        let mut changed = false;
        let w = split(ui, 3);
        for (label, v) in ["x ", "y ", "z "].into_iter().zip(d.as_mut()) {
            changed |= ui
                .add_sized([w, ROW_H], egui::DragValue::new(v).speed(0.01).range(-1.0..=1.0).prefix(label).max_decimals(2))
                .changed();
        }
        if changed && d.length() > 1e-3 {
            t.rotation = Quat::from_rotation_arc(Vec3::Y, d.normalize());
        }
    });
    ui.label(
        RichText::new(if hinge { "The body spins about this axis." } else { "The body slides along this axis." })
            .size(11.5)
            .color(FAINT),
    );

    subhead(ui, "Behaviour");
    // Friction is stored in SI; hinge values are shown in the µN·m range where real
    // bearings live.
    if hinge {
        let mut dry = j.dry_friction * 1e6;
        row(ui, "Friction", |ui| {
            slider(ui, egui::Slider::new(&mut dry, 0.0..=5000.0).logarithmic(true).smallest_positive(0.1).max_decimals(1).suffix(" µN·m"))
        })
        .on_hover_text("Dry friction: the torque it takes to turn the bearing at all. It's what finally stops a free rotor. A small ball bearing is around 20.");
        j.dry_friction = dry * 1e-6;
        let mut micro = j.damping * 1e6;
        row(ui, "Drag", |ui| {
            slider(ui, egui::Slider::new(&mut micro, 0.0..=5000.0).logarithmic(true).smallest_positive(0.1).max_decimals(1))
        })
        .on_hover_text("Viscous friction (grease, seals) in µN·m per rad/s: grows with speed.");
        j.damping = micro * 1e-6;
    } else {
        row(ui, "Friction", |ui| {
            slider(ui, egui::Slider::new(&mut j.dry_friction, 0.0..=5.0).logarithmic(true).smallest_positive(0.001).max_decimals(3).suffix(" N"))
        })
        .on_hover_text("Dry friction: the force it takes to slide the rail at all");
        row(ui, "Drag", |ui| {
            slider(ui, egui::Slider::new(&mut j.damping, 0.0..=20.0).logarithmic(true).smallest_positive(0.001).max_decimals(3))
        })
        .on_hover_text("Viscous friction in N per m/s: grows with speed");
    }
    let unit = if hinge { "°" } else { " cm" };
    row(ui, "Limits", |ui| {
        let mut on = j.limits.is_some();
        ui.checkbox(&mut on, "");
        let mut l = j.limits.unwrap_or(if hinge { [-45.0, 45.0] } else { [-2.0, 2.0] });
        ui.add_enabled(on, egui::DragValue::new(&mut l[0]).range(-3600.0..=0.0).speed(0.1).max_decimals(1).suffix(unit));
        ui.label(RichText::new("to").color(MUTED));
        ui.add_enabled(on, egui::DragValue::new(&mut l[1]).range(0.0..=3600.0).speed(0.1).max_decimals(1).suffix(unit));
        j.limits = on.then_some(l);
    });
    row(ui, "Motor", |ui| {
        let mut on = j.drive.is_some();
        ui.checkbox(&mut on, "").on_hover_text("Drive this pivot at a steady speed, as far as the motor's strength allows");
        let mut d = j.drive.unwrap_or(if hinge {
            JointDrive { speed: 60.0, max_effort: 0.005 }
        } else {
            JointDrive { speed: 2.0, max_effort: 0.5 }
        });
        ui.add_enabled(
            on,
            egui::DragValue::new(&mut d.speed).speed(0.5).max_decimals(1).suffix(if hinge { " rpm" } else { " cm/s" }),
        );
        j.drive = on.then_some(d);
    });
    if let Some(d) = &mut j.drive {
        if hinge {
            let mut milli = d.max_effort * 1e3;
            row(ui, "Strength", |ui| {
                slider(ui, egui::Slider::new(&mut milli, 0.01..=500.0).logarithmic(true).max_decimals(2).suffix(" mN·m"))
            })
            .on_hover_text("The most torque the motor can apply");
            d.max_effort = milli * 1e-3;
        } else {
            row(ui, "Strength", |ui| {
                slider(ui, egui::Slider::new(&mut d.max_effort, 0.001..=50.0).logarithmic(true).max_decimals(3).suffix(" N"))
            })
            .on_hover_text("The most force the motor can apply");
        }
    }
}

/// Where a ring goes round: the centre and axis of the body the magnet is glued to, or
/// the scene's vertical axis.
fn ring_centre(t: &Transform, parent: Option<&BodyInfo>) -> (Vec3, Vec3) {
    match parent {
        Some(p) => (p.position, p.axis.normalize_or(Vec3::Y)),
        None => (Vec3::new(0.0, t.translation.y, 0.0), Vec3::Y),
    }
}

/// Where each magnet of a ring goes, and which have their poles flipped.
pub struct RingPlan {
    centre: Vec3,
    axis: Vec3,
    radius: f32,
    poses: Vec<Transform>,
    flips: Vec<bool>,
}

fn ring_plan(t: &Transform, body: &MagnetBody, parent: Option<&BodyInfo>, settings: &UiState) -> RingPlan {
    let (centre, axis) = ring_centre(t, parent);
    let arm = t.translation - centre;
    let height = axis * arm.dot(axis);
    let radial = arm - height;
    let out = if radial.length() > 1e-4 { radial.normalize() } else { axis.any_orthonormal_vector() };
    let radius = settings.ring_radius.max(0.01);
    let start = centre + height + out * radius;
    let north = t.rotation * body.direction.normalize_or_zero().as_vec3();
    let facing = match settings.ring_facing {
        RingFacing::AsIs => Quat::IDENTITY,
        RingFacing::Outward => Quat::from_rotation_arc(north.normalize_or(out), out),
        RingFacing::AlongAxis => Quat::from_rotation_arc(north.normalize_or(axis), axis),
    };
    let rotation = (facing * t.rotation).normalize();
    let n = settings.ring_count.max(2);
    let (mut poses, mut flips) = (Vec::with_capacity(n), Vec::with_capacity(n));
    for k in 0..n {
        let q = Quat::from_axis_angle(axis, std::f32::consts::TAU * k as f32 / n as f32);
        poses.push(Transform::from_translation(centre + q * (start - centre)).with_rotation(q * rotation));
        flips.push(settings.ring_alternate && k % 2 == 1);
    }
    RingPlan { centre: centre + height, axis, radius, poses, flips }
}

/// The ring the open "Make a ring" panel would create, drawn in the view.
#[derive(Resource, Default)]
pub struct RingPreview(Option<(RingPlan, Shape, Vec3)>);

fn draw_ring_preview(preview: Res<RingPreview>, mut gizmos: Gizmos<crate::bodies::JointGizmos>) {
    let Some((plan, shape, north)) = &preview.0 else { return };
    let guide = Color::srgba(1.0, 0.85, 0.3, 0.5);
    let facing = Quat::from_rotation_arc(Vec3::Z, plan.axis);
    gizmos.circle(Isometry3d::new(plan.centre, facing), plan.radius, guide).resolution(96);
    gizmos.line(plan.centre - plan.axis * 0.6, plan.centre + plan.axis * 0.6, guide);
    let size = 2.0 * shape.half_extents().as_vec3();
    for (k, (pose, flip)) in plan.poses.iter().zip(&plan.flips).enumerate() {
        let color = if k == 0 { Color::srgb(1.0, 0.85, 0.3) } else { Color::srgba(0.9, 0.9, 0.95, 0.7) };
        gizmos.cuboid(Transform { scale: size, ..*pose }, color);
        // Where each magnet's north pole will point.
        let dir = pose.rotation * *north * if *flip { -1.0 } else { 1.0 };
        let reach = 0.5 * size.max_element() + 0.4;
        gizmos.arrow(pose.translation, pose.translation + dir * reach, Color::srgb(0.95, 0.35, 0.3)).with_tip_length(0.2);
    }
}

/// Edits that apply to everything selected at once.
#[allow(clippy::too_many_arguments)]
fn multi_inspector(
    ui: &mut egui::Ui,
    selection: &mut Selection,
    scene: &mut SceneUi,
    bodies: &[(Entity, String)],
    commands: &mut Commands,
    toasts: &mut Toasts,
    now: Duration,
    edits: &mut EventWriter<EditCommand>,
) {
    let selected: Vec<Entity> = selection.entities().to_vec();
    let magnets = selected.iter().filter(|e| scene.magnets.contains(**e)).count();
    let solids = selected.iter().filter(|e| scene.solids.contains(**e)).count();
    let pivots = selected.iter().filter(|e| scene.joints.contains(**e)).count();
    let parts: Vec<String> = [(magnets, "magnet"), (solids, "object"), (pivots, "pivot")]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| format!("{n} {what}{}", if n == 1 { "" } else { "s" }))
        .collect();
    ui.label(RichText::new(parts.join(", ")).color(MUTED));

    // Grouping. When the selection is exactly one group, its name can be edited.
    let names: Vec<Option<String>> = selected.iter().map(|e| scene.groups.get(*e).ok().and_then(|(_, g)| g.0.clone())).collect();
    let one_group = names.first().cloned().flatten().filter(|g| {
        names.iter().all(|n| n.as_deref() == Some(g.as_str()))
            && scene.groups.iter().filter(|(_, x)| x.0.as_deref() == Some(g.as_str())).count() == selected.len()
    });
    if let Some(group) = one_group {
        row(ui, "Group", |ui| {
            let mut name = group.clone();
            ui.add(egui::TextEdit::singleline(&mut name).margin(vec2(8.0, 4.0)).desired_width(f32::INFINITY));
            if name != group && !name.trim().is_empty() {
                for (_, mut g) in scene.groups.iter_mut().filter(|(_, g)| g.0.as_deref() == Some(group.as_str())) {
                    g.0 = Some(name.clone());
                }
            }
        });
    }
    ui.horizontal(|ui| {
        let w = split(ui, 3);
        if ui.add_sized([w, ROW_H], egui::Button::new("Group")).on_hover_text("⌘G / Ctrl+G").clicked() {
            edits.write(EditCommand::Group);
        }
        let grouped = names.iter().any(|n| n.is_some());
        if ui.add_enabled(grouped, egui::Button::new("Ungroup").min_size(vec2(w, ROW_H))).on_hover_text("⇧⌘G / Ctrl+Shift+G").clicked() {
            edits.write(EditCommand::Ungroup);
        }
        if ui.add_sized([w, ROW_H], egui::Button::new("Duplicate")).on_hover_text("⌘D / Ctrl+D. Copies glue and pivots between them too.").clicked() {
            edits.write(EditCommand::Duplicate);
        }
    });

    // What the selected bodies currently have, `None` where they differ.
    let physicals: Vec<Physical> = selected
        .iter()
        .filter_map(|e| scene.magnets.get(*e).map(|m| m.3.clone()).or_else(|_| scene.solids.get(*e).map(|s| s.3.clone())).ok())
        .collect();
    let common = |f: &dyn Fn(&Physical) -> String| {
        let first = physicals.first().map(f);
        physicals.iter().all(|p| Some(f(p)) == first).then_some(first).flatten()
    };
    let set_all = |scene: &mut SceneUi, change: &dyn Fn(&mut Physical, Entity)| {
        for e in &selected {
            if let Ok((_, _, _, mut p)) = scene.magnets.get_mut(*e) {
                change(&mut p, *e);
            } else if let Ok((_, _, _, mut p)) = scene.solids.get_mut(*e) {
                change(&mut p, *e);
            }
        }
    };

    if !physicals.is_empty() {
        subhead(ui, "Physics");
        let immovable = common(&|p| p.immovable.to_string());
        row(ui, "Motion", |ui| {
            let opts = [("Free to move", immovable.as_deref() == Some("false")), ("Immovable", immovable.as_deref() == Some("true"))];
            if let Some(i) = segmented(ui, &opts) {
                set_all(scene, &|p, _| p.immovable = i == 1);
            }
        });
        let glued = common(&|p| format!("{:?}", p.glued_to));
        let name_of = |e: Entity| bodies.iter().find(|(b, _)| *b == e).map_or("?", |(_, n)| n.as_str()).to_string();
        let current = match &glued {
            None => "(mixed)".to_string(),
            Some(_) => physicals[0].glued_to.map_or("Nothing".to_string(), name_of),
        };
        row(ui, "Glued to", |ui| {
            let mut choice: Option<Option<Entity>> = None;
            egui::ComboBox::from_id_salt("multi_glued_to").width(ui.available_width()).height(420.0).selected_text(current).show_ui(ui, |ui| {
                if ui.selectable_label(false, "Nothing").clicked() {
                    choice = Some(None);
                }
                for (e, name) in bodies {
                    if ui.selectable_label(false, name.as_str()).clicked() {
                        choice = Some(Some(*e));
                    }
                }
            });
            if let Some(target) = choice {
                // A body can't be glued to itself; the target keeps its own glue.
                set_all(scene, &|p, e| {
                    if Some(e) != target {
                        p.glued_to = target;
                    }
                });
            }
        });
        if let Some(primary) = selection.primary().filter(|p| bodies.iter().any(|(b, _)| b == p)) {
            let label = format!("Glue all to {}", name_of(primary));
            if ui.add_sized([ui.available_width(), ROW_H], egui::Button::new(label)).on_hover_text("The last one you selected").clicked() {
                set_all(scene, &|p, e| {
                    if e != primary {
                        p.glued_to = Some(primary);
                    }
                });
                toasts.info(now, format!("Glued {} bodies to {}", physicals.len() - 1, name_of(primary)));
            }
        }
        let friction = common(&|p| format!("{:.3}", p.friction));
        row(ui, "Friction", |ui| {
            let mut f = physicals[0].friction;
            let r = slider(ui, egui::Slider::new(&mut f, 0.0..=1.5).max_decimals(2));
            if friction.is_none() && !r.changed() {
                ui.label(RichText::new("mixed").size(11.0).color(FAINT));
            }
            if r.changed() {
                set_all(scene, &|p, _| p.friction = f);
            }
        });
    }
    if magnets > 0 {
        subhead(ui, "Magnets");
        row(ui, "", |ui| {
            if ui.small_button("Flip N / S").on_hover_text("Reverse every selected magnet").clicked() {
                for e in &selected {
                    if let Ok((_, mut m, _, _)) = scene.magnets.get_mut(*e) {
                        m.direction = -m.direction;
                    }
                }
            }
            for (label, br) in [("Ferrite", 0.4), ("N42", 1.3), ("N52", 1.45)] {
                if ui.small_button(label).on_hover_text(format!("Set every selected magnet to {br} T")).clicked() {
                    for e in &selected {
                        if let Ok((_, mut m, _, mut p)) = scene.magnets.get_mut(*e) {
                            m.remanence = br;
                            if let Some(d) = magnet_density(br) {
                                p.density = d;
                            }
                        }
                    }
                }
            }
        });
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let w = split(ui, 2);
        if ui.add_sized([w, ROW_H], egui::Button::new("Deselect")).on_hover_text("Esc").clicked() {
            selection.clear();
        }
        if ui.add_sized([w, ROW_H], egui::Button::new(RichText::new(format!("Delete {}", selected.len())).color(ERROR))).clicked() {
            for e in &selected {
                commands.entity(*e).despawn();
            }
            selection.clear();
        }
    });
    ui.label(RichText::new("Drag any of them to move them together.").size(11.5).color(FAINT));
}

#[derive(Default)]
struct Actions {
    focus: bool,
    duplicate: bool,
    delete: bool,
    pivot: bool,
}

/// The row of buttons at the bottom of an inspector. `pivot` is the label of the
/// "add a pivot to this body" button, for things that can carry one.
fn action_buttons(ui: &mut egui::Ui, pivot: Option<&str>) -> Actions {
    let mut a = Actions::default();
    ui.add_space(6.0);
    if let Some(label) = pivot {
        a.pivot = ui
            .add_sized([ui.available_width(), ROW_H], egui::Button::new(label))
            .on_hover_text("Put a bearing through the centre of this body so it can spin")
            .clicked();
    }
    ui.horizontal(|ui| {
        let n = if pivot.is_some() { 3 } else { 2 };
        let w = split(ui, n);
        a.focus = ui.add_sized([w, ROW_H], egui::Button::new("Focus")).on_hover_text("Focus the camera (F)").clicked();
        if pivot.is_some() {
            a.duplicate = ui.add_sized([w, ROW_H], egui::Button::new("Duplicate")).clicked();
        }
        a.delete = ui.add_sized([w, ROW_H], egui::Button::new(RichText::new("Delete").color(ERROR))).clicked();
    });
    a
}

/// While the simulation runs, show how the selected body is moving in place of the
/// (locked) editing controls' usual prominence.
fn motion_readout(ui: &mut egui::Ui, active: bool, motion: Option<(Vec3, Vec3)>) {
    if !active {
        return;
    }
    if let Some((v, w)) = motion {
        let rpm = w.length() * 60.0 / std::f32::consts::TAU;
        ui.label(RichText::new(format!("Moving at {:.1} cm/s · spinning at {rpm:.0} rpm", v.length())).color(TEXT));
    }
    ui.label(RichText::new("Reset the simulation to edit.").size(11.5).color(FAINT));
}

/// Create a pivot. With `on`, it goes through that body's centre along its natural
/// axis and carries it; otherwise it starts unattached at `fallback`.
fn spawn_joint(
    commands: &mut Commands,
    names: &mut NameCounter,
    kind: JointKind,
    on: Option<Entity>,
    infos: &HashMap<Entity, BodyInfo>,
    fallback: Vec3,
) -> Entity {
    let label = match kind {
        JointKind::Hinge => "Hinge",
        JointKind::Slider => "Slider",
    };
    let transform = match on.and_then(|e| infos.get(&e)) {
        Some(info) => {
            // A slider is more useful across the natural axis than along it.
            let axis = match kind {
                JointKind::Hinge => info.axis,
                JointKind::Slider => info.rotation * Vec3::X,
            };
            Transform::from_translation(info.position).with_rotation(Quat::from_rotation_arc(Vec3::Y, axis.normalize_or(Vec3::Y)))
        }
        None => Transform::from_translation(fallback),
    };
    commands.spawn((Joint::new(names.next(label), kind, on.filter(|e| infos.contains_key(e))), transform)).id()
}

fn len(v: &mut f64) -> egui::DragValue<'_> {
    egui::DragValue::new(v).range(0.05..=50.0).speed(0.02).max_decimals(2)
}

fn legend(ui: &mut egui::Ui, v: &mut ViewSettings) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 10.0), egui::Sense::hover());
    let n = 48;
    for i in 0..n {
        let x0 = rect.left() + rect.width() * i as f32 / n as f32;
        let x1 = rect.left() + rect.width() * (i + 1) as f32 / n as f32;
        let c = field_color((i as f32 + 0.5) / n as f32).to_srgba();
        let c = Color32::from_rgb((c.red * 255.0) as u8, (c.green * 255.0) as u8, (c.blue * 255.0) as u8);
        let radius = egui::CornerRadius {
            nw: if i == 0 { 4 } else { 0 },
            sw: if i == 0 { 4 } else { 0 },
            ne: if i == n - 1 { 4 } else { 0 },
            se: if i == n - 1 { 4 } else { 0 },
        };
        let x1 = if i == n - 1 { x1 } else { x1 + 0.5 };
        ui.painter()
            .rect_filled(egui::Rect::from_min_max(egui::pos2(x0, rect.top()), egui::pos2(x1, rect.bottom())), radius, c);
    }
    ui.horizontal(|ui| {
        let min = v.log_max - 0.1;
        ui.add(
            egui::DragValue::new(&mut v.log_min)
                .range(-6.0..=min)
                .speed(0.02)
                .custom_formatter(|x, _| format_tesla(10f64.powf(x))),
        )
        .on_hover_text("Drag to change the weakest field shown");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let max = v.log_min + 0.1;
            ui.add(
                egui::DragValue::new(&mut v.log_max)
                    .range(max..=1.0)
                    .speed(0.02)
                    .custom_formatter(|x, _| format_tesla(10f64.powf(x))),
            )
            .on_hover_text("Drag to change the strongest field shown");
        });
    });
}

fn format_tesla(b: f64) -> String {
    if b >= 1.0 {
        format!("{b:.2} T")
    } else if b >= 0.1 {
        format!("{:.0} mT", b * 1e3)
    } else if b >= 1e-3 {
        format!("{:.1} mT", b * 1e3)
    } else {
        format!("{:.1} µT", b * 1e6)
    }
}

/// Find a spot near `focus` that doesn't overlap existing bodies.
fn free_spot(focus: Vec3, radius: f32, others: &HashMap<Entity, BodyInfo>) -> Vec3 {
    let base = Vec3::new(focus.x, 0.0, focus.z);
    for ring in 0..12 {
        let n = if ring == 0 { 1 } else { 8 * ring };
        for k in 0..n {
            let angle = std::f32::consts::TAU * k as f32 / n as f32;
            let p = base + Vec3::new(angle.cos(), 0.0, angle.sin()) * ring as f32 * (radius + 0.75);
            // The ground (radius 0) is everywhere and nowhere; it never blocks a spot.
            if others.values().filter(|o| o.radius > 0.0).all(|o| (p - o.position).length() > o.radius + radius + 0.3) {
                return p;
            }
        }
    }
    base
}

#[cfg(test)]
mod tests {
    use super::*;

    fn magnet_at(p: Vec3) -> (MagnetBody, Transform) {
        (MagnetBody::new("Cube 1", Shape::Cuboid { size: DVec3::splat(1.0) }, DVec3::Y), Transform::from_translation(p))
    }

    #[test]
    fn ring_goes_round_its_parent_at_the_chosen_radius() {
        let (body, t) = magnet_at(Vec3::new(1.0, 0.7, 0.0));
        let disc = BodyInfo { name: "Disc".into(), position: Vec3::ZERO, rotation: Quat::IDENTITY, radius: 4.0, axis: Vec3::Y };
        let settings = UiState { ring_count: 6, ring_radius: 3.0, ring_alternate: true, ring_facing: RingFacing::Outward, ..default() };
        let plan = ring_plan(&t, &body, Some(&disc), &settings);
        assert_eq!(plan.poses.len(), 6);
        for (k, pose) in plan.poses.iter().enumerate() {
            let p = pose.translation;
            // At the radius, at the magnet's own height, evenly spaced.
            assert!((Vec2::new(p.x, p.z).length() - 3.0).abs() < 1e-4, "{p}");
            assert!((p.y - 0.7).abs() < 1e-5);
            // North (the magnet's +Y) points away from the centre.
            let north = pose.rotation * Vec3::Y;
            assert!(north.dot(Vec3::new(p.x, 0.0, p.z).normalize()) > 0.9999, "{k}: {north}");
            assert_eq!(plan.flips[k], k % 2 == 1);
        }
        assert!((plan.poses[0].translation - Vec3::new(3.0, 0.7, 0.0)).length() < 1e-4);
        let along = UiState { ring_facing: RingFacing::AlongAxis, ..settings };
        let plan = ring_plan(&t, &body, Some(&disc), &along);
        assert!(plan.poses.iter().all(|p| (p.rotation * Vec3::Y).dot(Vec3::Y) > 0.9999));
    }
}
