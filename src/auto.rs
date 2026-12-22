//! The auto pipeline (Phase 14): a model too big to print → the cut stack + onion connectors that
//! make it printable. Chains [`crate::auto_slice`] (fit the bed) with per-cut cross-section
//! auto-placement (onions on the join faces), applying the corner-clearance + axial-cap rules that
//! keep joints off cut intersections and out of thin slabs. Shared by the GUI (auto-on-open + the
//! Auto button) and the CLI (`fab make`) so both seed IDENTICAL plans — the constants + placement
//! rules live here, not mirrored per front-end.

#[cfg(all(feature = "kernel", feature = "native"))]
use std::path::Path;

#[cfg(feature = "kernel")]
use anyhow::Result;

#[cfg(feature = "kernel")]
use crate::cross_section;
use crate::manifest::Connector;
#[cfg(feature = "kernel")]
use crate::num::Num;
#[cfg(feature = "kernel")]
use fab_lang::{Dims, Vec3};

/// Smallest onion worth placing (mm) — below this the slab/wall is too thin for a useful joint.
pub const MIN_ONION: f64 = 2.0;
/// Material left between the onion equator and the nearest edge / slab face.
pub const ONION_WALL: f64 = 1.2;
/// Largest onion the auto-sizer grows to in open material.
pub const ONION_MAX_D: f64 = 16.0;
/// Max gap between alignment onions (mm) — the placement guarantees every stretch of a join face is
/// within this of an onion, so no long span is left unpinned to sag. Tighter → more onions along a
/// long joint; this is the alignment interval, not a fill pitch.
pub const ONION_SPACING: f64 = 80.0;
/// Teardrop tip reach = 1/sin(20°): bounds the WORST-case cap the slicer emits (`CAP_ANG_MIN`), so
/// the onion fits at any print orientation decided later.
pub const ONION_TIP: f64 = 2.9238;

/// An auto-generated plan: the cut stack (axis letter + position, in order) and the onion connectors
/// seeded on the cut faces (each connector's `cut` indexes into `cuts`). Empty when the model fits.
pub struct AutoPlan {
    pub cuts: Vec<(char, f64)>,
    pub connectors: Vec<Connector>,
}

/// Onion cap direction (+build = +Z) in a cut's 2D cross-section coords, or `None` for a Z cut (cap
/// points out of the section plane — bounded axially, not in-section). Pub + ungated: the web
/// editor sizes manual onions with the same rule auto-place uses, kernel or not.
pub fn cap_dir(axis: usize) -> Option<[f64; 2]> {
    match axis {
        0 | 1 => Some([0.0, 1.0]), // X / Y cut: +Z is the section's 2nd coord
        _ => None,                 // Z cut
    }
}

#[cfg(feature = "kernel")]
fn axis_char(axis: usize) -> char {
    match axis {
        0 => 'x',
        1 => 'y',
        _ => 'z',
    }
}

/// Room bordering cut `i` along its axis on each side `(below, above)`: distance to the nearest
/// same-axis neighbour, or the model bound.
#[cfg(feature = "kernel")]
fn axial_room(cuts: &[(usize, f64)], i: usize, min: Vec3, max: Vec3) -> (f64, f64) {
    let (ai, at) = cuts[i];
    let (mut below, mut above) = (min[ai], max[ai]);
    for (j, &(aj, aj_at)) in cuts.iter().enumerate() {
        if j == i || aj != ai {
            continue;
        }
        if aj_at <= at && aj_at > below {
            below = aj_at;
        }
        if aj_at >= at && aj_at < above {
            above = aj_at;
        }
    }
    (at - below, above - at)
}

/// Onion-diameter cap from the slab thickness either side of cut `i`: the onion is a sphere reaching
/// d/2 into each piece, except the +Z cap of a Z cut, which reaches the teardrop tip (`ONION_TIP`·r)
/// into the upper slab.
#[cfg(feature = "kernel")]
fn axial_cap(cuts: &[(usize, f64)], i: usize, min: Vec3, max: Vec3) -> f64 {
    let (below, above) = axial_room(cuts, i, min, max);
    let below_d = 2.0 * (below - ONION_WALL);
    let above_d = if cuts[i].0 == 2 {
        2.0 * (above - ONION_WALL) / ONION_TIP
    } else {
        2.0 * (above - ONION_WALL)
    };
    below_d.min(above_d).max(0.0)
}

