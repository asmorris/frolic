//! Records the window, side panel included, as numbered PNG frames for the README.
//!
//! Each frame is taken in lockstep: simulated time moves on by exactly one frame, the
//! field lines are given time to catch up, and only then is the picture read back. So a
//! recording is smooth and repeatable however slow the machine is. `docs/media/record.sh`
//! drives this. Everything is set with environment variables:
//!
//! * `FROLIC_RECORD=<dir>`: record into this (existing) directory, then exit.
//! * `FROLIC_FRAMES=<n>`: how many frames to take, at 25 per simulated second (default 1).
//! * `FROLIC_SKIP=<n>`: let this many frames go by before the first one that is kept.
//! * `FROLIC_PLAY=1`: press Play when recording starts.
//! * `FROLIC_WINDOW=<w>x<h>`: window size in logical pixels.
//! * `FROLIC_HIDE_UI=1`: leave out the side panel.
//! * `FROLIC_LINES=<n>`: number of field lines.
//! * `FROLIC_CAMERA=<yaw>,<pitch>,<distance>`: camera angles in degrees, distance in cm.
//! * `FROLIC_FOCUS=<x>,<y>,<z>`: the point the camera looks at, in cm.
//! * `FROLIC_ORBIT=<degrees>`: turn the camera by this much over the recording.
//! * `FROLIC_SELECT=<name>`: select the magnet with this name.
//! * `FROLIC_SWEEP=<x>,<y>,<z>,<turns>`: carry the selected magnet round a closed path of
//!   this size (cm), turning it about the vertical axis as it goes.

use crate::camera::OrbitCamera;
use crate::field::{FieldLines, TraceSettings};
use crate::magnets::{MagnetBody, Selection};
use crate::sim::SimCommand;
use bevy::asset::RenderAssetUsages;
use bevy::prelude::*;
use bevy::render::extract_resource::{ExtractResource, ExtractResourcePlugin};
use bevy::render::gpu_readback::{Readback, ReadbackComplete};
use bevy::render::render_asset::RenderAssets;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat, TextureUsages};
use bevy::render::texture::GpuImage;
use bevy::render::view::{prepare_view_attachments, prepare_windows, ExtractedWindows};
use bevy::render::{Render, RenderApp, RenderSet};
use bevy::time::TimeUpdateStrategy;
use bevy::window::PrimaryWindow;
use std::f32::consts::TAU;
use std::time::Duration;

/// Each recorded frame covers this many app updates of [`STEP`]: 1/25 s in all.
const STEPS_PER_FRAME: u32 = 2;
const STEP: Duration = Duration::from_millis(20);
/// Updates to run before recording, while pipelines compile and the scene loads.
const WARM_UP: u32 = 120;
/// Updates to hold still before each picture, so that the previous readback has drained.
const SETTLE: u32 = 6;

pub struct RecordPlugin;

impl Plugin for RecordPlugin {
    fn build(&self, app: &mut App) {
        let Some(dir) = var::<String>("FROLIC_RECORD") else { return };
        app.insert_resource(Recording {
            dir,
            frames: var("FROLIC_FRAMES").unwrap_or(1).max(1),
            frame: 0,
            phase: Phase::WarmUp(0),
            start: None,
        })
        .insert_resource(TimeUpdateStrategy::ManualDuration(STEP))
        .add_plugins(ExtractResourcePlugin::<RecordTarget>::default())
        .add_systems(Startup, resize_window)
        .add_systems(Update, make_target)
        .add_systems(Last, drive);
        app.sub_app_mut(RenderApp).add_systems(
            Render,
            redirect_window
                .in_set(RenderSet::ManageViews)
                .after(prepare_windows)
                .before(prepare_view_attachments)
                .run_if(resource_exists::<RecordTarget>),
        );
    }
}

fn var<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name).ok()?.parse().ok()
}

/// A comma-separated list of exactly `N` numbers.
fn numbers<const N: usize>(name: &str) -> Option<[f32; N]> {
    let text = std::env::var(name).ok()?;
    let values: Vec<f32> = text.split(',').filter_map(|s| s.trim().parse().ok()).collect();
    values.try_into().ok()
}

enum Phase {
    WarmUp(u32),
    /// Letting simulated time run, with this many updates still to go.
    Advance(u32),
    /// Time stands still while the field lines catch up.
    Settle(u32),
    /// Waiting for the picture to come back from the GPU.
    Read,
}

#[derive(Resource)]
struct Recording {
    dir: String,
    frames: u32,
    frame: u32,
    phase: Phase,
    /// Camera yaw, and the selected magnet's pose, when recording began.
    start: Option<(f32, Transform)>,
}

/// The image that stands in for the window's surface while recording.
#[derive(Resource, Clone, ExtractResource)]
struct RecordTarget(Handle<Image>);

fn resize_window(mut windows: Query<&mut Window, With<PrimaryWindow>>) {
    let size = std::env::var("FROLIC_WINDOW").ok();
    let size = size.as_deref().and_then(|s| s.split_once('x')).and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
    if let (Some((w, h)), Ok(mut window)) = (size, windows.single_mut()) {
        window.resolution.set(w, h);
    }
}

/// Create the stand-in image once the window has settled at its final size.
fn make_target(
    mut commands: Commands,
    recording: Res<Recording>,
    target: Option<Res<RecordTarget>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut images: ResMut<Assets<Image>>,
) {
    if target.is_some() || !matches!(recording.phase, Phase::WarmUp(n) if n > WARM_UP / 2) {
        return;
    }
    let Ok(window) = windows.single() else { return };
    let size = Extent3d { width: window.physical_width(), height: window.physical_height(), depth_or_array_layers: 1 };
    let mut image =
        Image::new_fill(size, TextureDimension::D2, &[0; 4], TextureFormat::Bgra8UnormSrgb, RenderAssetUsages::default());
    image.texture_descriptor.usage |= TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC;
    commands.insert_resource(RecordTarget(images.add(image)));
}

