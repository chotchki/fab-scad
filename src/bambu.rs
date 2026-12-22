//! Bambu Studio / OrcaSlicer multi-plate project `.3mf` writer (Track C follow-on, Phase 12).
//!
//! A Bambu project `.3mf` is an OPC zip. What Bambu Studio does with one, read from its source across
//! 17 tags and run through its CLI (TH, 2026-10-15; the trace lives in the TH change's design.md):
//!
//!   1. **Recognition is one string.** `3D/3dmodel.model`'s `<metadata name="Application">` must start
//!      with `BambuStudio-` (`bbs_3mf.cpp:4225`), else the file opens as plain geometry. The version
//!      after it matters too: below 2.7.0 Bambu rewrites settings for compatibility, and above the
//!      app's own version it asks first. A template target stamps its template's version.
//!   2. **The config must name a Bambu printer.** 2.8.2.60–.61 load a project config only if its
//!      `printer_model` is a Bambu vendor model OR `nozzle_diameter` comes with a same-size
//!      `extruder_type` (`Plater.cpp:303`, `:320`, gate at `:8449`; added upstream in `83a950fb`,
//!      relaxed in `926a61e1` for 2.8.3.65). Fail it and the plates are dropped. A named system printer
//!      then OVERRIDES the file's `printable_area` with its own, and the per-nozzle and per-filament
//!      project options are NOT backfilled, so they must be sized right in the file. That is why the
//!      config comes from a [`BambuTarget`] (a real save's template, or size-correct preset ids) and
//!      why there is no target-less export.
//!   3. **Plate membership is POSITIONAL.** Bambu creates N plates from `model_settings.config`, then
//!      bins each object to the first plate cell its bounding box intersects (`PartPlate.cpp:5878`).
//!      The cells are its global grid: stride = 1.2 × the FINAL printable area, `compute_colum_count`
//!      columns, rows into -Y, plate 0 at the origin (`pack::plate_origin`). So every piece is placed
//!      inside its plate's cell, within the reach every nozzle shares (`pack::PlateLayout`), and the
//!      grid strides on the target's own plate. Bambu's CLI re-bins the same way against the FILE's
//!      printable area (drift only crosses a cell from the third column on, so it takes 7+ plates to
//!      see), while the GUI re-bins against its system printer's; the placement test here checks the
//!      written geometry against the target's plate either way. Bambu holds at most 36 plates
//!      (`MAX_PLATE_COUNT`) and misindexes past that, so an export needing more is an error.
//!
//! The project is 5 zip entries: `[Content_Types].xml`, `_rels/.rels`, `3D/3dmodel.model`,
//! `Metadata/model_settings.config`, `Metadata/project_settings.config`. No gcode or thumbnails:
//! Bambu re-slices on open, and a real save's ~16 other entries aren't needed to rebuild the plates.

use fab_lang::VecExt;
use std::borrow::Cow;
use std::io::{Seek, Write};
use std::path::Path;

use anyhow::{Context, Result, ensure};

use crate::bambu_template::Template;
use crate::pack::{self, Footprint, PlateLayout, Rect, grid_cols, plate_origin};
use crate::printers::BambuPreset;
use fab_lang::Vec3;

/// An indexed triangle mesh: vertices and 0-based triangle indices into them.
pub struct Mesh {
    pub verts: Vec<[f64; 3]>,
    pub tris: Vec<[u32; 3]>,
}

/// A piece placed on a plate. Its `mesh` is authored in the plate's LOCAL frame: oriented to its
/// print build-up (+Z up), seated on the bed (min z = 0), and shifted so its XY footprint's
/// min-corner is the local origin. `at` is where that min-corner sits on the plate (mm from the
/// plate's front-left corner), inside the target's packing area. The writer adds the grid origin.
pub struct Placed {
    pub mesh: Mesh,
    pub at: [f64; 2],
}

/// The Bambu printer a plates file targets (TH.2). There is deliberately no "none": a config that
/// names no Bambu printer loses its plates in 2.8.2, and loads onto a throwaway printer elsewhere.
#[derive(Clone, Debug)]
pub enum BambuTarget {
    /// A real save's config, emitted verbatim (`bambu_template`).
    Template(&'static Template),
    /// A printer with preset names but no vendored template: a size-correct config built from them.
    PresetIds(PresetIdsTarget),
}

/// [`BambuTarget::PresetIds`]'s printer geometry, from `printers.toml`.
#[derive(Clone, Debug)]
pub struct PresetIdsTarget {
    pub preset: BambuPreset,
    /// The printable area's `[x, y]` (the TOML `plate`, else its `bed`).
    pub plate: [f64; 2],
    /// Where pieces may go on the plate: the TOML `bed` from the plate's corner.
    pub reach: Rect,
    /// `printable_height`, mm.
    pub height: f64,
}

impl BambuTarget {
    /// The printable area's `[x, y]`: Bambu's plate size, which the plate grid strides on.
    pub fn plate(&self) -> [f64; 2] {
        match self {
            BambuTarget::Template(t) => t.plate,
            BambuTarget::PresetIds(p) => p.plate,
        }
    }

    /// Where every nozzle prints, within the plate.
    pub fn reach(&self) -> Rect {
        match self {
            BambuTarget::Template(t) => t.reach,
            BambuTarget::PresetIds(p) => p.reach,
        }
    }

    pub fn printer_model(&self) -> &str {
        match self {
            BambuTarget::Template(t) => &t.printer_model,
            BambuTarget::PresetIds(p) => &p.preset.model,
        }
    }

