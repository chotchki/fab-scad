//! `printers.toml` (bed profiles), the printer resolver (TH.4) and the cut planner (4.3).
//!
//! Cardinal rule from the spec: **fewer cuts > clever cuts.** So before splitting a part,
//! try to make it fit the bed whole — first by a 90° orientation (which dimension stands
//! up), then by rotating the footprint diagonally to use the bed's diagonal. Only when it
//! still won't fit do we cut, and then on the orientation that yields the fewest pieces.
//!
//! This is pure planning over a bounding box; the actual cutting is `scad-lib/slicer.scad`,
//! fed the cut positions this produces. Wiring a real model's bbox in (render → measure)
//! is the Phase 6 job; for now `fab plan --size XxYxZ` drives it directly.
//!
//! Which printer: [`resolve`] (TH.4). A found `printers.toml` wins (`--printer`, else its `default`);
//! with none (a Finder-launched `.app` starts in `/`, the web has no filesystem) the built-in Bambu
//! templates answer, default H2C. Every front-end calls it, so they can't disagree.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::num::Num;

#[derive(Debug, Deserialize)]
struct PrintersFile {
    #[serde(default)]
    printer: Vec<PrinterRaw>,
}

/// Bambu preset names for a printer WITHOUT a vendored template (`[printer.bambu]` with ids; every
/// repo printer has a template since TH.12, so this is for one that doesn't yet). The exported config
/// names these existing system presets, so copy them verbatim from a real
/// "Save Project". Bambu's load gate needs `model` to be a Bambu printer model, and its per-nozzle
/// reads need one `nozzles` entry per nozzle.
#[derive(Debug, Clone)]
pub struct BambuPreset {
    pub model: String,            // printer_model, e.g. "Bambu Lab H2D"
    pub printer_id: String,       // printer_settings_id
    pub process_id: String,       // print_settings_id
    pub filaments: Vec<String>,   // filament_settings_id, one per slot (≥ 1)
    pub nozzles: Vec<String>,     // nozzle_diameter, one per nozzle (≥ 1)
    pub bed_type: Option<String>, // curr_bed_type
}

/// `[printer.bambu]` as written: EITHER `template` OR the preset ids, never both.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BambuRaw {
    template: Option<String>,
    model: Option<String>,
    printer_id: Option<String>,
    process_id: Option<String>,
    #[serde(default)]
    filaments: Vec<String>,
    #[serde(default)]
    nozzles: Vec<String>,
    bed_type: Option<String>,
}

/// How a printer's Bambu project config gets written.
#[derive(Debug, Clone)]
pub enum BambuSpec {
    /// A vendored real-save template (`src/bambu_templates/`), by profile name ("H2C-0.4").
    Template(String),
    /// Preset names, for a printer without a template.
    Ids(BambuPreset),
}

#[derive(Debug, Deserialize)]
struct PrinterRaw {
    name: String,
    /// Usable build volume. Required without a template; with one it only NARROWS the template's
    /// reach and height (the template is the printer's geometry).
    #[serde(default)]
    bed: Option<[Num; 3]>,
    /// The REAL plate (Bambu `printable_area`) when it's larger than `bed`, e.g. the H2D's 350 vs the
    /// 325 extruder 1 reaches. Not allowed beside a template, whose `printable_area` IS the plate: two
    /// sources for one plate is how the H2C's 300-vs-330 drift happened.
    #[serde(default)]
    plate: Option<[Num; 3]>,
    #[serde(default)]
    bambu: Option<BambuRaw>,
    #[serde(default)]
    default: bool,
}

/// One `printers.toml` entry, validated but not yet resolved against a template ([`resolve`] does).
#[derive(Debug, Clone)]
pub struct Printer {
    pub name: String,
    /// x, y, z in mm as written; `None` only for a template printer.
    pub bed: Option<[f64; 3]>,
    pub plate: Option<[f64; 3]>,
    pub bambu: Option<BambuSpec>,
    pub is_default: bool,
}

pub fn load(path: &Path) -> Result<Vec<Printer>> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    parse(&text).with_context(|| format!("parsing {}", path.display()))
}