/// Point the window at the stand-in image, so that both the camera and egui (which draws
/// straight to the window's surface, out of reach of Bevy's own screenshots) end up in it.
fn redirect_window(target: Res<RecordTarget>, images: Res<RenderAssets<GpuImage>>, mut windows: ResMut<ExtractedWindows>) {
    let Some(image) = images.get(&target.0) else { return };
    for window in windows.windows.values_mut() {
        window.swap_chain_texture_view = Some(image.texture_view.clone());
        window.swap_chain_texture_format = Some(image.texture_format);
    }
}

#[allow(clippy::too_many_arguments)]
fn drive(
    mut commands: Commands,
    mut recording: ResMut<Recording>,
    mut clock: ResMut<TimeUpdateStrategy>,
    target: Option<Res<RecordTarget>>,
    lines: Res<FieldLines>,
    mut trace: ResMut<TraceSettings>,
    mut selection: ResMut<Selection>,
    mut sim: EventWriter<SimCommand>,
    mut magnets: Query<(Entity, &MagnetBody, &mut Transform)>,
    mut cameras: Query<&mut OrbitCamera>,
) {
    let Ok(mut camera) = cameras.single_mut() else { return };
    recording.phase = match recording.phase {
        Phase::WarmUp(n) if n < WARM_UP => Phase::WarmUp(n + 1),
        Phase::WarmUp(_) => {
            if let Some(count) = var("FROLIC_LINES") {
                trace.line_count = count;
            }
            if let Some([yaw, pitch, distance]) = numbers("FROLIC_CAMERA") {
                (camera.yaw, camera.pitch, camera.radius) = (yaw.to_radians(), pitch.to_radians(), distance);
            }
            if let Some(focus) = numbers("FROLIC_FOCUS") {
                camera.focus = Vec3::from_array(focus);
            }
            let name = std::env::var("FROLIC_SELECT").ok();
            let chosen = magnets.iter().find(|(_, m, _)| Some(&m.name) == name.as_ref());
            selection.set(chosen.map(|(e, ..)| e));
            recording.start = Some((camera.yaw, chosen.map(|(.., t)| *t).unwrap_or_default()));
            if std::env::var("FROLIC_PLAY").is_ok() {
                sim.write(SimCommand::Play);
            }
            Phase::Advance(var::<u32>("FROLIC_SKIP").unwrap_or(0) * STEPS_PER_FRAME)
        }
        Phase::Advance(0) => {
            let (yaw, pose) = recording.start.unwrap_or_default();
            let part = recording.frame as f32 / recording.frames as f32;
            if let Some(degrees) = var::<f32>("FROLIC_ORBIT") {
                camera.yaw = yaw + degrees.to_radians() * part;
            }
            if let Some([x, y, z, turns]) = numbers("FROLIC_SWEEP") {
                if let Some((.., mut t)) = selection.single().and_then(|e| magnets.get_mut(e).ok()) {
                    let (sin, cos) = (TAU * part).sin_cos();
                    t.translation = pose.translation + Vec3::new(x * 0.5 * (1.0 - cos), y * sin, z * sin);
                    t.rotation = Quat::from_rotation_y(TAU * turns * part) * pose.rotation;
                }
            }
            Phase::Settle(0)
        }
        Phase::Advance(n) => Phase::Advance(n - 1),
        Phase::Settle(n) if n < SETTLE || lines.busy => Phase::Settle(n + 1),
        Phase::Settle(_) => {
            let Some(target) = target else { return };
            commands.spawn(Readback::texture(target.0.clone())).observe(save_frame);
            Phase::Read
        }
        Phase::Read => Phase::Read,
    };
    let running = matches!(recording.phase, Phase::WarmUp(_) | Phase::Advance(1..));
    *clock = TimeUpdateStrategy::ManualDuration(if running { STEP } else { Duration::ZERO });
}

fn save_frame(
    picture: Trigger<ReadbackComplete>,
    mut commands: Commands,
    mut recording: ResMut<Recording>,
    target: Res<RecordTarget>,
    images: Res<Assets<Image>>,
    mut exit: EventWriter<AppExit>,
) {
    commands.entity(picture.target()).try_despawn();
    let (Phase::Read, Some(image)) = (&recording.phase, images.get(&target.0)) else { return };
    let size = image.texture_descriptor.size;
    // Rows may come back padded.
    let row = size.width as usize * 4;
    let stride = picture.len() / size.height as usize;
    let pixels = picture.chunks_exact(stride).flat_map(|r| &r[..row]).copied().collect();
    let frame = Image::new(size, TextureDimension::D2, pixels, image.texture_descriptor.format, RenderAssetUsages::default());
    let path = format!("{}/{:04}.png", recording.dir, recording.frame);
    let saved = frame.try_into_dynamic().map_err(|e| e.to_string()).and_then(|d| d.to_rgb8().save(&path).map_err(|e| e.to_string()));
    if let Err(e) = saved {
        error!("Could not record {path}: {e}");
        exit.write(AppExit::error());
        return;
    }
    recording.frame += 1;
    recording.phase = Phase::Advance(STEPS_PER_FRAME);
    if recording.frame == recording.frames {
        exit.write(AppExit::Success);
    }
}

/// Whether the side panel should be drawn.
pub fn show_panel() -> bool {
    std::env::var("FROLIC_HIDE_UI").is_err()
}
