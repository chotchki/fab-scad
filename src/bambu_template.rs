//! Bambu Studio project-config templates (TH.1): a real "Save Project" `project_settings.config` per
//! printer profile, vendored verbatim under `src/bambu_templates/` (provenance + license in its
//! `NOTICE.md`) and embedded, so the CLI, the desktop app and the web build all carry them.
//!
//! The plates export emits a template AS-IS: a hand-assembled config broke against Bambu twice (2.0
//! through 2.7.0 dereference `filament_colour` unguarded; 2.8.2 drops the plates of a config that
//! doesn't name a Bambu printer), and the project options Bambu does NOT backfill from presets
//! (`nozzle_volume_type`, `flush_*`, `filament_map` ...) need sizes only a real save gets right. What
//! fab reads FROM a template is the printer geometry the plate grid and the packer need, and the
//! keys Bambu's load gate checks, which are validated at parse so a broken template can't ship.

use std::sync::OnceLock;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};

use crate::pack::Rect;

/// The built-in templates: `(printer name, profile, bytes)`. The printer name is what `--printer` and
/// `printers.toml` match; the profile names the file.
const BUILTIN: &[(&str, &str, &str)] = &[
    (
        "H2C",
        "H2C-0.4",
        include_str!("bambu_templates/H2C-0.4.json"),
    ),
    (
        "H2D",
        "H2D-0.4",
        include_str!("bambu_templates/H2D-0.4.json"),
    ),
];

/// The profile used when no `printers.toml` is found (chotchki, 2026-10-15).
pub const DEFAULT_PROFILE: &str = "H2C-0.4";

/// One parsed template: the verbatim bytes plus the facts fab reads from them.
#[derive(Debug)]
pub struct Template {
    /// Short printer name ("H2C"), matched by `--printer` when there's no `printers.toml`.
    pub printer: &'static str,
    /// The profile ("H2C-0.4"), matched by `printers.toml`'s `[printer.bambu] template`.
    pub profile: &'static str,
    /// The `project_settings.config` bytes exactly as Bambu wrote them.
    pub bytes: &'static str,
    /// The Bambu Studio version that wrote it ("02.08.02.61"); stamped into the model too.
    pub version: String,
    pub printer_model: String,
    pub printer_settings_id: String,
    pub print_settings_id: String,
    pub filament_settings_id: Vec<String>,
    /// The printable area's `[x, y]` extent: Bambu's plate size, and the plate grid's stride basis.
    pub plate: [f64; 2],
    /// Where EVERY nozzle prints, within the plate (the intersection of `extruder_printable_area`).
    pub reach: Rect,
    /// `printable_height`, mm.
    pub height: f64,
    pub nozzles: usize,
}

/// Every built-in template, parsed once. An embedded template that fails to parse is a build defect;
/// it surfaces as an error on first use, not a panic.
pub fn builtins() -> Result<&'static [Template]> {
    static PARSED: OnceLock<std::result::Result<Vec<Template>, String>> = OnceLock::new();
    PARSED
        .get_or_init(|| {
            BUILTIN
                .iter()
                .map(|&(printer, profile, bytes)| {
                    parse(printer, profile, bytes).map_err(|e| format!("{e:#}"))
                })
                .collect()
        })
        .as_deref()
        .map_err(|e| anyhow::anyhow!("built-in Bambu template: {e}"))
}

/// The built-in template for `profile` ("H2C-0.4").
pub fn by_profile(profile: &str) -> Result<&'static Template> {
    builtins()?
        .iter()
        .find(|t| t.profile == profile)
        .with_context(|| format!("no built-in Bambu template '{profile}' (have: {})", names()))
}

/// The built-in template for a short printer name ("H2C").
pub fn by_printer(printer: &str) -> Result<Option<&'static Template>> {
    Ok(builtins()?.iter().find(|t| t.printer == printer))
}

