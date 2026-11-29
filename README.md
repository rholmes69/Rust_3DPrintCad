# TinkerRust 3D

A TinkerCad-style solid modeler written in Rust. You build designs by dropping
primitive shapes onto a workplane, turning some into **holes**, and **grouping**
them so the holes cut away the solids. You can then export the result as STL for
3D printing.

- UI: [egui/eframe](https://github.com/emilk/egui) 0.31
- 3D viewport: OpenGL 3.3 via `glow`, drawn inside an egui paint callback
- Boolean operations: a BSP-tree CSG engine (a port of the csg.js algorithm in f64), in `src/csg.rs`

## Run

```powershell
cargo run --release
```

Add `-- --demo` to start with a sample scene.

## Features

- 14 palette items: Box, Cylinder, Sphere, Roof, Cone, Pyramid, Wedge, Half Sphere, Torus, Tube, Polygon, Star, plus Box and Cylinder holes.
- Adjustable shape parameters: sides/segments, cone top radius, tube wall, torus thickness, star inner radius.
- Placement: click a palette item, then click the workplane or the top of another shape.
- On-object handles: corner and edge resize (Shift for uniform), height, lift cone, and rotation arcs per axis that snap to 15° (Shift for 1°).
- Move by dragging on the workplane with grid snapping (0.1–10 mm). Alt-drag duplicates.
- Solid/Hole toggle, colors, multicolor groups, mirror, align (min/center/max), drop to workplane, lock, hide.
- Group/ungroup with real CSG (solids ∪, minus holes ∪). Groups nest and can be ungrouped back to their parts.
- Undo/redo, copy/paste/duplicate, box select, and an object list.
- Orbit, pan, and zoom; Home/Top/Front/Right views, fit, and an orthographic toggle.
- Save/open designs as `.trd` (JSON); import STL; export binary STL (holes and hidden shapes are skipped).

## Controls

| Action | Input |
|---|---|
| Select / add to selection | Left click / Shift+click |
| Move | Left drag on a shape |
| Box select | Left drag on empty space |
| Orbit / Pan / Zoom | Right drag / Middle or Shift+Right drag / Wheel |
| Group / Ungroup | Ctrl+G / Ctrl+Shift+G |
| Hole/Solid, Drop, Fit | H, D, F |
| Nudge | Arrows (Shift ×10; Ctrl+Up/Down raises/lowers) |
| Undo / Redo | Ctrl+Z / Ctrl+Y |

## Branding

`assets/icons/` holds the logo and icons, in the same gold-badge style as RustLandSweeper:

| File | Use |
|---|---|
| `tinkerrust-logo.png` | 1024×1024 logo: wordmark on a background |
| `tinkerrust-icon.png` | 1024×1024 transparent badge with the TR monogram |
| `tinkerrust-256.png` | 256×256 badge, also used as the window/taskbar icon |
| `tinkerrust.ico` | 16–256 px Windows icon, embedded in the exe by `build.rs`. Sizes up to 32 px use a simplified shield-and-cube design. |

To regenerate them (needs Python with Pillow, numpy and scipy), run:

```powershell
python tools/make_icons.py
```

## Layout

```
src/main.rs        window setup
src/app.rs         editor UI, tools, handles, shortcuts
src/scene.rs       document model, shapes, grouping
src/primitives.rs  shape geometry generators
src/csg.rs         BSP CSG (union/subtract/intersect)
src/mesh.rs        mesh type, transforms, ray picking
src/render.rs      OpenGL renderer (shading, hole stripes, grid)
src/camera.rs      orbit camera, projection and picking math
src/io.rs          .trd save/load, STL import/export
```

`cargo test` checks the CSG volumes, that every primitive is closed, group/ungroup round-trips, and STL I/O.