/// Auto-plan a print for a model too big for the bed: [`crate::auto_slice`] the bbox, then seed
/// onions on each cut's cross-section (auto-placed, corner-cleared against perpendicular cuts,
/// axial-capped by slab thickness). Cross-sections are IN-PROCESS ([`crate::kernel::Solid::cross_section`]),
/// no OpenSCAD spawn. `base` is the whole-model solid; `min`/`max` its bbox; `bed` the printer build
/// volume `[x, y, z]`. A model that already fits → an empty plan.
#[cfg(feature = "kernel")]
pub fn plan(base: &crate::kernel::Solid, min: Vec3, max: Vec3, bed: Dims) -> Result<AutoPlan> {
    let cuts: Vec<(usize, f64)> = crate::auto_slice::auto_slice(min, max, bed)
        .into_iter()
        .map(|c| (c.axis, c.at))
        .collect();

    let mut connectors = Vec::new();
    for (i, &(ai, at)) in cuts.iter().enumerate() {
        let loops = base.cross_section(ai, at); // in-process, no OpenSCAD spawn (17.2)
        let placements = cross_section::auto_place(
            &loops,
            ONION_WALL,
            ONION_MAX_D,
            ONION_SPACING,
            MIN_ONION,
            cap_dir(ai),
            ONION_TIP,
        );
        let cap = axial_cap(&cuts, i, min, max);

        // Perpendicular enabled cuts as lines in THIS section's 2D coords — drop onions whose
        // footprint would straddle the intersection (the messy jigsaw corner).
        let others: Vec<usize> = (0..3).filter(|&a| a != ai).collect();
        let perp: Vec<(usize, f64)> = cuts
            .iter()
            .enumerate()
            .filter(|&(j, &(aj, _))| j != i && aj != ai)
            .filter_map(|(_, &(aj, aj_at))| {
                if aj == others[0] {
                    Some((0, aj_at))
                } else if aj == others[1] {
                    Some((1, aj_at))
                } else {
                    None
                }
            })
            .collect();

        for (p, d) in placements {
            let clearance = d / 2.0 + ONION_WALL;
            if perp.iter().any(|&(c, pat)| (p[c] - pat).abs() < clearance) {
                continue;
            }
            let size = d.min(cap);
            if size >= MIN_ONION {
                connectors.push(Connector {
                    cut: i,
                    kind: "onion".to_string(),
                    screw: None,
                    pos: [Num::Float(p[0]), Num::Float(p[1])],
                    through: None,
                    size: Some(size),
                });
            }
        }
    }

    let cuts = cuts
        .into_iter()
        .map(|(ai, at)| (axis_char(ai), at))
        .collect();
    Ok(AutoPlan { cuts, connectors })
}

/// Make a printable Bambu multi-plate project from a model in ONE shot (14.3) — the headless twin of
/// the GUI's auto-open. Renders the base (front-door), auto-slices it to fit `bed`, auto-places
/// onions ([`plan`]), orients each piece least-support ([`crate::auto_orient::best_up`]), packs onto
/// the fewest plates, and writes the project to `out_3mf`. Reuses the EXACT lib code the GUI drives,
/// so CLI and GUI produce the same result. Returns the export summary (plates, pieces, fill).
#[cfg(all(feature = "kernel", feature = "native"))]
pub fn make(
    source: &Path,
    root: Option<&str>,
    bed: Dims,
    target: &crate::bambu::BambuTarget,
    out_3mf: &Path,
    gap: f64,
) -> Result<crate::bambu::ExportSummary> {
    // Front-door: render the base model to a Solid through fab's OWN kernel (W.3.30) — the SAME
    // eval->build core the GUI + web run, so all three front-ends share one render path. No OpenSCAD.
    let base = crate::geomsvc::render_source_to_solid(
        &crate::geomsg::Source::Path(source.to_string_lossy().into_owned()),
        root,
    )?;
    // Into memory first, onto disk only on success (TH.5): a failed pack must not leave an empty
    // `-plates.3mf` beside the model for publish to upload.
    let mut buf = std::io::Cursor::new(Vec::new());
    let sum = make_solid(base, bed, target, &mut buf, gap)?;
    crate::bambu::write_bytes(out_3mf, &buf.into_inner())?;
    Ok(sum)
}