fn parse(text: &str) -> Result<Vec<Printer>> {
    let f: PrintersFile = toml::from_str(text)?;
    let dims = |a: [Num; 3]| [a[0].f(), a[1].f(), a[2].f()];
    f.printer
        .into_iter()
        .map(|p| {
            let name = p.name;
            let bambu = match p.bambu {
                None => None,
                Some(b) => Some(match b.template {
                    Some(t) => {
                        let ids = b.model.is_some()
                            || b.printer_id.is_some()
                            || b.process_id.is_some()
                            || !b.filaments.is_empty()
                            || !b.nozzles.is_empty()
                            || b.bed_type.is_some();
                        ensure!(
                            !ids,
                            "{name}: [printer.bambu] sets both `template` and preset ids; the template names its own presets"
                        );
                        ensure!(
                            p.plate.is_none(),
                            "{name}: sets both `plate` and Bambu template `{t}`; the template's printable_area is the plate"
                        );
                        BambuSpec::Template(t)
                    }
                    None => {
                        let need = |v: Option<String>, k: &str| {
                            v.with_context(|| {
                                format!("{name}: [printer.bambu] needs `template`, or `{k}` with the other preset ids")
                            })
                        };
                        ensure!(
                            !b.nozzles.is_empty() && !b.filaments.is_empty(),
                            "{name}: [printer.bambu] preset ids need `nozzles` (one per nozzle) and `filaments` (one per slot)"
                        );
                        BambuSpec::Ids(BambuPreset {
                            model: need(b.model, "model")?,
                            printer_id: need(b.printer_id, "printer_id")?,
                            process_id: need(b.process_id, "process_id")?,
                            filaments: b.filaments,
                            nozzles: b.nozzles,
                            bed_type: b.bed_type,
                        })
                    }
                }),
            };
            let templated = matches!(bambu, Some(BambuSpec::Template(_)));
            ensure!(
                p.bed.is_some() || templated,
                "{name}: needs `bed` (only a Bambu template printer can leave it out)"
            );
            Ok(Printer {
                name,
                bed: p.bed.map(dims),
                plate: p.plate.map(dims),
                bambu,
                is_default: p.default,
            })
        })
        .collect()
}

/// The printer an export or plan targets, resolved against its template (TH.4).
#[cfg(feature = "mesh-io")]
#[derive(Debug, Clone)]
pub struct Target {
    pub name: String,
    /// Where it came from: `"built-in"` or the `printers.toml` path. Front-ends show it, because a
    /// Finder-launched app falls through to the built-in while a repo run reads printers.toml, and a
    /// silent swap of printers would put the file on the wrong machine.
    pub source: String,
    /// The usable build volume in mm: where every nozzle reaches (narrowed by a TOML `bed`) × the
    /// print height. The default for a front-end's configured bed.
    pub bed: [f64; 3],
    /// How its plates file gets written; `None` for a TOML printer with no `[printer.bambu]`.
    pub bambu: Option<crate::bambu::BambuTarget>,
}

#[cfg(feature = "mesh-io")]
impl Target {
    /// The Bambu target, or why this printer can't export plates.
    pub fn bambu(&self) -> Result<&crate::bambu::BambuTarget> {
        self.bambu.as_ref().with_context(|| {
            format!(
                "printer '{}' has no [printer.bambu] in printers.toml: add `template = \"...\"` or its preset ids to export plates",
                self.name
            )
        })
    }
}