    /// The plate grid + packing area for a configured `bed` (which only narrows the reach).
    pub fn layout(&self, bed: [f64; 2]) -> PlateLayout {
        PlateLayout::new(self.plate(), self.reach(), bed)
    }

    /// The Bambu Studio version the project claims: the template's own, so 2.8 runs none of its
    /// old-file rewrites on it; preset ids keep 2.0.0.0, the shape they've always had.
    fn version(&self) -> &str {
        match self {
            BambuTarget::Template(t) => &t.version,
            BambuTarget::PresetIds(_) => "02.00.00.00",
        }
    }

    /// `Metadata/project_settings.config`.
    fn project_config(&self) -> Result<Cow<'static, str>> {
        Ok(match self {
            BambuTarget::Template(t) => Cow::Borrowed(t.bytes),
            BambuTarget::PresetIds(p) => Cow::Owned(preset_ids_config(p)?),
        })
    }
}

/// The preset-ids project config (TH.2, design D5). It names the presets, so Bambu backfills every
/// printer/process/filament value from them, and it sizes the project options Bambu does NOT backfill
/// but indexes per nozzle unchecked: `extruder_type` and `nozzle_volume_type`. `printable_height` is
/// there because Bambu's CLI dereferences it raw. Every value is a JSON STRING: Bambu's loader skips a
/// number with only a log line (`Config.cpp:1045`), and a skipped `nozzle_diameter` fails the load
/// gate. No `filament_colour`: with it present the CLI goes on to read `filament_diameter` raw
/// (`get_min_flush_volumes`) and segfaults, and the GUIs fab supports (2.7.1+) guard its absence.
fn preset_ids_config(p: &PresetIdsTarget) -> Result<String> {
    use serde_json::{Value, json};
    let pr = &p.preset;
    let nozzles = pr.nozzles.len();
    let [bw, bd] = p.plate;
    let mut o = serde_json::Map::new();
    let mut put = |k: &str, v: Value| {
        o.insert(k.to_string(), v);
    };
    put("version", json!("02.00.00.00"));
    put("from", json!("project"));
    put("name", json!("project_settings"));
    put("printer_technology", json!("FFF"));
    put("printer_model", json!(pr.model));
    put("printer_settings_id", json!(pr.printer_id));
    put("print_settings_id", json!(pr.process_id));
    put("filament_settings_id", json!(pr.filaments));
    put("nozzle_diameter", json!(pr.nozzles));
    put("extruder_type", json!(vec!["Direct Drive"; nozzles]));
    put("nozzle_volume_type", json!(vec!["Standard"; nozzles]));
    if let Some(bt) = &pr.bed_type {
        put("curr_bed_type", json!(bt));
    }
    put(
        "printable_area",
        json!([
            "0x0",
            format!("{bw:.0}x0"),
            format!("{bw:.0}x{bd:.0}"),
            format!("0x{bd:.0}")
        ]),
    );
    put("printable_height", json!(format!("{:.0}", p.height)));
    put("bed_exclude_area", json!([]));
    let mut s =
        serde_json::to_string_pretty(&Value::Object(o)).context("serializing the config")?;
    s.push('\n');
    Ok(s)
}

/// Bambu Studio's plate limit (`PartPlate.hpp:36` `MAX_PLATE_COUNT`): past it `create_plate` fails and
/// the project loader indexes plate -1.
pub const MAX_PLATES: usize = 36;

/// A pure-translation 3mf transform: 12 values, column-major 4×3, translation is the last three.
fn translate_xf(x: f64, y: f64, z: f64) -> String {
    format!("1 0 0 0 1 0 0 0 1 {x} {y} {z}")
}

/// Create a `.3mf` file, making any missing parent directories first (W.3.31). A save must not fail just
/// because the target dir doesn't exist yet — the desktop export fell into exactly this when writing to
/// the scratch `fab-gui` tmp dir that nothing had `mkdir`'d.
fn create_file(path: &Path) -> Result<std::fs::File> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating dir {}", parent.display()))?;
    }
    std::fs::File::create(path).with_context(|| format!("creating 3mf {}", path.display()))
}

/// Write finished `.3mf` bytes to `path` (TH.5): the file only appears once an export has fully
/// succeeded, so a failed pack never leaves an empty `-plates.3mf` for publish to upload.
pub fn write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = create_file(path)?;
    f.write_all(bytes)
        .with_context(|| format!("writing 3mf {}", path.display()))
}

/// Write `plates` as a Bambu multi-plate project `.3mf` at `path` for `target`. Each element is one
/// plate; its pieces sit at their `at` within the plate.
pub fn write_project(path: &Path, plates: &[Vec<Placed>], target: &BambuTarget) -> Result<()> {
    let mut buf = std::io::Cursor::new(Vec::new());
    write_project_to(&mut buf, plates, target)?;
    write_bytes(path, &buf.into_inner())
}