/// The kernel-only core of [`make`]: everything after the front-door render — rotate-to-fit,
/// auto-plan, per-piece orientation, pack, Bambu emit — from a `Solid` straight into any
/// `Write + Seek` sink. The browser build's whole export IS this call (bytes in, 3mf out,
/// no filesystem); native `make` wraps it with the OpenSCAD render + a `File`.
#[cfg(feature = "kernel")]
pub fn make_solid<W: std::io::Write + std::io::Seek>(
    base: crate::kernel::Solid,
    bed: Dims,
    target: &crate::bambu::BambuTarget,
    out: W,
    gap: f64,
) -> Result<crate::bambu::ExportSummary> {
    use anyhow::Context;

    base.bbox().context("model has no geometry")?;

    // Rotate-to-fit: spin the model to the fewest bed pieces before cutting — a part lying diagonally
    // fits in fewer. The pieces come out in the rotated frame and re-orient per-piece for printing, so
    // the assembled object is identical, just cut less. Identity when no spin helps.
    let fit = crate::auto_slice::best_fit_rotation(&base, bed);
    let base = base.transform(&fit.rot);
    let (min, max) = (fit.min, fit.max);

    // Auto-plan cuts + onions (in-process cross-sections, no per-cut OpenSCAD spawn).
    let planned = plan(&base, min, max, bed)?;
    make_planned(
        base,
        &planned.cuts,
        planned.connectors,
        bed,
        target,
        out,
        gap,
    )
}

