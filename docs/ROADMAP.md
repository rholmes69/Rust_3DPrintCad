# TinkerRust 3D: 10 proposed enhancements

Ordered roughly by value for 3D-printing users, and by how much they build on what already exists.

## 1. Multi-view picture → components (1–9 views): done (tagged views, ghost backdrops, scale, per-step models, editable parts table)

Today the Copilot can read attached pictures and build from one combined description. This turns that into a
dedicated workflow for reverse-engineering real parts.

- **Views:** a dialog that takes 1–9 images, each tagged Front / Back / Left / Right / Top / Bottom / Iso /
  Detail. Each image is shown as a backdrop plane in the viewport so you can trace or check against it.
- **Scale:** an optional known measurement ("this edge is 42 mm") or a ruler/coin in the photo.
- **Separate model per step:** pick, from OpenRouter or local Ollama:
  - a vision model to read the views
  - a planner model to produce a component list (parts, primitives, dimensions, holes)
  - a builder model to emit the commands
- **Review:** the component list appears as an editable table before anything is built. Each component becomes
  its own named group, so parts can be adjusted or printed separately.
- **Builds on:** `llm::describe`, picture attachments, `copilot::apply`, and the `ChatReq.images` list.

## 2. "Check & fix" agent loop: done

After an AI build, run geometry checks:

- floating parts
- holes that don't cut all the way through
- holes left ungrouped
- coincident duplicates
- walls thinner than the nozzle (for example 1.2 mm)
- overhangs steeper than 45°

The findings and bounding boxes go back to the model, which sends fixes, for up to 2 rounds. All of it stays one
undo step. Rust Blender's reviewer stage is the reference.

## 3. Text, SVG and sketch shapes: done

- **Text shape:** TTF/OTF outlines via `ttf-parser`, triangulated and extruded, with font, size and depth.
  This is one of TinkerCad's most-used shapes (name tags, signs).
- **SVG import:** extrude logos and paths.
- **Sketch tool:** draw a closed polygon or spline on the workplane, then extrude or revolve it.

## 4. Parametric shape generators (and AI-written ones): done (9 built-in generators; AI-written ones still to do)

- **Built-in generators:** gear (module, teeth), threaded rod and nut (metric pitch), spring, hinge, box with
  snap lid, honeycomb panel, rounded box (fillet radius), countersunk screw hole.
- **Scripted generators:** let the AI write small sandboxed scripts (for example with Rhai) that output shapes.
  "Make a 30-tooth gear with a 5 mm D-shaft hole" then becomes exact geometry instead of an approximation.

## 5. Printability toolkit: done (overhang highlight, thin-wall check, repair, bed presets, auto-orient, split, 3MF)

- Wall-thickness heat map and overhang highlighting in the viewport.
- Manifold check and repair: weld vertices and remove T-junctions from the CSG output.
- Printer bed presets (Prusa MK4, Bambu X1/A1, Ender 3 and others) with an out-of-bounds warning.
- Auto-orient for the fewest supports.
- Split a part for printing.
- **3MF export** with per-part colours, so multicolour groups go straight to a multi-material slicer.

## 6. TinkerCad workflow tools: workplane and ruler: done

- **Workplane tool:** drop the workplane onto any face to build on slanted surfaces.
- **Ruler:** place it to see and type exact distances between shapes.
- **Smart snap:** to faces, edges and centres.
- **Align tool:** clickable dots like TinkerCad's, plus "distribute evenly".

## 7. MCP server for external AI agents: done (streamable HTTP on 127.0.0.1:47801, all six tools)

Run a local Model Context Protocol server on 127.0.0.1 with these tools: `run_commands`, `get_scene`,
`check_scene`, `ask_copilot`, `render_image`, `export_stl`. Claude Desktop, Claude Code, Cursor and VS Code
agents could then design in the live app. Every call shows in the Copilot chat and is one undo step. This reuses
the same JSON command language.

## 8. Smarter model routing and cost control: done (quick-edit routing, usage and budget, benchmark panel). tev1 itself can't be used: Ollama exposes only a "decision" capability for it and rejects chat/generate requests, so any small chat model decides instead.

- **Two-stage routing:** a small decision model (for example `tev1`, which is already installed here) handles quick
  edits in under a second and hands large builds to the builder model.
- **Cost display:** a token and dollar estimate before and after each OpenRouter request, with a monthly budget cap.
- **Model benchmark panel:** runs a fixed set of design prompts on chosen models and scores them by whether the
  checks pass, plus speed and cost. This helps you pick the best model for your hardware or budget.

## 9. Voice Copilot: done with Windows' built-in offline recognizer instead of Whisper (no model download or native build)

Push-to-talk (or hands-free) with local Whisper speech-to-text, fixes for common 3D-term mishearings ("queue" to
"cube"), and spoken confirmations ("Added a 5 mm hole"). This is useful when your hands are busy measuring a real
part.

## 10. Design history, library and sharing: done (autosave/recovery, versions with thumbnails, library, templates, share bundle)

- Named versions and a visual undo-history timeline (thumbnails).
- Autosave with crash recovery.
- A personal part library (save a group as a reusable component; drag it into any design).
- Starter templates (keychain, phone stand, cable clip, box with lid).
- One-click export of a share bundle: `.trd`, STL/3MF and a rendered PNG preview.

---

# Elegoo Centauri printer roadmap

The same printer features as FormForge (`D:\Rust_Fusion360`, its `docs/ROADMAP.md`), built for
TinkerRust's shapes. Item 10 there (multi-colour with the CANVAS) is not built in either app.