fn names() -> String {
    BUILTIN
        .iter()
        .map(|(_, p, _)| *p)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Parse a template and validate what fab and Bambu's loader rely on. Errors name the key.
pub fn parse(
    printer: &'static str,
    profile: &'static str,
    bytes: &'static str,
) -> Result<Template> {
    let v: Value =
        serde_json::from_str(bytes).with_context(|| format!("template {profile} isn't JSON"))?;
    let o = v
        .as_object()
        .with_context(|| format!("template {profile} isn't a JSON object"))?;
    let (s, list) = (|k| string(o, k), |k| strings(o, k));

    // Bambu 2.8.2's load gate (Plater.cpp:303/320): a BBL printer model, or per-nozzle extruder types.
    // A template carries both, so either half passes.
    let printer_model = s("printer_model")?;
    ensure!(!printer_model.is_empty(), "{profile}: empty printer_model");
    let nozzles = list("nozzle_diameter")?.len();
    ensure!(nozzles >= 1, "{profile}: no nozzle_diameter");
    // Per-nozzle arrays Bambu indexes by extruder without a bounds check (Plater.cpp:8990).
    for k in ["extruder_type", "nozzle_volume_type"] {
        let n = list(k)?.len();
        ensure!(
            n == nozzles,
            "{profile}: {k} has {n} entries for {nozzles} nozzles"
        );
    }
    let filament_settings_id = list("filament_settings_id")?;
    ensure!(
        !filament_settings_id.is_empty(),
        "{profile}: no filament_settings_id"
    );
    let colours = list("filament_colour")?.len();
    ensure!(
        colours == filament_settings_id.len(),
        "{profile}: filament_colour has {colours} entries for {} filaments",
        filament_settings_id.len()
    );

    // Bambu keeps every leaf as a string; a number would be skipped on load (Config.cpp:1045).
    for (k, val) in o {
        let ok = match val {
            Value::String(_) => true,
            Value::Array(a) => a.iter().all(Value::is_string),
            _ => false,
        };
        ensure!(ok, "{profile}: {k} isn't a string or a string array");
    }
    let area =
        rect_of(&list("printable_area")?).with_context(|| format!("{profile}: printable_area"))?;
    // Bambu sizes plates in whole mm (`PartPlate.hpp:614` ints): a fraction would stride differently.
    let [w, d] = area.size();
    ensure!(
        w.fract() == 0.0 && d.fract() == 0.0,
        "{profile}: printable_area {w}x{d} isn't whole millimetres"
    );
    ensure!(
        area.min == [0.0, 0.0],
        "{profile}: printable_area starts at {:?}, not the plate corner",
        area.min
    );
    let mut reach = area;
    for (i, poly) in list("extruder_printable_area")
        .unwrap_or_default()
        .iter()
        .enumerate()
    {
        let pts: Vec<String> = poly.split(',').map(str::to_owned).collect();
        let r =
            rect_of(&pts).with_context(|| format!("{profile}: extruder_printable_area[{i}]"))?;
        reach = reach
            .intersect(&r)
            .with_context(|| format!("{profile}: the nozzles share no printable area"))?;
    }
    let height: f64 = s("printable_height")?
        .parse()
        .with_context(|| format!("{profile}: printable_height"))?;

    Ok(Template {
        printer,
        profile,
        bytes,
        version: s("version")?,
        printer_model,
        printer_settings_id: s("printer_settings_id")?,
        print_settings_id: s("print_settings_id")?,
        filament_settings_id,
        plate: area.size(),
        reach,
        height,
        nozzles,
    })
}

fn string(o: &Map<String, Value>, k: &str) -> Result<String> {
    match o.get(k) {
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => bail!("{k} isn't a string"),
        None => bail!("missing {k}"),
    }
}

fn strings(o: &Map<String, Value>, k: &str) -> Result<Vec<String>> {
    let arr = o
        .get(k)
        .with_context(|| format!("missing {k}"))?
        .as_array()
        .with_context(|| format!("{k} isn't an array"))?;
    arr.iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .with_context(|| format!("{k} holds a non-string"))
        })
        .collect()
}

