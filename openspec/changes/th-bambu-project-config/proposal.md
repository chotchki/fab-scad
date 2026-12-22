# Phase TH - Bambu multi-plate export opens as a project in Bambu Studio 2.8

## Why

Bambu Studio 2.8.2 opens a fab-exported plates `.3mf` with "The 3mf file has invalid config, load geometry data only" and every piece lands on ONE plate (`models/garage_door/garage_door-plates.3mf`, 8 plates, dogfooding v1.4.2 on 2026-10-15). The plates are the whole point of that export, and the paths that hit this are exactly the ones a user takes: the installed desktop app, the web build and `fab slice`.

The trigger is a Bambu regression that 2.8.3.65 already relaxed, but upgrading only hides the bug in fab. The config fab writes has now broken against Bambu twice, and even when it loads, Bambu builds a throwaway printer from it instead of opening on the user's own.

## What Changes

- Root cause, diagnosed 2026-10-15 against the Bambu Studio source (v02.08.02.61 plus 16 older and newer tags) and its own headless CLI:
  1. **The GUI gate** (`src/slic3r/GUI/Plater.cpp:8449`, added in 2.8.2.60 by upstream `83a950fb` "crash when load 3mf project"). A project config loads only if `printer_model` names a Bambu vendor model (`is_bbl_vendor_config`, :303) OR `nozzle_diameter` is present with an `extruder_type` of the same count (`check_project_config`, :320). Fail both and `load_config` goes false: one modal dialog, geometry only, the plate data dropped (:8595 `reload_all_objects` instead of `load_from_3mf_structure`), and the pieces re-centered as one rigid group so most hang off the single plate. Upstream `926a61e1` ("too strick check … old 3mf doesn't have nozzle_diameter") makes a missing `nozzle_diameter` pass again from 2.8.3.65 on.
  2. **fab writes a 6-key config with neither key** whenever it has no preset, which is almost always:
     - The installed app finds `printers.toml` by walking up from the CWD, and a Finder-launched `.app` starts in `/` (the W.3.21 fix moved the library root off the CWD and missed this sibling).
     - The web build has no CWD at all.
     - `fab make` loads the H2D preset and its 350 plate from `printers.toml`, then passes `None` and the 325 bed (`src/auto.rs:303`).
     - `fab slice` does the same (`src/slicing.rs:59`, `:218`).
     - Only a dev `cargo run` from inside the repo ever wrote preset keys.
  3. **The minimal config was always fragile.** It worked on 2.7.1.62, where U.3.21 dogfooded it, and works again on 2.8.3.65+. But 2.0 through 2.7.0 dereference `filament_colour` unguarded before loading plates, which fab never writes. And with no `printer_settings_id`, Bambu builds a throwaway single-extruder printer named after the file, with the file's hand-typed plate size (300x320 here) instead of the real H2C's 330x320.
  4. **The preset path is only half right.** Its `printer_model` clears the GUI gate, but the project options Bambu does NOT backfill from presets (`nozzle_volume_type` and the other per-nozzle and per-filament arrays) default to one entry on a two-nozzle printer, and the GUI indexes them unchecked. Bambu's CLI segfaults on keys it doesn't carry (`printable_height` at `BambuStudio.cpp:2051`, after `printer_settings_id` at :1965 for the preset-less file), so no headless check can open what we write today, preset or not.
  - Proof: the same garage-door geometry with the config from a real 2.8.2 "Save Project" (chotchki's `bambu_dual_plate.3mf`, H2C) loads all 8 plates through the CLI and exports them back (exit 0). With only the preset-id keys, it segfaults. Re-laid on the H2C's 330 grid with 2.8.2.61 stamps, it loads with none of Bambu's old-version rewrites.
  - The CLI's limits: it re-bins by position against the FILE's `printable_area`, while the GUI re-bins against its system printer's. Grid drift only crosses a cell from the third column on, so a 1- or 3-plate round trip proves nothing about placement, and the 8-plate case is mandatory. The CLI also never runs the GUI gate. So the CLI proves a file loads and survives a re-bin on its own grid; the gate is proven by opening the file in the app, and the system-plate re-bin by the placement test plus a cross-check against Bambu's installed machine profiles. (Corrected after the skeptic pass, 2026-10-15: an earlier draft said the CLI echoes the declared bindings.)
- A failed export no longer leaves a plates file behind. Today `fab make` creates the file before packing, so a piece that doesn't fit leaves a 0-byte `.3mf` beside the model, and both publish paths upload whatever `<stem>-plates.3mf` is there.
- The writer emits a COMPLETE project config: a real Bambu Studio save's config per printer profile, vendored as a template, with only the keys fab owns overwritten. It can't be called without a profile, so a config missing `printer_model` or `nozzle_diameter` becomes unwritable instead of merely untested.
- Printer profiles ship inside the binary, so the installed app, the web build, `fab slice` and `fab make` export the same file a repo-CWD run does. A `printers.toml` that is found still selects and overrides.
- Plate size and usable area come from the profile's own `printable_area` and per-nozzle `extruder_printable_area`, not hand-typed numbers. For the H2C that's a 330x320 plate (`printers.toml` has no plate for it, and the Parts tab exported 300x320), packed within the reach both nozzles share. This one is forced: once a file names a system printer, Bambu replaces the file's `printable_area` with the printer's own, and plate membership is pure bounding-box geometry, so pieces laid on any other grid misbin.
- The model's `Application` stamp and the config's `version` match the template's Bambu version, so 2.8 stops running its "old 3mf version" rewrites (`keep old params`, `enable_wrapping_detection`, `skirt_per_object`) on our files.
- A new opt-in acceptance lane runs the real Bambu Studio CLI when it's installed. It exports a multi-plate project per shipped profile and requires exit 0 plus every plate and every piece's plate preserved through Bambu's own round trip. It's not in CI (no Bambu on the runners), so it runs at phase exit, like the C++ oracle lanes.
- The claims that a minimal config "still loads the plates" are corrected where they live (`src/bambu.rs` FACT 3, `src/printers.rs`, `gui/src/scene.rs`).

## Capabilities

### New Capabilities

- `export/bambu-3mf`: the multi-plate `.3mf` that `fab make`, `fab slice` and the app's Export write. It covers what Bambu Studio must load from it (every plate, each piece on its plate, the named printer/process/filament presets), which printer it targets when there's no `printers.toml`, and how the plate size and usable area are chosen.

### Modified Capabilities

None. `openspec/specs/` is still empty (TF's `import/3mf` syncs at its archive), and nothing specs the export yet.

## Impact

- `src/bambu.rs`: config generation and the model's version stamp; the module doc's three FACTs rewritten against 2.8.2.
- `src/printers.rs` + `printers.toml`: a profile names its template; plate, usable area and height come from it.
- Vendored templates: one real-save `project_settings.config` per profile (H2C now; H2D from a second save), each recording its Bambu version and where it came from.
- Callers that pick a printer: `gui/src/scene.rs` (`load_default_printer`'s CWD walk), `gui/src/state.rs` (`set_configured_bed` slaving the plate to the bed), `gui/src/print.rs` (native + web Export), `src/slicing.rs` (`fab slice`: `plate = bed`, no preset), `src/auto.rs` + `src/main.rs` (`fab make`), and the publish paths that attach the plates file.
- Tests: unit tests for the config (the GUI gate's two predicates hold, array sizes agree with the nozzle count, fab-owned keys overwrite) in the same tasks as the code, plus the opt-in Bambu CLI lane. Templates are synthetic-free real saves with no personal data (checked: no paths, hosts, serials or user ids).
- Owning doc: `docs/auto-pipeline.md` owns the pipeline. Its step 5 (export) points at research notes that don't exist and describes the gate Bambu replaced; it gets rewritten. `SPEC_workflow.md` flags "Bambu settings in the 3mf" as an unknown, and this change answers the plate-and-printer half. The new `export/bambu-3mf` spec owns export behavior once it syncs. The backlog's "6.5 Bambu 3mf settings embedding" (per-object settings, magnet pauses) stays in the backlog. TH only makes the project load, and its line gets amended to say so.
- License: the templates are data written by Bambu Studio (AGPL-3.0) from its system profiles; fab-scad is GPL-2.0-or-later. How they're vendored and attributed is a design decision (see design.md).
- Release reach: CI on every push. A `v*` tag ships it in the `fab` CLI, the desktop app (dmg/.app via `latest.json` to every installed app that checks), the Windows installer and the web bundle at once. hotchkiss.io's editor gets it when its pin moves. No one-way door: no updater or key change, and the file we write changes shape, but nothing persists it.