/// The writer-generic twin of [`write_project`] — the browser build streams the project into a
/// `Cursor<Vec<u8>>` and hands the bytes to a download, no filesystem anywhere.
pub fn write_project_to<W: Write + Seek>(
    out: W,
    plates: &[Vec<Placed>],
    target: &BambuTarget,
) -> Result<()> {
    let cols = grid_cols(plates.len());
    let plate_size = target.plate();

    // 3D/3dmodel.model — two-level objects (mesh + wrapper) and one build item per piece. Only the
    // `Application` (gate + version) and `3mfVersion` metadata are load-bearing.
    let mut model = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<model unit=\"millimeter\" xml:lang=\"en-US\" xmlns=\"http://schemas.microsoft.com/3dmanufacturing/core/2015/02\" xmlns:BambuStudio=\"http://schemas.bambulab.com/package/2021\">\n\
 <metadata name=\"Application\">BambuStudio-{}</metadata>\n\
 <metadata name=\"BambuStudio:3mfVersion\">1</metadata>\n\
 <resources>\n",
        target.version()
    );
    let mut items = String::new(); // <build> items
    let mut config_objects = String::new(); // model_settings <object> entries
    let mut plate_blocks = String::new(); // model_settings <plate> entries

    let mut gi = 0usize; // global piece index, 0-based (object ids are 1-based, so 2*gi+1 / +2)
    for (pi, plate) in plates.iter().enumerate() {
        let [ox, oy] = plate_origin(pi, cols, plate_size);
        let mut instances = String::new();
        for placed in plate {
            let (mesh_id, wrap_id) = (2 * gi + 1, 2 * gi + 2);

            // Mesh object.
            model.push_str(&format!(
                "  <object id=\"{mesh_id}\" type=\"model\">\n   <mesh>\n    <vertices>\n"
            ));
            for v in &placed.mesh.verts {
                model.push_str(&format!(
                    "     <vertex x=\"{}\" y=\"{}\" z=\"{}\"/>\n",
                    v[0], v[1], v[2]
                ));
            }
            model.push_str("    </vertices>\n    <triangles>\n");
            for t in &placed.mesh.tris {
                model.push_str(&format!(
                    "     <triangle v1=\"{}\" v2=\"{}\" v3=\"{}\"/>\n",
                    t[0], t[1], t[2]
                ));
            }
            model.push_str("    </triangles>\n   </mesh>\n  </object>\n");

            // Wrapper object (identity component); the build item carries the world placement.
            model.push_str(&format!(
                "  <object id=\"{wrap_id}\" type=\"model\">\n   <components>\n    <component objectid=\"{mesh_id}\" transform=\"{}\"/>\n   </components>\n  </object>\n",
                translate_xf(0.0, 0.0, 0.0)
            ));

            // Build item: world placement = plate origin + on-plate offset, seated on the bed.
            let (wx, wy) = (ox + placed.at[0], oy + placed.at[1]);
            items.push_str(&format!(
                "  <item objectid=\"{wrap_id}\" transform=\"{}\" printable=\"1\"/>\n",
                translate_xf(wx, wy, 0.0)
            ));

            // model_settings: the object entry + this plate's binding instance.
            config_objects.push_str(&format!(
                "  <object id=\"{wrap_id}\">\n   <metadata key=\"name\" value=\"piece_{gi}\"/>\n   <metadata key=\"extruder\" value=\"1\"/>\n  </object>\n"
            ));
            instances.push_str(&format!(
                "    <model_instance>\n     <metadata key=\"object_id\" value=\"{wrap_id}\"/>\n     <metadata key=\"instance_id\" value=\"0\"/>\n     <metadata key=\"identify_id\" value=\"{}\"/>\n    </model_instance>\n",
                100 + gi
            ));
            gi += 1;
        }
        plate_blocks.push_str(&format!(
            "  <plate>\n   <metadata key=\"plater_id\" value=\"{}\"/>\n   <metadata key=\"plater_name\" value=\"\"/>\n   <metadata key=\"locked\" value=\"false\"/>\n{instances}  </plate>\n",
            pi + 1
        ));
    }
    model.push_str(" </resources>\n <build>\n");
    model.push_str(&items);
    model.push_str(" </build>\n</model>\n");

    let mut settings = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<config>\n");
    settings.push_str(&config_objects);
    settings.push_str(&plate_blocks);
    settings.push_str("</config>\n");

    // Static OPC entries (verbatim from the spec; the .rels needs only the model relationship).
    const CONTENT_TYPES: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\n\
 <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\n\
 <Default Extension=\"model\" ContentType=\"application/vnd.ms-package.3dmanufacturing-3dmodel+xml\"/>\n\
 <Default Extension=\"png\" ContentType=\"image/png\"/>\n\
 <Default Extension=\"gcode\" ContentType=\"text/x.gcode\"/>\n\
</Types>\n";
    const RELS: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\n\
 <Relationship Target=\"/3D/3dmodel.model\" Id=\"rel-1\" Type=\"http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel\"/>\n\
</Relationships>\n";

    let project_config = target.project_config()?;

    let mut zip = zip::ZipWriter::new(out);
    let opts =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, body) in [
        ("[Content_Types].xml", CONTENT_TYPES),
        ("_rels/.rels", RELS),
        ("3D/3dmodel.model", model.as_str()),
        ("Metadata/model_settings.config", settings.as_str()),
        ("Metadata/project_settings.config", &project_config),
    ] {
        zip.start_file(name, opts)
            .with_context(|| format!("zip entry {name}"))?;
        zip.write_all(body.as_bytes())
            .with_context(|| format!("writing {name}"))?;
    }
    zip.finish().context("finalizing 3mf zip")?;
    Ok(())
}

// --- orchestration: orient → seat → pack → place → write ----------------------------------------

/// A piece to lay out for print: its mesh in MODEL space (as it sits in the assembled part) and the
/// build-up direction it prints along (unit, model space — `auto_orient::best_up`). `export_plates`
/// rotates it so the build-up is +Z, seats it on the bed, packs it, and writes the project.
pub struct PieceToPlace {
    pub mesh: Mesh,
    pub up: [f64; 3],
}

