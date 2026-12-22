# Bambu Studio project-config templates

Each `<PROFILE>.json` here is the `Metadata/project_settings.config` Bambu Studio wrote into a real "Save Project" `.3mf`, kept byte for byte. fab's plates export emits it verbatim as its own project config, so Bambu opens the file on a real system printer with every key it expects (the TH change: a hand-assembled config broke against Bambu twice, and Bambu 2.8.2 drops the plates of any project whose config doesn't name a Bambu printer).

**Provenance and license.** Bambu Studio (https://github.com/bambulab/BambuStudio, AGPL-3.0) generated these files from its own system printer, process and filament profiles. They're machine parameters as Bambu wrote them, NOT code, and they're vendored with that credit (fab-scad itself is GPL-2.0-or-later; see the README's credits).

| Profile | Bambu Studio | Printer preset | Process preset | Filament preset | Saved |
|---|---|---|---|---|---|
| `H2C-0.4.json` | 2.8.2.61 | Bambu Lab H2C 0.4 nozzle | 0.20mm Standard @BBL H2C | Bambu PLA Matte @BBL H2C | 2026-10-15 by chotchki, unmodified system presets, 2-plate project |
| `H2D-0.4.json` | 2.8.2.61 | Bambu Lab H2D 0.4 nozzle (High Flow) | 0.20mm Standard @BBL H2D | Bambu PLA Matte @BBL H2D | 2026-10-16 by chotchki, unmodified system presets, 2-plate project |

**Rules**
- Never hand-edit a template. A changed key means a new save, so the file stays something Bambu actually wrote.
- The version a template records is stamped into every `.3mf` it rides in. Keep the OLDEST Bambu you support (a template newer than someone's Bambu gets a "newer version" prompt on open).
- No personal data: a template carries no print-host url, api key, serial or user id (`bambu_template`'s tests enforce it). The account id Bambu writes lives in the save's `3D/3dmodel.model`, which isn't vendored.

**Refreshing or adding one**
1. In Bambu Studio, select the system printer, process and filament presets unmodified, put objects on 2+ plates, then File > Save Project.
2. `unzip -p saved.3mf Metadata/project_settings.config > src/bambu_templates/<PROFILE>.json`
3. Add it to `BUILTIN` in `src/bambu_template.rs` and a row to the table above.
4. Run the Bambu CLI lane (`cargo test --test bambu_cli -- --ignored`) and open one export in the app.
