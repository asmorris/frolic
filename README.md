# Frolic

An interactive 3D magnetic field simulator. Place permanent magnets, drag and rotate them,
and watch the field lines update in real time. Then press **Play** and watch them move:
attract, repel, snap together, spin on bearings and slide on rails.

![A bar magnet circling and turning beside another, with the field lines between them reshaping as it moves](docs/media/drag.gif)

Red is north, blue is south. Lines run from north to south, and their colour shows how
strong the field is, from blue (weak) through green and yellow to white (strong).

I called it frolic because I wanted people to enjoy running around and playing in fields.

## What it looks like

**Press Play and the forces take over.** Nothing here is scripted: the motion comes from
the magnetic forces, plus gravity and friction where a scene uses them.

| | |
| --- | --- |
| ![Two wooden discs ringed with magnets turning in opposite directions](docs/media/gears.gif) | ![A magnetic needle swinging into line beside a large bar magnet](docs/media/compass.gif) |
| **Magnetic gears.** A motor turns the left rotor; its magnets drive the right one without touching it. | **Compass needle.** It swings into line with the field, overshoots and settles. |
| ![Loose magnets falling and snapping together into a clump](docs/media/drop.gif) | ![Five cubes in a row with a dense field below and a sparse one above](docs/media/halbach.png) |
| **Magnets dropped on the ground.** They fall, find each other and snap together. | **Halbach array.** Turning each cube 90° from the last pushes most of the field to one side. |
| ![Two bar magnets with north poles facing, their field lines squeezed out sideways](docs/media/repelling.png) | ![Three magnets in a U shape with field lines arching between the tips](docs/media/horseshoe.png) |
| **Two bars, repelling.** North faces north, and the field squeezes out sideways. | **Horseshoe.** Three blocks concentrate the field between the two tips. |

All of these are built-in examples. Open them from the side panel, then drag things around:

![The Frolic window: a side panel with scene, simulation and magnet controls, next to a bar, a cylinder and a sphere surrounded by field lines](docs/media/app.png)

## Running it

