# Design

## Context

`src/bambu.rs` writes the plates `.3mf` for every caller, and it builds `Metadata/project_settings.config` by hand. With a `[printer.bambu]` block from `printers.toml` it writes 10 keys; without one, 6. The installed app, the web build and `fab slice` always take the 6-key path (proposal.md, Why).

What Bambu Studio actually does with that file, read from its source across 17 tags (scratch traces, 2026-10-15). The GUI facts below are source-read; the CLI ones were run:

- **The GUI gate** (2.8.2.60–.61 only): `printer_model` must be a BBL vendor model, OR `nozzle_diameter` must be present with an `extruder_type` of the same count. Fail both and the GUI drops the plates.
- **Plate membership is geometric.** `load_from_3mf_structure` only creates N plates; each object goes to the first plate whose cell its bounding box intersects (`PartPlate.cpp:5878-5940`). The grid is 1.2x the FINAL applied `printable_area`, `compute_colum_count` columns, rows into -Y. That's what `pack::grid_cols`/`plate_origin` already mirror.
- **A system printer id overrides the file's plate.** When `printer_settings_id` names a system preset, the file's `printable_area` is replaced by the preset's, unless `different_settings_to_system` lists it (`Preset.cpp:2266`, `PrintConfig.cpp:9273`). Printer, process and filament keys are backfilled from their system presets the same way.
- **Project options are NOT backfilled.** `nozzle_volume_type`, `flush_multiplier`, `flush_volumes_*`, `filament_map` and friends come from the file or from `FullPrintConfig` defaults, which have one entry. The GUI indexes `nozzle_volume_type` per extruder unchecked (`Plater.cpp:8990`), so a two-nozzle printer needs two entries.
- **The CLI dereferences config keys raw** (no defaults applied) and has no gate. Every tag segfaults on a missing `printer_settings_id`; 2.8.2.61 also does on `printable_height`.
- **Version stamps.** A file older than 2.7.0 gets compatibility rewrites (`skirt_per_object` < 2.7.0, wrapping detection < 2.2.0, old params < 2.0.0). A file newer than the app gets a non-fatal `Newer3mfVersionDialog`.

The proof run: the garage-door geometry with chotchki's real 2.8.2.61 H2C config (580 keys), re-laid on the 330 grid with 2.8.2.61 stamps, round-trips through the CLI with all 8 plates and every piece on its plate.

## Goals / Non-Goals

**Goals:**
- Every plates file carries a config Bambu's GUI gate accepts, the CLI loads, and whose project options are sized for the printer's real nozzle and filament count.
- A config without a printer can't be written: the type makes it unrepresentable, not a test.
- One printer resolver for the CLI verbs, desktop and web, with a built-in default when no `printers.toml` is found. It records where the printer came from (the built-in, or which `printers.toml`), and every front-end prints it, so a Finder launch landing on the built-in H2C while the repo's default is the H2D is visible rather than a silent swap.
- The plate grid and the packing area come from the printer's own Bambu geometry.
- A headless check against the real Bambu that a human runs at phase exit.