/// What an export produced — for a status read-out.
#[derive(Debug)]
pub struct ExportSummary {
    pub plates: usize,
    pub pieces: usize,
    pub fill: f64,
}

/// Lay out `pieces` for `target` and write the project to `path`: orient each to its build-up (+Z),
/// seat it on the bed (min z = 0), PACK the footprints onto the fewest plates within the target's
/// packing area for the configured `bed` (`gap` mm between pieces), place them on the target's plate
/// grid, and emit the `.3mf`. The file is written only once all of that succeeded. Mesh-based end to
/// end — no `Solid`, so it runs happily on a worker thread. Errors if a piece can't fit.
pub fn export_plates(
    path: &Path,
    pieces: Vec<PieceToPlace>,
    target: &BambuTarget,
    bed: [f64; 2],
    gap: f64,
) -> Result<ExportSummary> {
    let mut buf = std::io::Cursor::new(Vec::new());
    let sum = export_plates_to(&mut buf, pieces, target, bed, gap)?;
    write_bytes(path, &buf.into_inner())?;
    Ok(sum)
}

/// The writer-generic twin of [`export_plates`] — same layout/pack/emit, any `Write + Seek` sink.
pub fn export_plates_to<W: Write + Seek>(
    out: W,
    pieces: Vec<PieceToPlace>,
    target: &BambuTarget,
    bed: [f64; 2],
    gap: f64,
) -> Result<ExportSummary> {
    ensure!(!pieces.is_empty(), "no pieces to export");
    let layout = target.layout(bed);

    // Orient (build-up → +Z) + seat (footprint min-corner to the origin); collect footprints.
    let mut oriented: Vec<Mesh> = Vec::with_capacity(pieces.len());
    let mut foots: Vec<Footprint> = Vec::with_capacity(pieces.len());
    for p in &pieces {
        let r = rot_up_to_z(p.up);
        let mut verts: Vec<[f64; 3]> = p.mesh.verts.iter().map(|&v| matvec(r, v)).collect();
        let (min, max) = bbox(&verts).context("piece has no vertices")?;
        for v in &mut verts {
            for k in 0..3 {
                v[k] -= min[k];
            }
        }
        oriented.push(Mesh {
            verts,
            tris: p.mesh.tris.clone(),
        });
        foots.push(Footprint {
            w: max[0] - min[0],
            h: max[1] - min[1],
        });
    }

    let placements = pack::pack(&foots, layout.pack_size(), gap)?;
    let plate_n = pack::plate_count(&placements);
    ensure!(
        plate_n <= MAX_PLATES,
        "{plate_n} plates, but a Bambu project holds at most {MAX_PLATES}: cut fewer pieces or export in batches"
    );
    let fill = pack::fill_ratio(&foots, &placements, layout.pack_size());

    let mut plates: Vec<Vec<Placed>> = (0..plate_n).map(|_| Vec::new()).collect();
    for (i, mut mesh) in oriented.into_iter().enumerate() {
        let pl = placements[i];
        if pl.rotated {
            // 90° CCW about Z: (x, y) → (-y, x); then re-seat the min-corner to the origin so the
            // footprint matches the packer's landscape-normalized dims.
            for v in &mut mesh.verts {
                let (x, y) = (v[0], v[1]);
                v[0] = -y;
                v[1] = x;
            }
            let (min, _) = bbox(&mesh.verts).context("piece has no vertices")?;
            for v in &mut mesh.verts {
                v[0] -= min[0];
                v[1] -= min[1];
            }
        }
        plates[pl.plate].push(Placed {
            mesh,
            at: [layout.pack.min[0] + pl.x, layout.pack.min[1] + pl.y],
        });
    }

    write_project_to(out, &plates, target)?;
    Ok(ExportSummary {
        plates: plate_n,
        pieces: pieces.len(),
        fill,
    })
}

/// The plate-count / fill SUMMARY of packing `pieces` into `layout`, WITHOUT laying out the meshes or
/// writing a 3mf — the cheap reactive twin of [`export_plates`] for the GUI's co-pack preview (U.3.5).
/// Same orient→footprint→bin-pack as the real export, so its `plates`/`fill` match what an export
/// would produce; it just skips the mesh transform + serialization.
pub fn pack_summary(
    pieces: &[PieceToPlace],
    layout: &PlateLayout,
    gap: f64,
) -> Result<ExportSummary> {
    ensure!(!pieces.is_empty(), "no pieces to pack");
    let mut foots: Vec<Footprint> = Vec::with_capacity(pieces.len());
    for p in pieces {
        let r = rot_up_to_z(p.up);
        let verts: Vec<[f64; 3]> = p.mesh.verts.iter().map(|&v| matvec(r, v)).collect();
        let (min, max) = bbox(&verts).context("piece has no vertices")?;
        foots.push(Footprint {
            w: max[0] - min[0],
            h: max[1] - min[1],
        });
    }
    let placements = pack::pack(&foots, layout.pack_size(), gap)?;
    Ok(ExportSummary {
        plates: pack::plate_count(&placements),
        pieces: pieces.len(),
        fill: pack::fill_ratio(&foots, &placements, layout.pack_size()),
    })
}