You need [Rust](https://rustup.rs).

```sh
cargo run --release      # or `cargo run` (dev builds are optimized enough to be smooth)
cargo test --workspace   # physics tests
```

## Controls

| Input | Action |
| --- | --- |
| Space | play / pause the simulation |
| Click a body | select it |
| ⌘/Ctrl + click | add it to, or remove it from, the selection |
| ⌘/Ctrl + drag empty space | select everything in a box |
| ⌘A / Ctrl+A | select all |
| Drag a selected body | slide the selection horizontally (with everything glued to it) |
| Shift + drag | move it up / down |
| Alt/⌥ + drag | rotate it |
| ⌘Z / Ctrl+Z, ⇧⌘Z / Ctrl+Y | undo / redo |
| Drag empty space | orbit the camera |
| Right-drag, or Shift + drag empty space | pan |
| Scroll / pinch | zoom |
| Q / E | turn the selection 15° |
| F | focus the camera on the selection |
| ⌘D / Ctrl+D | duplicate the selection (as a structure: glue and pivots between copies are kept) |
| ⌘G / Ctrl+G, ⇧⌘G | group / ungroup the selection |
| Double-click | pick one member out of a group |
| G | grid snapping on / off |
| Delete / Backspace | remove the selection |
| Esc | deselect |
| ⌘O / Ctrl+O | open a scene |
| ⌘S / Ctrl+S, ⇧⌘S | save / save as |

The side panel opens example scenes, adds magnets, objects and pivots, edits size, pose,
magnetization (strength Br and direction) and physical properties, and tunes the
field-line display.

## Motion

Without pressing Play, Frolic is a static field explorer: nothing moves unless you move
it. The *Simulation* section adds motion on top:

* **Play / Pause / Reset.** Play lets every free body move under the magnetic forces and
  torques (and gravity, if it's on). Reset puts everything back where it was when you
  pressed Play. While a simulation is running or paused the scene can be looked at but
  not edited, and saving records the starting layout, not the current instant.
* **Speed** from 0.01× to 5× real time. If a scene is too heavy to keep up, the status
  line says how fast it is actually running.
* **Objects** are non-magnetic solids: plates, discs, bars, balls and an infinite
  ground, in wood, acrylic, rubber, glass, aluminium, brass, copper or stainless steel.
  The material sets density, friction and bounce.
* **Immovable** pins a body in place. **Glued to** joins bodies into one rigid piece:
  magnets glued to a disc turn with it, and if anything in the piece is immovable, none
  of it moves. Dragging a magnet over an object makes it sit flush on the surface, and
  dropping it there glues it (both can be turned off under *Display*). An object's
  **Glue magnets touching it** button glues everything already resting on it, and with
  several bodies selected, edits such as immovable, glue and friction apply to all of
  them. Dragging a body brings what is glued to it, but not what it is glued to, so a
  magnet can be slid around on its plate.
* **Friction and air drag** (on by default, toggled like gravity) gives each pivot dry
  friction (the torque or force needed to move it at all, which is what finally stops
  a coasting rotor) and viscous drag, and gives moving bodies air resistance. Off, the
  world is ideal and lossless. Surface friction between touching bodies is a property
  of their materials and always applies.
* **Pivots.** A *hinge* is a bearing: the body spins about its axis. A *slider* is a
  rail: the body travels along its axis. Either can be mounted on the fixed world or on
  another body (a rotor on a moving carriage), and has friction, optional travel limits
  and an optional motor with a top speed and a maximum torque or force.
* **Make a ring** (in a magnet's inspector) repeats it round the body it's glued to (or
  the scene's vertical axis). Set the count, the radius, which way the poles face
  (outward, along the axis, or as the magnet is now) and whether they alternate. A
  preview shows where the ring will go before you make it. The new ring is grouped and
  selected.
* **Groups** (⌘G) make a structure behave as one thing while editing: clicking any member
  selects all of it, and dragging moves all of it. Double-click to reach a single
  member. Groups are only an editing aid; to make things move together in the
  simulation, glue them.
* **Grid snapping** (G, or under *Display*) lines dragged bodies' edges up with the
  grid, on the floor or on an object's surface, and turns rotations into 15° steps.

The examples *Rotor on a bearing*, *Compass needle*, *Magnetic gears* and *Magnets
dropped on the ground* show these working together. *Spiral magnet motor* is a would-be
perpetual motion machine built as well as the idea allows, and shows why it stops.

## Saving and sharing scenes

Scenes are saved as human-readable `.frolic.json` files. Open them in any of these ways:

* **Open…** in the panel, or ⌘O
* drag the file onto the window
* `cargo run --release -- path/to/scene.frolic.json`

To share a scene:

* **Send the file.** It's small, readable JSON that diffs nicely in git.
* **Share code.** *Share → Copy share code* puts the whole scene on your clipboard as one
  line of text (`FROLIC1:…`). The recipient pastes it into *Share → Open pasted scene*.
  Codes still work after a chat app wraps them across lines.
* **Add it to the gallery.** The example scenes live in [`scenes/`](scenes/). Open a
  pull request that adds yours there; see [`scenes/README.md`](scenes/README.md).

Saving records the camera view, so a shared scene opens from the same angle. Frolic
tracks unsaved changes (shown as • in the title bar) and asks before anything replaces
them.

### File format

```json
{
  "format": "frolic-scene",
  "version": 1,
  "name": "Two bars, attracting",
  "description": "optional",
  "magnets": [
    {
      "name": "Bar 1",
      "shape": { "type": "block", "size": [4.0, 1.0, 1.0] },
      "position": [-3.0, 0.0, 0.0],
      "rotation": { "yaw_deg": 0.0, "pitch_deg": 0.0, "roll_deg": 0.0 },
      "remanence_tesla": 1.3,
      "magnetization": [1.0, 0.0, 0.0]
    }
  ]
}
```

Shapes are `block` (`size`), `cylinder` (`radius`, `height`; axis along local Z),
`sphere` (`radius`), `ring` (a donut-style ring magnet: `inner_radius`, `outer_radius`,
`height`; axis along local Z), `torus` (`major_radius` from the centre to the middle
of the tube, `minor_radius` of the tube; in the local XY plane) and `arc` (an arc segment,
the curved magnet used in motors: `inner_radius`, `outer_radius`, `height`, and
`angle_deg`, the angle it spans; it is the slice of a ring with its axis along local Z,
symmetric about local +X, and its position is its centre of mass), all in cm. Rotation is yaw about Y, then pitch about X, then roll
about Z, in degrees. `magnetization` is the direction the north pole points, in the
magnet's own frame. `camera` is optional. Unknown fields are ignored, so files from newer
versions still open where they can, and files with a newer `version` are refused with a
clear message instead of loading incorrectly.

Units: lengths in cm (one grid cell = 1 cm), fields in tesla.

Moving scenes add optional parts. Static scenes never contain them, so their files look
exactly as above:

```json
{
  "gravity": true,
  "magnets": [
    { "name": "Rotor magnet 1", "…": "as above",
      "physics": { "glued_to": 100 } }
  ],
  "solids": [
    { "id": 100, "name": "Rotor disc", "material": "wood",
      "shape": { "type": "cylinder", "radius": 4.0, "height": 0.5 },
      "position": [0.0, 0.0, 0.0], "rotation": { "pitch_deg": -90.0 } },
    { "name": "Ground", "material": "wood", "shape": { "type": "ground" },
      "position": [0.0, -2.0, 0.0], "physics": { "immovable": true } }
  ],
  "joints": [
    { "name": "Bearing", "type": "hinge", "position": [0.0, 0.0, 0.0], "body": 100,
      "damping": 0.0001, "drive": { "speed": 30.0, "max_effort": 0.02 } }
  ]
}
```

* `physics` (on any magnet or solid) lists only what differs from the default for its
  kind or material: `density` (g/cm³), `friction`, `restitution` (bounce, 0–1),
  `immovable`, and `glued_to` (another body's `id`).
* A body has an `id` only when something refers to it.
* `group` (on any magnet, solid or joint) names the editing group it belongs to.
* Solid shapes are those of magnets plus `ground`, an infinite plane whose solid side is
  below its local XZ plane.
* `"frictionless": true` turns pivot friction and air drag off for the whole scene.
* A joint's axis is its local Y axis after `rotation`. `body` is what turns or slides,
  `base` (optional, default the fixed world) is what it is mounted on. `friction` is dry
  friction in N·m (hinge) or N (slider); `damping` is viscous friction in N·m·s/rad or
  N·s/m. `limits` are degrees or cm
  from the starting position. `drive.speed` is rpm or cm/s; `drive.max_effort` is N·m
  or N.

## Layout

```
crates/
  frolic-core/   physics, no graphics dependencies
    analytic.rs    closed-form B-fields: block, cylinder (Derby–Olbert + graded quadrature), sphere, dipole
    shape.rs       primitive geometry: SDF, ray casts, surface sampling
    source.rs      FieldSource trait: the extension point for new kinds of sources
    magnet.rs      uniformly magnetized permanent magnet (+ far-field dipole shortcut)
    scene.rs       FieldScene: an immutable snapshot whose field is the sum of its sources
    fieldlines.rs  flux-weighted seeding + RK4 tracing, run in parallel with rayon
    force.rs       forces and torques between magnets (surface-charge quadrature + dipole far field)
    dynamics.rs    SimWorld: rigid bodies, glue, pivots and contacts (Rapier) driven by force.rs
  frolic/        the Bevy 0.16 + egui app
    field.rs       background worker thread, change detection, line rendering
    interaction.rs picking, dragging, rotating, shortcuts
    ui.rs          side panel
    sim.rs         Play / Pause / Reset: runs a SimWorld and copies poses back to entities
    history.rs     undo / redo, as snapshots of the scene file
    bodies.rs      solid objects, materials, glue, pivots
    meshgen.rs     magnet meshes with north/south pole colouring, plain solid meshes
    scene_file.rs  .frolic.json format, validation, share codes
    persistence.rs open/save dialogs, drag-and-drop, unsaved-change tracking
    presets.rs     magnet kinds; embeds the example scenes from scenes/
    devtools.rs    FROLIC_PRESET / FROLIC_PLAY / FROLIC_SCREENSHOT / FROLIC_SAVE hooks for automated checks
    record.rs      records the pictures in this README, frame by frame
docs/media/      those pictures, and record.sh, which regenerates them
scenes/          example scenes, also the community gallery
```

### Physics notes

* Each magnet's field is **exact**, not sampled on a grid. Fields come from the
  magnetic surface-charge model (blocks, diametric cylinders) or the ideal-solenoid
  current model (axial cylinders). They are tested against brute-force numerical
  integration, ∇·B = 0, ∇×B = 0, and continuity of the normal component of B across
  surfaces.
* Ring ("donut") magnets are exact too: a full cylinder minus the cylinder of the hole.
  A torus has no closed-form field, so it is built from 16 exact ring slabs whose total
  volume, and so total magnetic moment, matches the torus exactly. It agrees with
  brute-force integration to about 1% except within a fraction of a millimetre of the
  surface. Each torus costs about 16 times as much to evaluate as a block.
* Arc segments are built from flat faces: each curved face is cut into facets no wider
  than 5°, sized so the faceted magnet has exactly the arc's volume, and every flat face
  of that has an exact field (a solid-angle term plus a logarithm for each edge). The
  facets stray from the true surface by under 1/1500 of its radius. Six 60° arcs side by
  side reproduce the exact field of the ring they make up to within 0.1%.
* Field lines start where flux leaves each surface, spaced so every line carries
  the same flux. Line density therefore shows field strength, as in a textbook diagram.
* Magnets are rigid with fixed magnetization. They don't demagnetize each other yet.
* Forces and torques integrate the exact field of one magnet over the surface charge of
  the other, with more quadrature points the closer they are, and switch to the
  dipole–dipole formula beyond five bounding radii. Each pair is evaluated once and the
  reaction applied to the partner, so momentum and angular momentum are conserved
  exactly. Two 1 cm N42 cubes in contact pull with about 80 N, which matches measured
  pull forces.
* Motion is integrated with a variable-step leapfrog scheme wrapped around Rapier's
  contact and joint solver: steps shrink when bodies are moving fast or being pulled
  hard. A frictionless pivot swinging in a field keeps its energy instead of gaining or
  losing it.
* Wood, plastics, glass, aluminium, brass, copper and austenitic stainless steel don't
  affect a static magnetic field, so in this version they matter only for mass, friction
  and contact. Not yet modelled: iron, steel and mu-metal, which are pulled toward
  magnets and redirect their field; eddy currents, which brake a magnet moving near
  copper or aluminium; and electromagnets.

## Roadmap

1. More visualizations: vector-arrow grid, slice-plane heatmap, iron filings.
2. ~~Physics toggle: forces and torques between magnets, then rigid-body motion.~~ Done:
   see *Motion*.
3. Builder: compose primitives into larger magnets, plus voxel sculpting. A voxel is
   a block, so the field stays exact. Later, mesh import via triangle surface charges.
4. Electromagnets: wire segments, loops and solenoids (the same exact cylinder formula),
   iron cores, and AC currents, switchable while the simulation runs.
5. Soft magnetic materials (iron, steel, mu-metal): induced magnetization solved each
   step, so they are attracted, shield and concentrate fields.
6. Full electromagnetics: induction, eddy currents and coupled circuits, built as a
   time-stepping layer that produces successive `FieldScene` snapshots.

## License

Licensed under either of

* Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
* MIT license ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for
inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual
licensed as above, without any additional terms or conditions.