/// The pack/export tail of [`make_solid`] with the plan SUPPLIED — the web editor's export runs
/// this so user-edited connectors survive; `make_solid` feeds it the auto-plan. `base` must
/// already be in the plan's frame.
#[cfg(feature = "kernel")]
pub fn make_planned<W: std::io::Write + std::io::Seek>(
    base: crate::kernel::Solid,
    cuts: &[(char, f64)],
    connectors: Vec<Connector>,
    bed: Dims,
    target: &crate::bambu::BambuTarget,
    out: W,
    gap: f64,
) -> Result<crate::bambu::ExportSummary> {
    use crate::bambu::{self, PieceToPlace};
    use crate::manifest::{Cut, PieceOrient, Slicing};
    use anyhow::bail;

    let make_cut = || -> Vec<Cut> {
        cuts.iter()
            .map(|&(ax, at)| Cut {
                axis: ax.to_string(),
                at: Num::Float(at),
            })
            .collect()
    };

    use std::collections::HashMap;

    // Bare slice → least-support orientation per CONNECTED COMPONENT of each slab. A presliced part
    // is one uncut slab of many disjoint sub-solids (BOSL2 `partition`); scoring the whole blob
    // picks one meaningless 45° up (T.2a), so split each slab and orient every component on its own.
    let bare = Slicing {
        printer: None,
        cut: make_cut(),
        connector: vec![],
        orient: vec![],
        parts: vec![],
    };
    let mut ups: HashMap<([usize; 3], usize), [f64; 3]> = HashMap::new();
    for (piece, solid) in crate::slicing::slice_solid(&bare, &base)? {
        for (comp, csolid) in solid.components().into_iter().enumerate() {
            let up = crate::auto_orient::best_up(&csolid.tris(), &[]);
            ups.insert((piece, comp), up.to_array());
        }
    }

    // Carved slice, gated by the per-SLAB orientation (each slab's component 0 — connectors only
    // exist in the cut case, where a slab is a single component, so that IS the piece's own up).
    let orient = ups
        .iter()
        .filter(|((_, comp), _)| *comp == 0)
        .map(|((piece, _), up)| PieceOrient {
            piece: *piece,
            comp: 0,
            up: [Num::Float(up[0]), Num::Float(up[1]), Num::Float(up[2])],
        })
        .collect();
    let spec = Slicing {
        printer: None,
        cut: make_cut(),
        connector: connectors,
        orient,
        parts: vec![],
    };
    let pieces = crate::slicing::slice_solid(&spec, &base)?;
    if pieces.is_empty() {
        bail!("slice produced no pieces");
    }

    // Orient (best_up per component) + co-pack + export.
    let mut to_place: Vec<PieceToPlace> = Vec::new();
    for (piece, solid) in &pieces {
        for (comp, csolid) in solid.components().into_iter().enumerate() {
            let up = ups.get(&(*piece, comp)).copied().unwrap_or([0.0, 0.0, 1.0]);
            let (v, t) = csolid.to_indexed();
            let verts = v.iter().map(|p| p.to_array()).collect();
            let tris = t.iter().map(|f| f.indices()).collect();
            to_place.push(PieceToPlace {
                mesh: bambu::Mesh { verts, tris },
                up,
            });
        }
    }
    // The grid tiles on the target's real plate; `bed` only narrows where on it pieces pack (TH.5).
    bambu::export_plates_to(out, to_place, target, [bed[0], bed[1]], gap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(feature = "kernel")]
    fn cap_direction_and_axis_char() {
        assert_eq!(cap_dir(0), Some([0.0, 1.0]));
        assert_eq!(cap_dir(1), Some([0.0, 1.0]));
        assert_eq!(cap_dir(2), None);
        assert_eq!([axis_char(0), axis_char(1), axis_char(2)], ['x', 'y', 'z']);
    }

    #[test]
    #[cfg(feature = "kernel")]
    fn axial_room_finds_nearest_same_axis_neighbours() {
        // Three X cuts in a model spanning X ∈ [0, 500]. The middle cut's room is bounded by its
        // neighbours; the edge cuts by the model bound.
        let cuts = [(0usize, 100.0), (0, 300.0), (1, 250.0)]; // the Y cut is a different axis
        let (min, max) = (
            Vec3::from_array([0.0; 3]),
            Vec3::from_array([500.0, 500.0, 500.0]),
        );
        assert_eq!(axial_room(&cuts, 0, min, max), (100.0, 200.0)); // [0..100..300]
        assert_eq!(axial_room(&cuts, 1, min, max), (200.0, 200.0)); // [100..300..500]
        // The Y cut ignores the X cuts entirely.
        assert_eq!(axial_room(&cuts, 2, min, max), (250.0, 250.0));
    }

    #[test]
    #[cfg(feature = "kernel")]
    fn axial_cap_reserves_the_wall_and_z_tip() {
        let cuts = [(0usize, 250.0)]; // one X cut, slab 250 each side
        let (min, max) = (
            Vec3::from_array([0.0; 3]),
            Vec3::from_array([500.0, 500.0, 500.0]),
        );
        // X cut: sphere both sides → 2·(250 − 1.2) = 497.6.
        assert!((axial_cap(&cuts, 0, min, max) - 497.6).abs() < 1e-6);
        // Z cut: the +Z (above) side reserves the teardrop tip, so it's the tighter cap.
        let zc = [(2usize, 250.0)];
        let expect = (2.0 * (250.0 - ONION_WALL) / ONION_TIP).min(2.0 * (250.0 - ONION_WALL));
        assert!((axial_cap(&zc, 0, min, max) - expect).abs() < 1e-6);
    }

    #[test]
    #[cfg(all(feature = "kernel", feature = "native"))]
    fn make_produces_a_multi_plate_bambu_project() {
        // W.3.30: renders in-process through fab's own kernel — no OpenSCAD, so it's no longer #[ignore].
        // A bare `cube()` needs no libs, so `root` is None.
        let tmp = std::env::temp_dir().join(format!("auto_make_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let scad = tmp.join("bigbox.scad");
        std::fs::write(&scad, "cube([700,120,60]);").unwrap(); // 700mm > a 256 bed → must be cut
        let out = tmp.join("bigbox-plates.3mf");

        let h2c = crate::printers::resolve(None, None).unwrap();
        let sum = make(
            &scad,
            None,
            Dims::from_array([256.0, 256.0, 256.0]),
            h2c.bambu().unwrap(),
            &out,
            5.0,
        )
        .unwrap();
        assert_eq!(sum.pieces, 3, "700mm on a 256 bed → 3 pieces");
        assert!(out.exists(), "wrote the project");

        // It's a valid Bambu project: the gate + one plate per piece it couldn't co-locate.
        let f = std::fs::File::open(&out).unwrap();
        let mut zip = zip::ZipArchive::new(f).unwrap();
        use std::io::Read;
        let mut model = String::new();
        zip.by_name("3D/3dmodel.model")
            .unwrap()
            .read_to_string(&mut model)
            .unwrap();
        assert!(model.contains("name=\"Application\">BambuStudio-"));
        assert_eq!(model.matches("<item ").count(), 3);
        assert!(sum.plates >= 1);
        // No printers.toml in play: the built-in H2C, its real 330 plate, named in the config.
        let mut cfg = String::new();
        zip.by_name("Metadata/project_settings.config")
            .unwrap()
            .read_to_string(&mut cfg)
            .unwrap();
        assert!(cfg.contains("\"printer_model\": \"Bambu Lab H2C\""));
        assert!(cfg.contains("\"330x320\""));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// TH.5: `make` writes the file only once the whole pipeline succeeded.
    #[test]
    #[cfg(all(feature = "kernel", feature = "native"))]
    fn a_failed_make_leaves_no_file() {
        let tmp = std::env::temp_dir().join(format!("auto_make_fail_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let scad = tmp.join("broken.scad");
        std::fs::write(&scad, "cube([10,10,10]").unwrap(); // unterminated: the render fails
        let out = tmp.join("broken-plates.3mf");
        let h2c = crate::printers::resolve(None, None).unwrap();
        let r = make(
            &scad,
            None,
            Dims::from_array([256.0; 3]),
            h2c.bambu().unwrap(),
            &out,
            5.0,
        );
        assert!(r.is_err());
        assert!(!out.exists(), "a failed make left {}", out.display());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    #[cfg(feature = "kernel")]
    fn make_solid_exports_plates_in_memory() {
        // The browser export path end to end: Solid in, Bambu 3mf bytes out, no filesystem.
        // 700mm on a 256 bed → 3 pieces, valid multi-piece project in the Cursor.
        let base = crate::kernel::Solid::cube(700.0, 120.0, 60.0, false);
        let mut buf = std::io::Cursor::new(Vec::new());
        let h2c = crate::printers::resolve(None, None).unwrap();
        let sum = make_solid(
            base,
            Dims::from_array([256.0; 3]),
            h2c.bambu().unwrap(),
            &mut buf,
            5.0,
        )
        .unwrap();
        assert_eq!(sum.pieces, 3, "700mm on a 256 bed → 3 pieces");
        let bytes = buf.into_inner();
        assert!(!bytes.is_empty());
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        use std::io::Read;
        let mut model = String::new();
        zip.by_name("3D/3dmodel.model")
            .unwrap()
            .read_to_string(&mut model)
            .unwrap();
        assert!(model.contains("name=\"Application\">BambuStudio-"));
        assert_eq!(model.matches("<item ").count(), 3);
    }

    #[test]
    #[cfg(feature = "kernel")]
    fn plan_slices_and_connects_a_big_box() {
        // Now in-process — no OpenSCAD needed. 600mm on X, 256 bed → X overflows (only X) → cuts on
        // X, onions on the cut faces. Kernel cube (min corner at origin) matches the min/max.
        let base = crate::kernel::Solid::cube(600.0, 100.0, 50.0, false);
        let p = plan(
            &base,
            Vec3::from_array([0.0; 3]),
            Vec3::from_array([600.0, 100.0, 50.0]),
            Dims::from_array([256.0; 3]),
        )
        .unwrap();
        assert!(!p.cuts.is_empty(), "600mm on a 256 bed must be cut");
        assert!(
            p.cuts.iter().all(|&(ax, _)| ax == 'x'),
            "only X overflows: {:?}",
            p.cuts
        );
        assert!(!p.connectors.is_empty(), "onions seeded on the cut faces");
        assert!(
            p.connectors
                .iter()
                .all(|c| c.kind == "onion" && c.size.is_some())
        );
    }
}