/// Axis-aligned bounding box of a vertex set (`None` if empty).
fn bbox(verts: &[[f64; 3]]) -> Option<([f64; 3], [f64; 3])> {
    if verts.is_empty() {
        return None;
    }
    let mut min = [f64::INFINITY; 3];
    let mut max = [f64::NEG_INFINITY; 3];
    for v in verts {
        for k in 0..3 {
            min[k] = min[k].min(v[k]);
            max[k] = max[k].max(v[k]);
        }
    }
    Some((min, max))
}

/// 3×3 (row-major) times a column vector.
fn matvec(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
}

/// 3×3 (row-major) product.
fn matmul(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| a[i][k] * b[k][j]).sum()))
}

/// Rotation (row-major 3×3) taking unit `up` to +Z, via Rodrigues — the minimal rotation, so the
/// piece's spin about the build-up axis is arbitrary (fine, it prints the same either way). Handles
/// the already-aligned and antipodal (`up ≈ -Z`) cases.
fn rot_up_to_z(up: [f64; 3]) -> [[f64; 3]; 3] {
    const I: [[f64; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    // bambu keeps its 3×3-matrix math in raw [f64;3] (export leaf); borrow Vec3 just for the vector ops.
    let u = Vec3::from_array(up).normalize_or_self().to_array();
    let c = u[2]; // u · +Z
    if c > 1.0 - 1e-9 {
        return I;
    }
    if c < -1.0 + 1e-9 {
        return [[1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, -1.0]]; // 180° about X
    }
    let v = Vec3::from_array(u)
        .cross(Vec3::new(0.0, 0.0, 1.0))
        .to_array(); // rotation axis × sin
    let vx = [[0.0, -v[2], v[1]], [v[2], 0.0, -v[0]], [-v[1], v[0], 0.0]];
    let k = 1.0 / (1.0 + c);
    let vx2 = matmul(vx, vx);
    std::array::from_fn(|i| std::array::from_fn(|j| I[i][j] + vx[i][j] + vx2[i][j] * k))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::Read;

    fn h2c() -> BambuTarget {
        BambuTarget::Template(crate::bambu_template::by_profile("H2C-0.4").unwrap())
    }

    fn h2d() -> BambuTarget {
        BambuTarget::Template(crate::bambu_template::by_profile("H2D-0.4").unwrap())
    }

    /// A preset-ids printer (a Bambu printer without a vendored template), on the H2D's real names
    /// and geometry: 350 plate, the 25..325 reach both nozzles share, 325 tall.
    fn preset_ids() -> BambuTarget {
        BambuTarget::PresetIds(PresetIdsTarget {
            preset: BambuPreset {
                model: "Bambu Lab H2D".into(),
                printer_id: "Bambu Lab H2D 0.4 nozzle".into(),
                process_id: "0.20mm Standard @BBL H2D".into(),
                filaments: vec!["Bambu PLA Basic @BBL H2D".into()],
                nozzles: vec!["0.4".into(), "0.4".into()],
                bed_type: Some("Supertack Plate".into()),
            },
            plate: [350.0, 320.0],
            reach: Rect {
                min: [25.0, 0.0],
                max: [325.0, 320.0],
            },
            height: 325.0,
        })
    }

    /// An axis-aligned box mesh, min corner at the origin.
    fn block(w: f64, d: f64, h: f64) -> Mesh {
        let verts = vec![
            [0.0, 0.0, 0.0],
            [w, 0.0, 0.0],
            [w, d, 0.0],
            [0.0, d, 0.0],
            [0.0, 0.0, h],
            [w, 0.0, h],
            [w, d, h],
            [0.0, d, h],
        ];
        let tris = vec![
            [0, 2, 1],
            [0, 3, 2],
            [4, 5, 6],
            [4, 6, 7],
            [0, 1, 5],
            [0, 5, 4],
            [1, 2, 6],
            [1, 6, 5],
            [2, 3, 7],
            [2, 7, 6],
            [3, 0, 4],
            [3, 4, 7],
        ];
        Mesh { verts, tris }
    }

    fn unit_cube() -> Mesh {
        block(1.0, 1.0, 1.0)
    }

    fn flat(meshes: Vec<Mesh>) -> Vec<PieceToPlace> {
        meshes
            .into_iter()
            .map(|mesh| PieceToPlace {
                mesh,
                up: [0.0, 0.0, 1.0],
            })
            .collect()
    }

    fn entry(bytes: &[u8], name: &str) -> String {
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let mut s = String::new();
        zip.by_name(name).unwrap().read_to_string(&mut s).unwrap();
        s
    }

    fn export(
        pieces: Vec<PieceToPlace>,
        target: &BambuTarget,
        bed: [f64; 2],
    ) -> (ExportSummary, Vec<u8>) {
        let mut buf = std::io::Cursor::new(Vec::new());
        let sum = export_plates_to(&mut buf, pieces, target, bed, 5.0).unwrap();
        (sum, buf.into_inner())
    }

    #[test]
    fn writes_a_valid_two_plate_project() {
        let plates = vec![
            vec![Placed {
                mesh: unit_cube(),
                at: [30.0, 10.0],
            }],
            vec![Placed {
                mesh: unit_cube(),
                at: [40.0, 20.0],
            }],
        ];
        let mut buf = std::io::Cursor::new(Vec::new());
        write_project_to(&mut buf, &plates, &h2c()).unwrap();
        let bytes = buf.into_inner();

        let zip = zip::ZipArchive::new(std::io::Cursor::new(&bytes)).unwrap();
        let names: Vec<String> = zip.file_names().map(|n| n.unwrap().into_owned()).collect();
        for want in [
            "[Content_Types].xml",
            "_rels/.rels",
            "3D/3dmodel.model",
            "Metadata/model_settings.config",
            "Metadata/project_settings.config",
        ] {
            assert!(
                names.iter().any(|n| n == want),
                "missing {want}; have {names:?}"
            );
        }
        let model = entry(&bytes, "3D/3dmodel.model");
        // The recognition gate, stamped with the template's own version (no old-file rewrites).
        assert!(
            model.contains("<metadata name=\"Application\">BambuStudio-02.08.02.61</metadata>")
        );
        assert_eq!(model.matches("<item ").count(), 2);
        let settings = entry(&bytes, "Metadata/model_settings.config");
        assert_eq!(settings.matches("<plate>").count(), 2);
        assert_eq!(settings.matches("<model_instance>").count(), 2);
        // The config IS the template, byte for byte.
        let template = crate::bambu_template::by_profile("H2C-0.4").unwrap();
        assert_eq!(
            entry(&bytes, "Metadata/project_settings.config"),
            template.bytes
        );
    }

    /// Bambu 2.8.2's project-config gate, mirrored (`Plater.cpp:303` `is_bbl_vendor_config`, `:320`
    /// `check_project_config`). Bambu needs EITHER half; every config fab writes must pass BOTH, and
    /// size the arrays Bambu reads per nozzle or per filament without a bounds check.
    fn assert_bambu_accepts(cfg: &str, who: &str) {
        let v: serde_json::Value = serde_json::from_str(cfg).unwrap();
        let o = v.as_object().unwrap();
        let len = |k: &str| o.get(k).and_then(|x| x.as_array()).map(Vec::len);
        // BBL.json's machine_model_list carries every "Bambu Lab ..." model fab targets.
        let model = o
            .get("printer_model")
            .and_then(|m| m.as_str())
            .unwrap_or("");
        assert!(
            model.starts_with("Bambu Lab "),
            "{who}: printer_model {model:?}"
        );
        let nozzles = len("nozzle_diameter").unwrap_or(0);
        assert!(nozzles >= 1, "{who}: no nozzle_diameter");
        for k in ["extruder_type", "nozzle_volume_type"] {
            assert_eq!(len(k), Some(nozzles), "{who}: {k} vs {nozzles} nozzles");
        }
        let filaments = len("filament_settings_id").unwrap_or(0);
        assert!(filaments >= 1, "{who}: no filament_settings_id");
        if let Some(n) = len("filament_colour") {
            assert_eq!(n, filaments, "{who}: filament_colour");
        }
        // Bambu's loader keeps only string leaves; a number is skipped with a log line.
        for (k, v) in o {
            let ok = match v {
                serde_json::Value::String(_) => true,
                serde_json::Value::Array(a) => a.iter().all(serde_json::Value::is_string),
                _ => false,
            };
            assert!(ok, "{who}: {k} = {v} isn't a string or a string array");
        }
        // What Bambu's CLI dereferences raw (BambuStudio.cpp:1965-1969, :2051).
        for k in [
            "printer_settings_id",
            "print_settings_id",
            "printable_height",
            "printable_area",
        ] {
            assert!(o.contains_key(k), "{who}: missing {k}");
        }
    }

    #[test]
    fn every_config_fab_writes_passes_bambus_gate() {
        for (who, t) in [
            ("H2C template", h2c()),
            ("H2D template", h2d()),
            ("preset ids", preset_ids()),
        ] {
            assert_bambu_accepts(&t.project_config().unwrap(), who);
        }
        // The preset-ids config names the H2D's presets and keeps the 2.0.0.0 stamp it always had.
        let (_, bytes) = export(flat(vec![unit_cube()]), &preset_ids(), [300.0, 320.0]);
        let cfg = entry(&bytes, "Metadata/project_settings.config");
        assert!(
            cfg.contains("\"printer_settings_id\": \"Bambu Lab H2D 0.4 nozzle\""),
            "{cfg}"
        );
        assert!(cfg.contains("\"350x320\""), "the H2D's real plate: {cfg}");
        assert!(
            !cfg.contains("filament_colour"),
            "filament_colour makes Bambu's CLI segfault: {cfg}"
        );
        assert!(entry(&bytes, "3D/3dmodel.model").contains("BambuStudio-02.00.00.00"));
    }

    #[test]
    fn rot_up_to_z_maps_the_build_up_to_plus_z() {
        for up in [
            [0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, -1.0],
            [1.0, 1.0, 1.0],
        ] {
            let z = matvec(
                rot_up_to_z(up),
                Vec3::from_array(up).normalize_or_self().to_array(),
            );
            assert!(
                (z[0]).abs() < 1e-9 && (z[1]).abs() < 1e-9 && (z[2] - 1.0).abs() < 1e-9,
                "up {up:?} → {z:?}"
            );
        }
    }

    #[test]
    fn export_plates_orients_and_writes() {
        let tmp = std::env::temp_dir().join(format!("bambu_export_{}.3mf", std::process::id()));
        // Two cubes, different build-ups — both small, so they share one plate.
        let pieces = vec![
            PieceToPlace {
                mesh: unit_cube(),
                up: [0.0, 0.0, 1.0],
            },
            PieceToPlace {
                mesh: unit_cube(),
                up: [1.0, 0.0, 0.0],
            },
        ];
        let sum = export_plates(&tmp, pieces, &h2c(), [300.0, 320.0], 3.0).unwrap();
        assert_eq!(sum.pieces, 2);
        assert_eq!(sum.plates, 1, "two 1mm cubes fit one plate");
        assert!(sum.fill > 0.0);
        let bytes = std::fs::read(&tmp).unwrap();
        assert_eq!(
            entry(&bytes, "3D/3dmodel.model").matches("<item ").count(),
            2
        );
        assert_eq!(
            entry(&bytes, "Metadata/model_settings.config")
                .matches("<plate>")
                .count(),
            1
        );
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn export_creates_missing_parent_dirs() {
        // W.3.31: writing into a dir that doesn't exist yet must succeed (create_dir_all), not fail the
        // save — the desktop export hit this writing to an un-mkdir'd scratch dir.
        let base = std::env::temp_dir().join(format!("bambu_missing_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base); // ensure it does NOT exist
        let out = base.join("nested/deeper/plates.3mf");
        assert!(!out.parent().unwrap().exists());
        export_plates(&out, flat(vec![unit_cube()]), &h2c(), [300.0, 320.0], 3.0).unwrap();
        assert!(
            out.exists(),
            "the export created the missing dirs and wrote the file"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// TH.5: a failed export writes NOTHING — no new file, and an earlier one left byte for byte.
    #[test]
    fn a_failed_export_writes_nothing() {
        let base = std::env::temp_dir().join(format!("bambu_failed_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let out = base.join("part-plates.3mf");
        let too_big = || flat(vec![block(400.0, 400.0, 10.0)]);
        let e = export_plates(&out, too_big(), &h2c(), [300.0, 320.0], 3.0).unwrap_err();
        assert!(
            format!("{e:#}").contains("doesn't fit the 300×320"),
            "{e:#}"
        );
        assert!(!out.exists(), "a failed pack left a file behind");

        export_plates(&out, flat(vec![unit_cube()]), &h2c(), [300.0, 320.0], 3.0).unwrap();
        let before = std::fs::read(&out).unwrap();
        assert!(export_plates(&out, too_big(), &h2c(), [300.0, 320.0], 3.0).is_err());
        assert_eq!(
            std::fs::read(&out).unwrap(),
            before,
            "a failed re-export touched the old file"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn pack_summary_matches_export_without_writing() {
        let pieces = || {
            vec![
                PieceToPlace {
                    mesh: block(200.0, 200.0, 5.0),
                    up: [0.0, 0.0, 1.0],
                },
                PieceToPlace {
                    mesh: block(200.0, 200.0, 5.0),
                    up: [0.0, 0.0, 1.0],
                },
            ]
        };
        let target = h2c();
        let sum = pack_summary(&pieces(), &target.layout([300.0, 320.0]), 3.0).unwrap();
        let (exported, _) = export(pieces(), &target, [300.0, 320.0]);
        assert_eq!(
            (sum.pieces, sum.plates),
            (2, 2),
            "two 200mm slabs can't share a 300 reach"
        );
        assert_eq!((sum.plates, sum.fill), (exported.plates, exported.fill));
        assert!(pack_summary(&[], &target.layout([300.0, 320.0]), 3.0).is_err());
    }

    /// What Bambu sees in a written project: each object's world XY footprint (mesh bbox + build
    /// item translation) and the plate `model_settings.config` declares it on.
    fn footprints(bytes: &[u8]) -> Vec<(Rect, usize)> {
        let model = entry(bytes, "3D/3dmodel.model");
        let mut bounds: HashMap<usize, Rect> = HashMap::new();
        let mut cur = 0usize;
        let attr = |l: &str, a: &str| -> f64 {
            l.split(&format!("{a}=\""))
                .nth(1)
                .and_then(|r| r.split('"').next())
                .unwrap()
                .parse()
                .unwrap()
        };
        let mut items: Vec<(usize, [f64; 2])> = Vec::new();
        for l in model.lines() {
            if l.contains("<object id=\"") {
                cur = attr(l, "id") as usize;
            } else if l.contains("<vertex ") {
                let (x, y) = (attr(l, "x"), attr(l, "y"));
                let r = bounds.entry(cur).or_insert(Rect {
                    min: [x, y],
                    max: [x, y],
                });
                r.min = [r.min[0].min(x), r.min[1].min(y)];
                r.max = [r.max[0].max(x), r.max[1].max(y)];
            } else if l.contains("<item ") {
                let xf: Vec<f64> = l
                    .split("transform=\"")
                    .nth(1)
                    .and_then(|r| r.split('"').next())
                    .unwrap()
                    .split_whitespace()
                    .map(|v| v.parse().unwrap())
                    .collect();
                items.push((attr(l, "objectid") as usize, [xf[9], xf[10]]));
            }
        }
        let settings = entry(bytes, "Metadata/model_settings.config");
        let mut declared: HashMap<usize, usize> = HashMap::new();
        for (p, block) in settings.split("<plate>").skip(1).enumerate() {
            for part in block.split("key=\"object_id\" value=\"").skip(1) {
                declared.insert(part.split('"').next().unwrap().parse().unwrap(), p);
            }
        }
        items
            .into_iter()
            .map(|(wrap, [tx, ty])| {
                let m = bounds[&(wrap - 1)]; // the wrapper's mesh object is id - 1, identity component
                let r = Rect {
                    min: [m.min[0] + tx, m.min[1] + ty],
                    max: [m.max[0] + tx, m.max[1] + ty],
                };
                (r, declared[&wrap])
            })
            .collect()
    }

    /// TH.3, the placement check Bambu's CLI can't do: bin every written piece the way the GUI does
    /// (`PartPlate.cpp:5878-5940`: the FIRST plate cell its bounding box intersects, cells on a 1.2×
    /// stride of the printer's printable area) and require that to be the plate it was packed onto,
    /// with the piece inside the area every nozzle reaches.
    fn assert_bambu_bins_as_packed(bytes: &[u8], target: &BambuTarget, bed: [f64; 2]) {
        let fp = footprints(bytes);
        let n = fp.iter().map(|(_, p)| p + 1).max().unwrap();
        let cols = grid_cols(n);
        let layout = target.layout(bed);
        let plate = target.plate();
        for (r, declared) in &fp {
            let binned = (0..n).find(|&p| {
                let [ox, oy] = plate_origin(p, cols, plate);
                Rect {
                    min: [ox, oy],
                    max: [ox + plate[0], oy + plate[1]],
                }
                .intersect(r)
                .is_some()
            });
            assert_eq!(
                binned,
                Some(*declared),
                "piece {r:?} bins to the wrong plate"
            );
            let [px, py] = layout.pack_origin(*declared, cols);
            let [pw, pd] = layout.pack_size();
            let eps = 1e-6;
            assert!(
                r.min[0] >= px - eps
                    && r.min[1] >= py - eps
                    && r.max[0] <= px + pw + eps
                    && r.max[1] <= py + pd + eps,
                "piece {r:?} leaves plate {declared}'s packing area at ({px}, {py}) + {pw}×{pd}"
            );
        }
    }

    #[test]
    fn pieces_bin_to_their_packed_plates_on_bambus_grid() {
        let target = h2c();
        let bed = [300.0, 320.0];
        // 1 plate.
        let (sum, bytes) = export(flat(vec![block(100.0, 80.0, 5.0)]), &target, bed);
        assert_eq!(sum.plates, 1);
        assert_bambu_bins_as_packed(&bytes, &target, bed);
        // 3 plates, the third shared by two pieces (FFDH: the 280×290 slabs fill a plate each).
        let three = flat(vec![
            block(280.0, 290.0, 5.0),
            block(280.0, 290.0, 5.0),
            block(120.0, 100.0, 5.0),
            block(120.0, 100.0, 5.0),
        ]);
        let (sum, bytes) = export(three, &target, bed);
        assert_eq!(sum.plates, 3);
        let shared = footprints(&bytes).iter().filter(|(_, p)| *p == 2).count();
        assert_eq!(shared, 2, "two pieces share plate 3");
        assert_bambu_bins_as_packed(&bytes, &target, bed);
        // 8 plates: 3 columns, rows running into -Y.
        let eight = flat((0..8).map(|_| block(280.0, 290.0, 5.0)).collect());
        let (sum, bytes) = export(eight, &target, bed);
        assert_eq!((sum.plates, grid_cols(8)), (8, 3));
        assert!(
            footprints(&bytes).iter().any(|(r, _)| r.max[1] < -384.0),
            "a third row"
        );
        assert_bambu_bins_as_packed(&bytes, &target, bed);
        // The H2D template strides on its 350 plate, 3 columns.
        let (_, bytes) = export(
            flat((0..8).map(|_| block(280.0, 290.0, 5.0)).collect()),
            &h2d(),
            bed,
        );
        assert_bambu_bins_as_packed(&bytes, &h2d(), bed);
        // The preset-ids path tiles on ITS plate (350 here) the same way, across 3 columns.
        let target = preset_ids();
        let (_, bytes) = export(
            flat((0..8).map(|_| block(280.0, 290.0, 5.0)).collect()),
            &target,
            [300.0, 320.0],
        );
        assert_bambu_bins_as_packed(&bytes, &target, [300.0, 320.0]);
    }

    /// Bambu holds 36 plates; a 37th is an error up front, not a project Bambu misindexes.
    #[test]
    fn more_plates_than_bambu_holds_is_an_error() {
        let pieces = |n: usize| flat((0..n).map(|_| block(280.0, 290.0, 5.0)).collect());
        let (sum, _) = export(pieces(MAX_PLATES), &h2c(), [300.0, 320.0]);
        assert_eq!(sum.plates, MAX_PLATES);
        let mut buf = std::io::Cursor::new(Vec::new());
        let e = export_plates_to(
            &mut buf,
            pieces(MAX_PLATES + 1),
            &h2c(),
            [300.0, 320.0],
            5.0,
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains("at most 36"), "{e:#}");
    }

    #[test]
    fn a_configured_bed_narrows_the_reach_and_never_widens_it() {
        let target = h2c();
        // Wider than the shared reach: still x 25..325.
        let wide = target.layout([330.0, 320.0]);
        assert_eq!(
            wide.pack,
            Rect {
                min: [25.0, 0.0],
                max: [325.0, 320.0]
            }
        );
        // Smaller: a 256 square inside the reach, anchored at its corner.
        let small = target.layout([256.0, 256.0]);
        assert_eq!(
            small.pack,
            Rect {
                min: [25.0, 0.0],
                max: [281.0, 256.0]
            }
        );
        for bed in [[330.0, 320.0], [256.0, 256.0]] {
            let pieces = flat((0..5).map(|_| block(150.0, 120.0, 5.0)).collect());
            let (_, bytes) = export(pieces, &target, bed);
            assert_bambu_bins_as_packed(&bytes, &target, bed);
        }
    }
}