## 1. Centauri printer and material presets: done
> `print::PRINTERS` has the Elegoo Centauri, Centauri 2, Centauri Carbon and Centauri Carbon 2
> (256 x 256 x 256 mm, 0.4 mm hardened nozzle, enclosed); new installs start on the Centauri Carbon.
> **Print > Material** (`src/printer.rs`): PLA, PETG, ABS, ASA, TPU, PET-CF and PA-CF set the overhang
> angle and the thinnest wall that Print > Check printability and Show overhangs use, with notes on
> abrasive filaments (hardened nozzle) and warping ones (enclosure).

## 2. Fit calibration coupon: done
> File > New from template > **Fit calibration coupon**: M3 holes from 3.0 to 3.5 mm and 5 mm peg holes
> with gaps from -0.1 to +0.4 mm, numbered 1-6, plus the peg. **Print > Fit calibration...** turns the
> hole numbers you find into a hole offset, a press fit and a sliding fit, saved per printer and
> material. New hinges, nuts and boxes with lids take their clearance from it, and **Use in this
> design** updates the ones already placed.

## 3. Plate layout: done
> **Print > Plate layout...** (or `--plate`): the bed to scale, every visible part laid flat in its
> least-support orientation, squared up and packed onto as many plates as needed, with copies,
> dragging, 90° turns, off-bed and overlap warnings, and one 3MF per plate in bed coordinates.
> `tinkerrust --export-plates <folder> <design.trd> [--copies N]` does it without a window.
> Also fixed: the 3MF ZIP directory had 4 stray bytes per file, so strict readers rejected it.

## 4. Split oversize parts with joints: done
> **Split...** in the Inspector (`src/split.rs`) cuts a part across X, Y or Z into numbered pieces
> ("Arm 1", "Arm 2") joined by **dowel pins** (holes at the pin's size plus the measured hole offset,
> as far apart as the section allows), a **dovetail** (gap from the sliding fit), **bolted ears** or
> nothing (glue); the status bar lists the pins, screws and nuts to buy. A part too big for the bed
> gets **Split to fit** in the Plate window: even cuts across its longest side with dowels. Not built:
> a parts list (TinkerRust has no BOM) and splitting from the Copilot.

## 5. Print-ready robot features: done
> New generators: **Insert Boss** (heat-set insert hole, 0.5 mm deeper than the insert), **Nut Pocket**
> (a hole shape: hex pocket, two bridging layers, then the screw hole), **Teardrop Hole** (a horizontal
> hole shape with a 45° point) and **Snap-fit Arm** (the printability check tests the hook against the
> material's strain limit and says how deep it may be). Their hole offset comes from the fit
> calibration, and the Copilot can add them by name. The existing Hinge generator is the print-in-place
> hinge; its clearance comes from the sliding fit + 0.2 mm.

## 6. Slice with Elegoo Slicer or OrcaSlicer: done
> `src/slicer.rs` (from FormForge) and the Plate window (toolbar **Plate**): **Slice plate** / **Slice
> all** run the slicer's command line in the background, with each profile merged with its parents,
> and show the slicer's time, grams, metres and cost; **Save G-code...** keeps the file and **Open in
> slicer** opens the plate in the slicer's window. **Slicer settings** holds the slicer path (found in
> `Program Files` on every drive when empty), the quality and the filament. `--slice-plates <folder>
> <design.trd> [--copies N]` does it without a window, and `--slice` slices plate 1 at start. A 20 mm
> cube sliced with Elegoo Slicer 1.5.2.2 in 23 s (`TR_TEST_SLICER=1`).

## 7. Printer connection and live status: done
> `src/sdcp.rs` and `src/cc2.rs` (from FormForge) and the **Printer** window (toolbar **Printer**, or
> `--printer`): off until turned on; **Find printers** or an address; the Centauri Carbon over SDCP
> and the Centauri Carbon 2 over its local MQTT server (LAN Only mode and the access code from the
> printer's screen). State, file, progress, layer, time left and temperatures; a status-bar badge;
> a Windows notification when a print finishes, fails, stops or pauses. The Copilot answers "how's
> my print?" from it, and the MCP server has `printer_status` (also `--printer-status`). Tested
> against pretend printers; not yet against the real one from TinkerRust.

## 8. Print on the Centauri Carbon 2, with history: done
> **Print on printer...** in the Plate window (after slicing) shows a confirmation with the plate's
> outline, time, filament, parts and the bed-level and timelapse options; nothing is sent until you
> click **Print**. Then the G-code is uploaded over the LAN (port 80) and started over MQTT. The
> Printer window gets **Pause**, **Resume** and **Stop** (Stop asks first) and a **Print history**
> per design (`print_history.json` next to the settings) with times, filament and snapshots.
> `--print-plate` slices plate 1 and opens the confirmation. Ported from FormForge; tested against a
> pretend printer only.

## 9. Chamber camera and print check: done
> **Camera** (toolbar, or `--camera`): the Carbon 2's chamber camera (MJPEG on port 8080), a
> **Snapshot** button that files the picture with the print history, and an optional print check:
> every few minutes a vision model looks at a frame for spaghetti or a part come loose. A local
> Ollama vision model is the default; a cloud model runs only if chosen, with its cost per check
> shown and the Copilot's monthly cloud budget applied. A bad verdict warns you and offers Pause;
> nothing is paused by itself. No vision model is installed on this PC yet (`qwen2.5vl:3b`, about
> 3.2 GB, would do).

## 10. Not planned here
> FormForge's item 10 was left out of TinkerRust.