**Non-Goals:**
- Per-object settings, filament/AMS mapping per part, magnet pauses: backlog "6.5 Bambu 3mf settings embedding" and the colored-export line stay there.
- Printers beyond the H2C and H2D. (The H2D was "H2C only for now" on 2026-10-15; chotchki reversed that on 2026-10-16 after the skeptic pass found the preset-ids H2D packed left-nozzle-only and hand-typed its plate, so it becomes a template printer in TH.12. Preset ids stay for printers without a template.)
- A printer picker in the GUI. `printers.toml` (desktop/CLI) or the built-in default selects.
- Thumbnails, `<assemble>`, `filament_sequence.json` and the other ~16 entries a real save carries. The proof run shows Bambu doesn't need them to reconstruct plates.
- Bambu < 2.0 (major-version mismatch drops every fab export's config) and < 2.7.1 GUIs (unguarded `filament_colour`, which the template now carries anyway).

## Decisions

**D1. The config is a real save's `project_settings.config`, vendored verbatim, per printer profile.** Each template is the exact bytes Bambu wrote (`src/bambu_templates/<PROFILE>.json`, first `H2C-0.4.json` from `bambu_dual_plate.3mf`) and is emitted as-is: no re-serialization, no overwrites. The template IS the printer: its `printable_area`, `extruder_printable_area`, `printable_height`, `version`, `printer_model` and nozzle count are read from it, never restated in TOML. The bytes are embedded with `include_str!` so the `.app`, the web bundle and the CLI carry them with no filesystem (about 65 KB per template, compressible).
- *Alternative: identity-only config* (preset ids, `printer_model`, nozzles, plus whatever the CLI dereferences). Bambu backfills printer, process and filament values from system presets, but NOT the project options. We'd have to hand-size `nozzle_volume_type`/`flush_*`/`filament_map` for each printer, which is the same hand-assembly that broke twice. Rejected.
- *Alternative: build the config from the local Bambu install's profiles at export time.* Desktop-only, inheritance resolution to reimplement, and the web and the CLI on CI would still need a fallback. Rejected.
- *Alternative: patch fab-owned keys into the template.* No key needs it today: plate geometry is the printer's, and object-to-extruder lives in `model_settings.config`. If one ever does, the patch goes through a typed setter with a test. Deferred, not built.

**D2. The writer takes a non-optional target.** The export entry points take a `BambuTarget`: `Template(&'static Template)` or `PresetIds(BambuPreset)`. Neither variant can lack `printer_model` or nozzle diameters, and there is no `Option`. Every caller gets its target from D3's resolver, so `fab slice`'s `None` and the GUI's `default_bambu_preset()` returning `None` both go away. The model's `Application` stamp is `BambuStudio-<template version>` for a template target (2.8.2.61, above every compat threshold). The `PresetIds` path keeps `02.00.00.00`, since its config also says so.
- *Alternative: keep `Option` and fall back to a default inside the writer.* That hides the choice from callers and keeps "no printer" representable. Rejected.
- A printers.toml printer WITHOUT `[printer.bambu]` (a non-Bambu printer) gets a clear export error naming the fix, not a geometry-only 3MF: the plates export is Bambu's project format, and a silent geometry fallback is what this change removes.
- Bambu holds at most 36 plates (`MAX_PLATE_COUNT`, `PartPlate.hpp:36`) and indexes plate -1 past that, so an export needing more is an error up front.

**D3. One resolver, built-in default H2C.** `printers::resolve(toml: Option<&Path>, name: Option<&str>)` works like this:
1. A found `printers.toml`'s named or default printer wins.
2. Otherwise the built-in profile set applies, whose default is `H2C-0.4`.
3. `--printer X` without a `printers.toml` matches built-in profile names.

A `printers.toml` entry links a template with `[printer.bambu] template = "H2C-0.4"`. Such an entry may set `bed` only to NARROW the packing area (D4). Setting `plate`, or preset ids, alongside a template is a load error, because two sources of truth for one printer is how the 300-vs-330 drift happened. Entries without a template keep today's `plate` + preset-id fields and get `PresetIds`.
- The GUI calls the same resolver. Native walks up from the CWD as today, then falls back to built-ins, so a Finder-launched `.app` gets H2C, not 256 mm. The web skips the walk.
- `fab plan`'s bed z for a template printer becomes the template's `printable_height` (H2C 325).
- *Alternative: bundle `printers.toml` into the `.app`.* Fixes desktop only, and keeps the hand-typed plate numbers. Rejected.

**D4. Plate = `printable_area`; packing area = the nozzles' shared reach, narrowed by the configured bed.**
- **Usable rect.** The intersection of every `extruder_printable_area` rect, or `printable_area` for a single nozzle. H2C: x 25–325, y 0–320.
- **Pack area.** The usable rect's min corner, extended by `min(configured bed, usable size)` per axis. The configured bed is the Parts-tab fields, a model's `fab:config` printer, or the TOML `bed`.
- **Placement.** `pack::pack` packs into the pack area's size as today, and each placement is offset by its min corner. The grid stride uses the plate (`printable_area`).
- **The GUI follows.** `SceneCfg::set_configured_bed` stops slaving `plate` to `bed`: the web's W.3.8 hack existed only because the web had no real plate source, and D3 gives it one. That also kills a latent drift. Save bakes `scene.bed` into `fab:config`, which wins on reopen and used to copy the bed into the plate, so an H2D project went from a 350 plate to 325 after one Save. The co-pack preview's plate slabs and piece offsets use the same plate and pack-area values as the writer (one function in `pack`, not a GUI-side copy).
- *Alternative: left nozzle only (x 0–325).* More room, but a piece under x 25 is unprintable when Bambu's auto-mapping picks the right nozzle. chotchki chose the shared reach (2026-10-15).

**D5. `PresetIds` (the H2D path) becomes size-correct, not complete.** Beyond today's keys, it writes:
- `extruder_type` and `nozzle_volume_type` with one entry per `nozzles` entry (`"Direct Drive"`, `"Standard"`);
- `printable_height` from the TOML plate z.

Every value is a JSON string: Bambu's loader skips a number with a log line, and a skipped `nozzle_diameter` fails the gate.

That clears the gate both ways, keeps the GUI's unchecked per-extruder reads in bounds, and gets past every CLI deref. NO `filament_colour`. An earlier draft added it, and the skeptic pass caught that with it present, the CLI goes on to `get_min_flush_volumes`, which dereferences `filament_diameter` raw: a segfault at 1, 3 and 8 plates. The GUIs fab supports (2.7.1+) guard its absence. The config builder returns a `Result`; it used to fall back to an EMPTY config on a serialization error, which is the plate-dropping file itself.

**D6. Three checks, because no single one sees everything.** Each ships with the code it covers.
- **The headless lane** is `tests/bambu_cli.rs` with `#[ignore = "needs Bambu Studio; run with --ignored"]`. It copies the shape of `tests/slicer_parity.rs`: a discovery chain (`$BAMBU_STUDIO`, then `/Applications/BambuStudio.app/Contents/MacOS/BambuStudio`), skipping loudly when absent. For each built-in template, it writes 1-plate, 3-plate (two pieces sharing a plate) and 8-plate (3 columns, rows into -Y) projects. It runs the CLI with a temp `--datadir` and `--export-3mf`, and asserts:
  - exit 0;
  - "got plate count N";
  - the re-exported plate bindings;
  - the log reports the template version with no "old 3mf version" line.

  What it proves: the file loads, and it survives Bambu's own position re-bin against the file's `printable_area` (the CLI re-bins too; drift only shows from the third column on, so the 8-plate case is MANDATORY, and 1- and 3-plate passes say nothing about placement). It never loads system presets, so it can't see the GUI's re-bin on the system plate; the placement check and a profile cross-check cover that.
  - **The lane runs Bambu with `CFFIXED_USER_HOME=<tempdir>`** as well as a temp `--datadir`. Each CLI segfault leaves crash history, and the next run's `glfwCreateWindow` blocks on AppKit's modal "quit unexpectedly, reopen windows?" alert, which also lands on the user's screen. A retry doesn't clear it; the env var does (the skeptic ran about 45 runs clean with it).
  - **"No old-3mf rewrite" is asserted for template targets only.** Preset ids keep their 2.0.0.0 stamp, and Bambu logs its old-file adjustments for them on purpose.
  - **The profile cross-check** (same lane, reading the installed app's `Contents/Resources/profiles/BBL`) follows each printer's `printer_settings_id` through `inherits` and asserts that `printable_area`, nozzle count and the shared reach match what fab uses, and that the process and filament presets exist and list the printer as compatible. That is the only headless view of the GUI's system-preset backfill, and the only check that sees a wrong TOML `plate` on a preset-ids printer.
- **The placement check** is a unit test that runs with the writer. For every export it parses the written `3dmodel.model`, computes each build item's world footprint, and bins it against Bambu's grid for the template's `printable_area`: first intersecting cell wins, the same rule as `PartPlate.cpp:5878-5940`. It asserts that cell is the packed plate and that the footprint lies inside the shared reach. This one CI runs. It replaces `pieces_land_inside_their_plate_cells`, which only checks the item origin against a TOML bed.
- **The gate mirror** is a unit test over every config fab can write (each template, plus `PresetIds` for the H2D block in the repo's `printers.toml`). It asserts Bambu's two predicates (`Plater.cpp:303`, `:320`) and that every per-extruder and per-filament array matches the nozzle and filament counts.
- **The app itself** is the only judge of the gate. At phase exit, chotchki opens one H2C export and one H2D export on 2.8.2.61, then again after upgrading Bambu. That is TH.0's hand check, and it's recorded there.
- *Why the lane isn't in CI:* no Bambu on the runners, and installing it there would tie CI to an AGPL GUI app's release cadence. The lane runs at phase exit and after each Bambu upgrade, like the C++ oracle lanes.

**D8. Every caller passes the resolved target, and the file appears only on success.**
- `fab make` (`src/main.rs` → `auto::make` → `src/auto.rs:303`) and `fab slice` (`src/slicing.rs:59`, `:218`) take the D3 target and its plate instead of `bed, bed, None`.
- `auto::make` packs into memory and writes the file only after the pack succeeds. Same for every `export_plates` path: build the bytes, then write. This is the `export_plates_bytes` shape the windowed GUI already uses.
- The publish paths (`gui/src/publish_native.rs`, `fab publish`) skip a sibling plates file that is empty, and say so. They don't re-validate it, because TH's files are valid by construction and an old file is the user's business.

**D7. Provenance and license.** `src/bambu_templates/NOTICE.md` records, per template:
- that Bambu Studio 2.8.2.61 (AGPL-3.0, github.com/bambulab/BambuStudio) wrote it with Save Project, from UNMODIFIED system presets ("Bambu Lab H2C 0.4 nozzle", "0.20mm Standard @BBL H2C", "Bambu PLA Matte @BBL H2C");
- chotchki, 2026-10-15; the bytes are verbatim;
- how to refresh it.

README's credits section gains a line. Checked: the H2C template carries no paths, hosts, serials or user ids. The `DesignerUserId` lives in the save's `3dmodel.model`, which is not vendored. Chosen by chotchki, 2026-10-15.

## Risks / Trade-offs

- [Template values freeze at 2.8.2.61. A later Bambu whose system H2C preset changes shows the project as modified and keeps the old values] → Refresh the template when the lane or a dogfood shows drift; NOTICE.md says how. Stamping the OLDEST supported 2.8.x keeps 2.8.2 users clean (a newer stamp would pop `Newer3mfVersionDialog` there).
- [Bambu changes its loader again (it has twice)] → The lane is the tripwire, re-run after every Bambu upgrade. Watching Bambu releases from `sustain.yml` is a backlog line, not TH.
- [The lane can't see the GUI gate] → The gate mirror covers its predicates. Phase exit adds chotchki opening one H2C and one H2D export in the GUI on 2.8.2.61, then again after upgrading to the current Bambu.
- [The shared reach shrinks the H2C's packing width 330 → 300, so some models need more plates] → Accepted for printability. The configured bed can't widen it.
- [`printers.toml` stays H2D-default while the built-in default is H2C, so repo-CWD and Finder runs target different printers] → Open question below; a one-line flip.
- [The template's filament (PLA Matte) isn't what's loaded in the AMS] → Bambu re-maps filament to the AMS at print time; the plates and printer are what matter here.

## Migration Plan

- `printers.toml`: the H2C entry gains `[printer.bambu] template = "H2C-0.4"`, and its hand-typed `bed` goes (derived). H2D is unchanged apart from D5's derived keys.
- Old plates files are not rewritten. Re-exporting one produces the new shape.
- Rollback is a revert. Nothing persistent depends on the new config, and fab's own 3MF import (TF) reads geometry only.

## Open Questions

- Should the repo's `printers.toml` default flip from H2D to H2C, so repo-CWD runs match the installed app? It's a one-line, deferrable call for chotchki at TH.0.