/// Resolve the target printer: from a found `printers.toml` (`printers`) by `name` or its default,
/// else from the built-in templates by short name ("H2C") or the default profile.
#[cfg(feature = "mesh-io")]
pub fn resolve(printers: Option<&[Printer]>, name: Option<&str>) -> Result<Target> {
    use crate::bambu::{BambuTarget, PresetIdsTarget};
    use crate::bambu_template as tpl;
    use crate::pack::Rect;

    let Some(printers) = printers else {
        let t = match name {
            Some(n) => tpl::by_printer(n)?.with_context(|| {
                let have: Vec<&str> = tpl::builtins()
                    .map(|b| b.iter().map(|t| t.printer).collect())
                    .unwrap_or_default();
                format!(
                    "no printers.toml found and no built-in printer '{n}' (built-in: {})",
                    have.join(", ")
                )
            })?,
            None => tpl::by_profile(tpl::DEFAULT_PROFILE)?,
        };
        let [w, d] = t.reach.size();
        return Ok(Target {
            name: t.printer.to_string(),
            source: "built-in".to_string(),
            bed: [w, d, t.height],
            bambu: Some(BambuTarget::Template(t)),
        });
    };

    let p = select(printers, name)?;
    match &p.bambu {
        Some(BambuSpec::Template(profile)) => {
            let t = tpl::by_profile(profile).with_context(|| format!("printer '{}'", p.name))?;
            let [w, d] = t.reach.size();
            let mut bed = [w, d, t.height];
            if let Some(b) = p.bed {
                for k in 0..3 {
                    bed[k] = bed[k].min(b[k]);
                }
            }
            Ok(Target {
                name: p.name.clone(),
                source: "printers.toml".to_string(),
                bed,
                bambu: Some(BambuTarget::Template(t)),
            })
        }
        Some(BambuSpec::Ids(preset)) => {
            let bed = p
                .bed
                .with_context(|| format!("printer '{}' has no bed", p.name))?;
            let plate = p.plate.unwrap_or(bed);
            ensure!(
                plate[0] >= bed[0] && plate[1] >= bed[1],
                "printer '{}': plate {:?} is smaller than bed {:?}",
                p.name,
                plate,
                bed
            );
            Ok(Target {
                name: p.name.clone(),
                source: "printers.toml".to_string(),
                bed,
                bambu: Some(BambuTarget::PresetIds(PresetIdsTarget {
                    preset: preset.clone(),
                    plate: [plate[0], plate[1]],
                    reach: Rect {
                        min: [0.0, 0.0],
                        max: [bed[0], bed[1]],
                    },
                    height: plate[2],
                })),
            })
        }
        None => Ok(Target {
            name: p.name.clone(),
            source: "printers.toml".to_string(),
            bed: p
                .bed
                .with_context(|| format!("printer '{}' has no bed", p.name))?,
            bambu: None,
        }),
    }
}

/// [`resolve`] against a `printers.toml` path when one was found, the built-ins when not.
#[cfg(feature = "mesh-io")]
pub fn resolve_toml(path: Option<&Path>, name: Option<&str>) -> Result<Target> {
    match path {
        Some(p) => {
            let mut t = resolve(Some(&load(p)?), name)?;
            t.source = p.display().to_string();
            Ok(t)
        }
        None => resolve(None, name),
    }
}

/// Pick a printer by name, else the one flagged `default`, else the first.
pub fn select<'a>(printers: &'a [Printer], name: Option<&str>) -> Result<&'a Printer> {
    match name {
        Some(n) => printers
            .iter()
            .find(|p| p.name == n)
            .with_context(|| format!("no printer '{n}' in printers.toml")),
        None => printers
            .iter()
            .find(|p| p.is_default)
            .or_else(|| printers.first())
            .context("no printers defined in printers.toml (it's still the example stub)"),
    }
}

/// One axis's cut plan: `count` planes at these centered coordinates (feed to slice()).
#[derive(Debug, PartialEq)]
pub struct Cut {
    pub axis: char, // 'X' | 'Y' | 'Z' on the bed
    pub count: usize,
    pub positions: Vec<f64>,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// Fits whole in this orientation (`up` = which part axis stands vertical).
    FitsAsIs { up: usize },
    /// Fits whole if the footprint is rotated `degrees` in XY (diagonal placement).
    FitsRotated { up: usize, degrees: f64 },
    /// Won't fit; cut on the orientation giving the fewest pieces.
    NeedsCuts {
        oriented: [f64; 3], // part dims along bed x,y,z for the chosen orientation
        cuts: Vec<Cut>,
        pieces: usize,
    },
}

#[derive(Debug, PartialEq)]
pub struct Plan {
    pub size: [f64; 3],
    pub bed: [f64; 3],
    pub outcome: Outcome,
}