/// The bounding rectangle of Bambu `"XxY"` points, which must BE an axis-aligned rectangle (every
/// point on its boundary corners): the grid and the packer only understand rectangles.
fn rect_of(pts: &[String]) -> Result<Rect> {
    let pts: Vec<[f64; 2]> = pts
        .iter()
        .map(|p| {
            let (x, y) = p
                .trim()
                .split_once('x')
                .with_context(|| format!("point {p:?} isn't XxY"))?;
            Ok([x.parse()?, y.parse()?])
        })
        .collect::<Result<_>>()?;
    ensure!(pts.len() >= 3, "{} points isn't an area", pts.len());
    let fold =
        |f: fn(f64, f64) -> f64, i: usize, init: f64| pts.iter().fold(init, |a, p| f(a, p[i]));
    let min = [
        fold(f64::min, 0, f64::INFINITY),
        fold(f64::min, 1, f64::INFINITY),
    ];
    let max = [
        fold(f64::max, 0, f64::NEG_INFINITY),
        fold(f64::max, 1, f64::NEG_INFINITY),
    ];
    for p in &pts {
        ensure!(
            (p[0] == min[0] || p[0] == max[0]) && (p[1] == min[1] || p[1] == max[1]),
            "point {p:?} isn't a corner of an axis-aligned rectangle"
        );
    }
    ensure!(max[0] > min[0] && max[1] > min[1], "zero-area rectangle");
    Ok(Rect { min, max })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h2c_facts() {
        let t = by_profile("H2C-0.4").unwrap();
        assert_eq!(t.printer, "H2C");
        assert_eq!(t.printer_model, "Bambu Lab H2C");
        assert_eq!(t.printer_settings_id, "Bambu Lab H2C 0.4 nozzle");
        assert_eq!(t.print_settings_id, "0.20mm Standard @BBL H2C");
        assert_eq!(t.filament_settings_id, ["Bambu PLA Matte @BBL H2C"]);
        assert_eq!(t.version, "02.08.02.61");
        assert_eq!(t.plate, [330.0, 320.0]);
        // Left nozzle 0..325, right 25..330: only 25..325 is reachable by both.
        assert_eq!(
            t.reach,
            Rect {
                min: [25.0, 0.0],
                max: [325.0, 320.0]
            }
        );
        assert_eq!(t.height, 325.0);
        assert_eq!(t.nozzles, 2);
        assert_eq!(by_printer("H2C").unwrap().unwrap().profile, "H2C-0.4");
        assert!(by_printer("X1C").unwrap().is_none());
        assert!(by_profile("nope").is_err());
        assert_eq!(DEFAULT_PROFILE, "H2C-0.4");
    }

    /// TH.12: chotchki's H2D save (0.4 High Flow nozzles, 2026-10-16).
    #[test]
    fn h2d_facts() {
        let t = by_profile("H2D-0.4").unwrap();
        assert_eq!(t.printer, "H2D");
        assert_eq!(t.printer_model, "Bambu Lab H2D");
        assert_eq!(t.printer_settings_id, "Bambu Lab H2D 0.4 nozzle");
        assert_eq!(t.print_settings_id, "0.20mm Standard @BBL H2D");
        assert_eq!(t.filament_settings_id, ["Bambu PLA Matte @BBL H2D"]);
        assert_eq!(t.version, "02.08.02.61");
        assert_eq!(t.plate, [350.0, 320.0]);
        // Left nozzle 0..325, right 25..350: both reach only 25..325, the same 300 the H2C shares.
        assert_eq!(
            t.reach,
            Rect {
                min: [25.0, 0.0],
                max: [325.0, 320.0]
            }
        );
        assert_eq!((t.height, t.nozzles), (325.0, 2));
        assert_eq!(by_printer("H2D").unwrap().unwrap().profile, "H2D-0.4");
    }

    /// The bytes ARE the vendored files, byte for byte: parse doesn't normalize what gets emitted.
    #[test]
    fn template_bytes_are_the_file() {
        for t in builtins().unwrap() {
            let path = format!(
                "{}/src/bambu_templates/{}.json",
                env!("CARGO_MANIFEST_DIR"),
                t.profile
            );
            assert_eq!(
                t.bytes.as_bytes(),
                std::fs::read(&path).unwrap().as_slice(),
                "{path}"
            );
        }
    }

    /// Re-serialize the H2C template with one key changed and expect `parse` to name it.
    fn broken(edit: impl FnOnce(&mut Map<String, Value>)) -> String {
        let mut v: Value = serde_json::from_str(by_profile("H2C-0.4").unwrap().bytes).unwrap();
        edit(v.as_object_mut().unwrap());
        format!(
            "{:#}",
            parse("X", "X-0", Box::leak(v.to_string().into_boxed_str())).unwrap_err()
        )
    }

    #[test]
    fn a_template_missing_what_bambu_checks_is_an_error_naming_the_key() {
        assert!(broken(|o| drop(o.remove("printer_model"))).contains("printer_model"));
        assert!(broken(|o| drop(o.remove("nozzle_diameter"))).contains("nozzle_diameter"));
        let e =
            broken(|o| drop(o.insert("extruder_type".into(), serde_json::json!(["Direct Drive"]))));
        assert!(
            e.contains("extruder_type has 1 entries for 2 nozzles"),
            "{e}"
        );
        let e = broken(|o| drop(o.insert("nozzle_volume_type".into(), serde_json::json!([]))));
        assert!(e.contains("nozzle_volume_type"), "{e}");
        let e = broken(|o| drop(o.insert("filament_colour".into(), serde_json::json!([]))));
        assert!(e.contains("filament_colour"), "{e}");
        let e = broken(|o| {
            drop(o.insert(
                "extruder_printable_area".into(),
                serde_json::json!(["0x0,10x0,10x10,0x10", "20x0,30x0,30x10,20x10"]),
            ))
        });
        assert!(e.contains("share no printable area"), "{e}");
        let e = broken(|o| {
            drop(o.insert(
                "printable_area".into(),
                serde_json::json!(["0x0", "330x0", "200x320", "0x320"]),
            ))
        });
        assert!(e.contains("axis-aligned"), "{e}");
    }

    /// A template ships in a public repo and in every exported `.3mf`: no print-host url, api key,
    /// password, serial or user id, and no local paths.
    #[test]
    fn templates_carry_no_personal_data() {
        for t in builtins().unwrap() {
            let v: Value = serde_json::from_str(t.bytes).unwrap();
            for (k, val) in v.as_object().unwrap() {
                let lk = k.to_lowercase();
                let flat = val.to_string();
                assert!(
                    !flat.contains("/Users/")
                        && !flat.contains(":\\\\")
                        && !flat.contains("/home/"),
                    "{}: {k} holds a local path: {flat}",
                    t.profile
                );
                let sensitive = [
                    "host", "apikey", "api_key", "password", "serial", "token", "user",
                ]
                .iter()
                .any(|w| lk.contains(w));
                if sensitive {
                    // Bambu's generic defaults are allowed; anything a user typed is not.
                    let ok = matches!(val, Value::Null | Value::String(_) | Value::Array(_))
                        && [
                            "\"\"",
                            "\"0\"",
                            "\"1\"",
                            "\"octoprint\"",
                            "\"key\"",
                            "[]",
                            "null",
                        ]
                        .contains(&flat.as_str());
                    assert!(ok, "{}: {k} = {flat} looks personal", t.profile);
                }
            }
        }
    }
}
