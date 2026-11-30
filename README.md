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
- Workplane on any face (W), ruler with editable distances (R), smart snap guides, align dots (L), distribute.
- Text (T) in any installed font, SVG import, and a sketch tool (K) that extrudes a drawn outline.
- Generators: gear, bolt, nut, spring, print-in-place hinge, box with lid, honeycomb, rounded box, countersink.

## Voice Copilot

Press **Talk** under the Copilot's input and say a request ("add a twenty millimetre cube", "make the hole bigger").
**Hands-free** keeps listening after each answer until you say "stop listening". Speech is recognised offline by
the engine built into Windows; common mis-hearings are fixed ("queue" becomes "cube", "whole" becomes "hole",
"sixty by forty by four" becomes "60 x 40 x 4") and the Copilot says what it changed (turn that off under Voice in
its settings).

## AI agents (MCP server)

Turn on **Let AI agents use TinkerRust** in the Copilot's settings (or start with `--mcp`). The app then serves the
Model Context Protocol on `http://127.0.0.1:47801/mcp` (this computer only; requests from web pages are refused),
so Claude Code, Claude Desktop, Cursor or VS Code agents can design in the open window:

```
claude mcp add --transport http tinkerrust http://127.0.0.1:47801/mcp
```

Tools: `get_scene`, `run_commands` (the Copilot's JSON command language; one undo step per call),
`check_scene` (printability), `ask_copilot` (hand a request to the built-in Copilot and wait for it),
`render_image` (PNG of the 3D view) and `export_stl`. Every call shows up in the Copilot chat.

## Routing, cost and benchmark

In the Copilot's settings (gear button) under **Routing & cost**:

- **Send quick edits to a fast model:** clear edits ("make it red", "move the peg left") go to a small model
  (automatically the biggest installed one up to ~4.5B), new builds stay on the main model. Rules decide clear cases
  instantly; an optional **decision model** settles unclear ones.
- **Cost:** every OpenRouter answer shows its real token count and price, with an estimate up front when the model's
  price is known. A **monthly budget** stops cloud requests once it's reached.
- **Model benchmark:** runs five fixed design prompts on the models you tick, builds each answer in a scratch design
  and scores it (commands that work, geometry checks, holes really cut), with time and cost per model.

## Pictures to parts

Rebuild a real object from 1-9 photos or sketches (toolbar **Pictures to parts**, File menu, or open/drop images):

1. Tag each view (Front, Back, Left, Right, Top, Bottom, Iso, Detail); file names like `bracket_top.jpg` are
   tagged automatically. Tagged side views can be shown as see-through **ghost backdrops** around the workplane.
2. Set the object's width in mm (the scale) and add notes such as "holes are M4".
3. Pick the **vision model** and the **planner model** separately (local Ollama or OpenRouter), then
   **Read views and plan parts**. The planner returns a parts list in an editable table.
4. **Build exactly** adds every part and groups each piece by its group name (one undo step), or
   **Ask Copilot to build it** hands the table to the Copilot's builder model.

## History, library and sharing

- **Autosave** every 45 s while there are unsaved changes; after a crash (or quitting without saving) the next start
  offers to recover the design.
- **Versions** (File > Versions...): named snapshots with thumbnails, stored inside the `.trd` file. Restore is undoable.
- **My Library** (palette): save selected objects as a reusable part and place it into any design.
- **New from template**: keychain tag, phone stand, cable clip, box with lid, gear pair.
- **Export share bundle**: a folder with the `.trd`, a repaired STL, a colour 3MF and a PNG preview.
- Saves are atomic (write to a temp file, then rename), so a crash can't corrupt the last good file.

## Printing

- **Printer presets** (status bar): Bambu, Prusa, Creality, Anycubic, Elegoo and Voron beds. The bed outline turns
  red and the status bar names any object that sticks out of the build volume.
- **Print > Show overhangs** paints faces steeper than 45° red. **Check printability** reports cracks, overhang area,
  walls thinner than 1.2 mm (marked orange), bed fit, and floating or sunken parts.
- **Auto-orient** (Print menu or Inspector) turns a part to need the least support. **Split at Z** cuts a part in
  two and lays the top half on its cut face.
- **Export STL** welds the CSG seams and closes T-junction cracks, so exports are watertight.
  **Export 3MF** keeps each part's colour (and multicolour groups) for multi-material slicers.

## AI Copilot

Open it with **✨ AI Copilot** in the toolbar or **Ctrl+L**. Describe what you want ("a 50 x 30 mm name tag with a
keyring hole", "add 4 feet under the box", "make the hole 2 mm bigger") and press Enter. The Copilot sees your
current design and answers with editor commands (add shapes, holes, group, move, align, mirror, color, and more).

- **Streaming:** the reply appears live and each command is applied the moment the model finishes writing it.
  **Stop** cancels, and the whole answer is **one undo step**.
- **Check & fix:** when the AI groups parts, the real geometry is checked for holes that cut nothing, holes buried
  inside the material and parts that float apart. If it finds any, the design is reset and the model gets one
  chance to send a corrected answer, still as one undo step (⚙ → "Check & fix AI builds").
- **Instant commands:** simple requests ("add a red 30mm box", "undo", "group them", "make it a hole",
  "top view") run immediately without a model.
- **Local models (Ollama):** the best installed builder model is picked automatically (qwen3 first). If it doesn't
  fit in memory, the Copilot retries with the next smaller installed model and keeps using it for the session.
  Change the model in the panel header or ⚙ settings.
- **Cloud models (OpenRouter):** ⚙ → paste an [OpenRouter](https://openrouter.ai/keys) key (or set
  `OPENROUTER_API_KEY`), **Save & test**, then **Browse cloud models** to pick Claude, GPT, Gemini, Qwen, DeepSeek
  and others as the **Builder** or **Vision** model (prices, context size and 👁 vision support are shown).
- **Pictures:** attach 1–9 PNG/JPEG pictures (📎, or drop them on the window). A vision model (local, e.g.
  `qwen2.5vl:7b` or `llama3.2-vision`, or a cloud model) describes the parts, sizes and holes, and the builder
  model recreates them. Several pictures are treated as views of the same object.

`examples/robot-arm/` has five parts (base, shoulder clevis, link, servo mount, gripper finger) built by Claude
Haiku 4.5 through the Copilot; open them with File ▸ Open or `tinkerrust examples
obot-arm-base.trd`.

Settings (models, Ollama host, OpenRouter key) are saved in `%APPDATA%	inkerrust\settings.json`.

Recommended local setup:

```powershell
ollama pull qwen3:8b
```

```powershell
ollama pull qwen2.5vl:7b
```

On machines with less free memory, use `qwen3:4b` instead of `qwen3:8b`.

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
| AI Copilot | Ctrl+L (Enter sends, Shift+Enter new line) |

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
src/app/copilot_ui.rs  Copilot panel: chat, model pickers, pictures, applying commands
src/copilot.rs     Copilot command language, prompt, streaming parser, instant commands
src/llm.rs         model worker: Ollama + OpenRouter streaming, vision, model picking
src/openrouter.rs  OpenRouter API client
src/settings.rs    saved settings
src/scene.rs       document model, shapes, grouping
src/primitives.rs  shape geometry generators
src/csg.rs         BSP CSG (union/subtract/intersect)
src/mesh.rs        mesh type, transforms, ray picking
src/render.rs      OpenGL renderer (shading, hole stripes, grid)
src/camera.rs      orbit camera, projection and picking math
src/io.rs          .trd save/load, STL import/export
```

`cargo test` checks the CSG volumes, that every primitive is closed, group/ungroup round-trips, STL I/O, the
Copilot command parser and executor, and the OpenRouter client (against a local mock server). With Ollama running,
`cargo test live_ollama -- --ignored --nocapture` runs a real model end to end (set `TR_TEST_MODEL` to choose it).