/// Plan how to get a `size`-bounded part onto a `bed`: orient, rotate, or (last) cut.
pub fn plan(size: [f64; 3], bed: [f64; 3]) -> Plan {
    let [bx, by, bz] = bed;

    // 1. Whole fit by a 90° orientation (cheapest — no cuts, no rotation). Prefer the
    //    flattest fitting orientation (smallest height) — lower + more stable to print.
    let mut whole: Option<usize> = None;
    for up in 0..3 {
        let f = others(size, up);
        if size[up] <= bz && fits(f[0], f[1], bx, by) && whole.is_none_or(|u| size[up] < size[u]) {
            whole = Some(up);
        }
    }
    if let Some(up) = whole {
        return Plan {
            size,
            bed,
            outcome: Outcome::FitsAsIs { up },
        };
    }

    // 2. Whole fit by rotating the footprint diagonally — least rotation wins.
    let mut rot: Option<(usize, f64)> = None;
    for up in 0..3 {
        if size[up] > bz {
            continue;
        }
        let f = others(size, up);
        if let Some(deg) = min_rotation(f[0], f[1], bx, by)
            && rot.is_none_or(|(_, d)| deg < d)
        {
            rot = Some((up, deg));
        }
    }
    if let Some((up, degrees)) = rot {
        return Plan {
            size,
            bed,
            outcome: Outcome::FitsRotated { up, degrees },
        };
    }

    // 3. Cut. Pick the orientation + footprint assignment with the fewest pieces.
    let mut best: Option<(usize, [f64; 3], Vec<Cut>)> = None;
    for up in 0..3 {
        let h = size[up];
        let f = others(size, up);
        for &(dx, dy) in &[(f[0], f[1]), (f[1], f[0])] {
            let (px, py, pz) = (
                pieces_along(dx, bx),
                pieces_along(dy, by),
                pieces_along(h, bz),
            );
            let pieces = px * py * pz;
            let mut cuts = Vec::new();
            if px > 1 {
                cuts.push(Cut {
                    axis: 'X',
                    count: px - 1,
                    positions: even_cuts(dx, px),
                });
            }
            if py > 1 {
                cuts.push(Cut {
                    axis: 'Y',
                    count: py - 1,
                    positions: even_cuts(dy, py),
                });
            }
            if pz > 1 {
                cuts.push(Cut {
                    axis: 'Z',
                    count: pz - 1,
                    positions: even_cuts(h, pz),
                });
            }
            // Fewest pieces wins; tie-break to the flattest orientation (smallest height).
            if best
                .as_ref()
                .is_none_or(|(bp, bo, _)| (pieces, h) < (*bp, bo[2]))
            {
                best = Some((pieces, [dx, dy, h], cuts));
            }
        }
    }
    let (pieces, oriented, cuts) = best.expect("3 orientations always produce a candidate");
    Plan {
        size,
        bed,
        outcome: Outcome::NeedsCuts {
            oriented,
            cuts,
            pieces,
        },
    }
}

/// The two dimensions perpendicular to the `up` axis (the footprint).
fn others(s: [f64; 3], up: usize) -> [f64; 2] {
    match up {
        0 => [s[1], s[2]],
        1 => [s[0], s[2]],
        _ => [s[0], s[1]],
    }
}

/// Footprint fits the bed either way round.
fn fits(f0: f64, f1: f64, bx: f64, by: f64) -> bool {
    (f0 <= bx && f1 <= by) || (f1 <= bx && f0 <= by)
}

fn pieces_along(d: f64, bed: f64) -> usize {
    (d / bed).ceil().max(1.0) as usize
}

/// Centered cut coordinates that split a `d`-long axis into `count` equal pieces.
fn even_cuts(d: f64, count: usize) -> Vec<f64> {
    (1..count)
        .map(|i| d * (i as f64) / (count as f64) - d / 2.0)
        .collect()
}

/// Smallest in-plane rotation (deg) whose rotated footprint AABB fits the bed, if any.
fn min_rotation(f0: f64, f1: f64, bx: f64, by: f64) -> Option<f64> {
    let mut t: f64 = 0.0;
    while t <= 90.0 {
        let r = t.to_radians();
        let ax = f0 * r.cos() + f1 * r.sin();
        let ay = f0 * r.sin() + f1 * r.cos();
        if fits(ax, ay, bx, by) {
            return Some(t);
        }
        t += 0.25;
    }
    None
}

/// 0/1/2 -> 'X'/'Y'/'Z', and the matching BOSL2 slice() axis constant.
pub fn axis_name(i: usize) -> char {
    ['X', 'Y', 'Z'][i]
}
pub fn slice_axis(c: char) -> &'static str {
    match c {
        'X' => "RIGHT",
        'Y' => "BACK",
        _ => "UP",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_int_and_float_beds_and_selects_default() {
        let printers = parse(
            r#"
            [[printer]]
            name = "H2D"
            bed = [325, 320, 320]
            plate = [350, 320, 320]
            default = true
            [printer.bambu]
            model = "Bambu Lab H2D"
            printer_id = "Bambu Lab H2D 0.8 nozzle"
            process_id = "0.40mm Standard @BBL H2D 0.8 nozzle"
            filaments = ["Generic PLA @BBL H2D"]
            nozzles = ["0.8", "0.8"]

            [[printer]]
            name = "H2C"
            bed = [300.0, 320, 320]
        "#,
        )
        .unwrap();
        assert_eq!(printers.len(), 2);
        let h2d = select(&printers, None).unwrap();
        assert_eq!(h2d.name, "H2D");
        assert_eq!(h2d.plate, Some([350.0, 320.0, 320.0]));
        let Some(BambuSpec::Ids(p)) = &h2d.bambu else {
            panic!("H2D carries preset ids: {:?}", h2d.bambu)
        };
        assert_eq!((p.model.as_str(), p.nozzles.len()), ("Bambu Lab H2D", 2));
        let h2c = select(&printers, Some("H2C")).unwrap();
        assert_eq!(h2c.bed, Some([300.0, 320.0, 320.0]));
        assert!(h2c.bambu.is_none());
        assert!(select(&printers, Some("nope")).is_err());
    }

    /// One printer, two sources for its plate or presets: a load error naming both, not a silent pick.
    #[test]
    fn a_template_printer_rejects_a_second_source() {
        let e = |toml: &str| format!("{:#}", parse(toml).unwrap_err());
        let both = e(r#"
            [[printer]]
            name = "H2C"
            [printer.bambu]
            template = "H2C-0.4"
            model = "Bambu Lab H2C"
        "#);
        assert!(both.contains("both `template` and preset ids"), "{both}");
        let plate = e(r#"
            [[printer]]
            name = "H2C"
            plate = [330, 320, 325]
            [printer.bambu]
            template = "H2C-0.4"
        "#);
        assert!(plate.contains("both `plate` and Bambu template"), "{plate}");
        let no_bed = e(r#"
            [[printer]]
            name = "Mini"
        "#);
        assert!(no_bed.contains("needs `bed`"), "{no_bed}");
        let half = e(r#"
            [[printer]]
            name = "H2D"
            bed = [325, 320, 320]
            [printer.bambu]
            model = "Bambu Lab H2D"
            nozzles = ["0.8"]
            filaments = ["Generic PLA @BBL H2D"]
        "#);
        assert!(half.contains("printer_id"), "{half}");
    }

    #[cfg(feature = "mesh-io")]
    #[test]
    fn resolve_prefers_printers_toml_then_the_builtin_h2c() {
        use crate::bambu::BambuTarget;
        // No printers.toml: the built-in default is the H2C, its bed the reach both nozzles share.
        let t = resolve(None, None).unwrap();
        assert_eq!((t.name.as_str(), t.source.as_str()), ("H2C", "built-in"));
        assert_eq!(t.bed, [300.0, 320.0, 325.0]);
        assert!(matches!(t.bambu, Some(BambuTarget::Template(tp)) if tp.profile == "H2C-0.4"));
        assert_eq!(resolve(None, Some("H2C")).unwrap().name, "H2C");
        // The other built-in, by name, with no printers.toml (TH.12).
        let h2d = resolve(None, Some("H2D")).unwrap();
        assert_eq!((h2d.name.as_str(), h2d.bed), ("H2D", [300.0, 320.0, 325.0]));
        assert!(matches!(h2d.bambu, Some(BambuTarget::Template(tp)) if tp.profile == "H2D-0.4"));
        let e = format!("{:#}", resolve(None, Some("X1C")).unwrap_err());
        assert!(
            e.contains("no built-in printer 'X1C'") && e.contains("H2C, H2D"),
            "{e}"
        );

        let toml = parse(
            r#"
            [[printer]]
            name = "H2D"
            bed = [325, 320, 320]
            plate = [350, 320, 320]
            default = true
            [printer.bambu]
            model = "Bambu Lab H2D"
            printer_id = "Bambu Lab H2D 0.8 nozzle"
            process_id = "0.40mm Standard @BBL H2D 0.8 nozzle"
            filaments = ["Generic PLA @BBL H2D"]
            nozzles = ["0.8", "0.8"]

            [[printer]]
            name = "H2C"
            bed = [256, 256, 400]
            [printer.bambu]
            template = "H2C-0.4"

            [[printer]]
            name = "Mini"
            bed = [180, 180, 180]
        "#,
        )
        .unwrap();
        // A found printers.toml wins over the built-ins: its default, here the H2D.
        let d = resolve(Some(&toml), None).unwrap();
        assert_eq!((d.name.as_str(), d.bed), ("H2D", [325.0, 320.0, 320.0]));
        let Some(BambuTarget::PresetIds(ids)) = &d.bambu else {
            panic!("H2D resolves to preset ids")
        };
        assert_eq!(ids.plate, [350.0, 320.0]);
        // A template entry's bed only narrows (z 400 can't exceed the H2C's 325).
        let c = resolve(Some(&toml), Some("H2C")).unwrap();
        assert_eq!(c.bed, [256.0, 256.0, 325.0]);
        // A printer with no [printer.bambu] can plan but not export.
        let m = resolve(Some(&toml), Some("Mini")).unwrap();
        assert!(format!("{:#}", m.bambu().unwrap_err()).contains("no [printer.bambu]"));
    }

    /// The repo's own printers.toml parses, and its H2C is the template printer.
    #[cfg(feature = "mesh-io")]
    #[test]
    fn the_repo_printers_toml_resolves() {
        use crate::bambu::BambuTarget;
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("printers.toml");
        let c = resolve_toml(Some(&path), Some("H2C")).unwrap();
        assert!(matches!(c.bambu, Some(BambuTarget::Template(_))));
        assert_eq!(
            c.source,
            path.display().to_string(),
            "names the printers.toml it came from"
        );
        assert_eq!(c.bed, [300.0, 320.0, 325.0]);
        // TH.12: the H2D is a template printer too, its bed the reach both nozzles share.
        let d = resolve_toml(Some(&path), Some("H2D")).unwrap();
        assert!(matches!(d.bambu, Some(BambuTarget::Template(t)) if t.profile == "H2D-0.4"));
        assert_eq!(d.bed, [300.0, 320.0, 325.0]);
        assert!(resolve_toml(Some(&path), None).unwrap().bambu.is_some());
    }

    #[test]
    fn small_part_fits_as_is() {
        let p = plan([100.0, 80.0, 60.0], [325.0, 320.0, 320.0]);
        assert!(matches!(p.outcome, Outcome::FitsAsIs { .. }));
    }

    #[test]
    fn long_part_needs_one_cut_on_its_long_axis() {
        // 400 > 325 and can't be rotated into the bed -> one cut, two pieces.
        let p = plan([400.0, 200.0, 150.0], [325.0, 320.0, 320.0]);
        match p.outcome {
            Outcome::NeedsCuts { pieces, cuts, .. } => {
                assert_eq!(pieces, 2);
                assert_eq!(cuts.len(), 1);
                assert_eq!(cuts[0].axis, 'X'); // laid flat, cut the long axis (not stood up)
                assert_eq!(cuts[0].count, 1);
                assert_eq!(cuts[0].positions, vec![0.0]); // centered single cut
            }
            other => panic!("expected NeedsCuts, got {other:?}"),
        }
    }

    #[test]
    fn long_thin_part_fits_diagonally() {
        // 380 > 300 axis-aligned, but a 380x20 footprint fits a 300x300 bed rotated ~45°.
        let p = plan([380.0, 20.0, 100.0], [300.0, 300.0, 300.0]);
        match p.outcome {
            Outcome::FitsRotated { degrees, .. } => assert!(degrees > 0.0 && degrees < 90.0),
            other => panic!("expected FitsRotated, got {other:?}"),
        }
    }

    #[test]
    fn even_cuts_are_centered() {
        assert_eq!(even_cuts(400.0, 2), vec![0.0]);
        assert_eq!(even_cuts(300.0, 3), vec![-50.0, 50.0]);
        assert_eq!(even_cuts(100.0, 1), Vec::<f64>::new());
    }
}
