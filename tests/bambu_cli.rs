//! Bambu Studio acceptance (TH.8): every printer fab ships, exported as plates and opened by the REAL
//! Bambu Studio command line, must load and keep every piece on its plate through Bambu's own
//! re-export; and every printer's numbers must match Bambu's installed profiles. Opt-in — needs Bambu
//! Studio (`$BAMBU_STUDIO`, else the /Applications app), so `#[ignore]`d; run with:
//!   cargo test --test bambu_cli -- --ignored --nocapture
//!
//! What the CLI proves and what it can't:
//! - It re-bins pieces by position against the FILE's printable area, so a plate grid laid on the wrong
//!   stride misbins here. Drift only crosses a cell from the third column on, so the 8-plate case is
//!   the placement evidence; 1- and 3-plate passes only prove the file loads.
//! - It never runs the GUI's load gate (`Plater.cpp:8449`) and never loads system presets, so the
//!   GUI's re-bin on the system plate is covered by the profile cross-check below plus `bambu.rs`'s
//!   placement test, and the gate by opening a file in the app (TH.9).

#![cfg(feature = "mesh-io")]

use fab_scad::bambu::{self, BambuTarget, Mesh, PieceToPlace, PresetIdsTarget};
use fab_scad::bambu_template;
use fab_scad::pack::Rect;
use fab_scad::printers::{self, BambuPreset};
use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const GAP: f64 = 5.0;

fn bambu_studio() -> Option<PathBuf> {
    std::env::var_os("BAMBU_STUDIO")
        .map(PathBuf::from)
        .or_else(|| {
            Some(PathBuf::from(
                "/Applications/BambuStudio.app/Contents/MacOS/BambuStudio",
            ))
        })
        .filter(|p| p.exists())
}

/// A preset-ids printer for the lane (no repo printer uses this path once the H2D is a template). Real
/// Bambu preset names, so the profile cross-check can resolve them.
fn preset_ids_h2d() -> BambuTarget {
    BambuTarget::PresetIds(PresetIdsTarget {
        preset: BambuPreset {
            model: "Bambu Lab H2D".into(),
            printer_id: "Bambu Lab H2D 0.4 nozzle".into(),
            process_id: "0.20mm Standard @BBL H2D".into(),
            filaments: vec!["Bambu PLA Basic @BBL H2D".into()],
            nozzles: vec!["0.4".into(), "0.4".into()],
            bed_type: None,
        },
        plate: [350.0, 320.0],
        reach: Rect {
            min: [25.0, 0.0],
            max: [325.0, 320.0],
        },
        height: 325.0,
    })
}

/// Every printer the lane covers: the built-in templates, the repo printers.toml's printers, and the
/// preset-ids shape.
fn targets() -> Vec<(String, BambuTarget)> {
    let mut out: Vec<(String, BambuTarget)> = bambu_template::builtins()
        .unwrap()
        .iter()
        .map(|t| (format!("built-in {}", t.profile), BambuTarget::Template(t)))
        .collect();
    let toml = Path::new(env!("CARGO_MANIFEST_DIR")).join("printers.toml");
    for p in printers::load(&toml).unwrap() {
        let t = printers::resolve_toml(Some(&toml), Some(&p.name)).unwrap();
        if let Some(b) = t.bambu {
            out.push((format!("printers.toml {}", p.name), b));
        }
    }
    out.push(("preset ids (H2D names)".into(), preset_ids_h2d()));
    out
}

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

/// `full` pieces that each fill a plate's packing area, then `small` pieces that share one more plate.
fn pieces(target: &BambuTarget, full: usize, small: usize) -> Vec<PieceToPlace> {
    let [w, d] = target.layout(target.reach().size()).pack_size();
    // Landscape (wider than deep), or the packer turns it and it overflows the width; too big for a
    // second one to fit beside or behind it, so one per plate.
    let fill = || block(w - GAP - 10.0, d.min(w) - GAP - 20.0, 5.0);
    (0..full)
        .map(|_| fill())
        .chain((0..small).map(|_| block(60.0, 40.0, 5.0)))
        .map(|mesh| PieceToPlace {
            mesh,
            up: [0.0, 0.0, 1.0],
        })
        .collect()
}

/// Each plate's object ids, in plate order, from a project's `model_settings.config`.
fn membership(path: &Path) -> Vec<Vec<String>> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    let mut s = String::new();
    zip.by_name("Metadata/model_settings.config")
        .unwrap()
        .read_to_string(&mut s)
        .unwrap();
    s.split("<plate>")
        .skip(1)
        .map(|b| {
            b.split("key=\"object_id\" value=\"")
                .skip(1)
                .map(|p| p.split('"').next().unwrap().to_string())
                .collect()
        })
        .collect()
}

/// Run Bambu's CLI on `file`: load, then `--export-3mf` into `dir/out`. `CFFIXED_USER_HOME` keeps it
/// off the user's real home: crash history from an earlier segfault otherwise makes AppKit block the
/// next run on a modal "reopen windows?" alert (which also pops up on the user's screen).
fn run_bambu(bin: &Path, file: &Path, dir: &Path) -> (Option<i32>, String) {
    let (home, data, out) = (dir.join("home"), dir.join("data"), dir.join("out"));
    for d in [&home, &data, &out] {
        std::fs::create_dir_all(d).unwrap();
    }
    let log_path = dir.join("bambu.log");
    let log = std::fs::File::create(&log_path).unwrap();
    let mut child = Command::new(bin)
        .env("CFFIXED_USER_HOME", &home)
        .arg("--datadir")
        .arg(&data)
        .args(["--debug", "3", "--outputdir"])
        .arg(&out)
        .args(["--export-3mf", "rt.3mf"])
        .arg(file)
        .stdout(Stdio::from(log.try_clone().unwrap()))
        .stderr(Stdio::from(log))
        .spawn()
        .unwrap();
    let start = Instant::now();
    let code = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st.code();
        }
        if start.elapsed() > Duration::from_secs(120) {
            let _ = child.kill();
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    (code, std::fs::read_to_string(&log_path).unwrap_or_default())
}

/// "02.08.02.61" → "2.8.2.61", the form Bambu logs.
fn semver(v: &str) -> String {
    v.split('.')
        .map(|p| p.trim_start_matches('0'))
        .map(|p| if p.is_empty() { "0" } else { p })
        .collect::<Vec<_>>()
        .join(".")
}

#[test]
#[ignore = "needs Bambu Studio; run with --ignored"]
fn bambu_round_trips_every_printers_plates() {
    let Some(bin) = bambu_studio() else {
        eprintln!("skipping: Bambu Studio not found (set $BAMBU_STUDIO)");
        return;
    };
    let base = std::env::temp_dir().join(format!("fab_bambu_cli_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    for (who, target) in targets() {
        // 1 plate; 3 with two pieces sharing the last; 8 (3 columns: the placement case).
        for (full, small, plates) in [(1, 0, 1), (2, 2, 3), (8, 0, 8)] {
            let dir = base.join(format!("{}-{plates}", who.replace(' ', "_")));
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join("in-plates.3mf");
            let bed = target.reach().size();
            let sum = bambu::export_plates(&file, pieces(&target, full, small), &target, bed, GAP)
                .unwrap();
            assert_eq!(sum.plates, plates, "{who}: fixture plate count");

            let (code, log) = run_bambu(&bin, &file, &dir);
            let tail: String = log.lines().rev().take(8).collect::<Vec<_>>().join("\n");
            assert_eq!(
                code,
                Some(0),
                "{who} {plates} plates: Bambu exit {code:?}\n{tail}"
            );
            assert!(
                log.contains(&format!("got plate count {plates}")),
                "{who} {plates} plates: Bambu didn't read {plates} plates\n{tail}"
            );
            let rt = dir.join("out/rt.3mf");
            assert_eq!(
                membership(&rt),
                membership(&file),
                "{who} {plates} plates: Bambu's re-bin moved a piece"
            );
            if let BambuTarget::Template(t) = &target {
                assert!(
                    log.contains(&format!("version {}", semver(&t.version))),
                    "{who}: Bambu didn't read the template's version {}",
                    t.version
                );
                assert!(
                    !log.contains("old 3mf version"),
                    "{who}: Bambu ran its old-file rewrites on a template file"
                );
            }
            eprintln!("ok: {who}, {plates} plate(s)");
        }
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// Bambu's system profiles: the user's OTA-refreshed copy when present (what the GUI actually reads),
/// and the app's bundled seed.
fn profile_roots(bin: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        let user = PathBuf::from(home).join("Library/Application Support/BambuStudio/system/BBL");
        if user.is_dir() {
            roots.push(user);
        }
    }
    // .../BambuStudio.app/Contents/MacOS/BambuStudio → .../Contents/Resources/profiles/BBL
    if let Some(contents) = bin.parent().and_then(Path::parent) {
        let seed = contents.join("Resources/profiles/BBL");
        if seed.is_dir() {
            roots.push(seed);
        }
    }
    roots
}

/// A profile by its `name`, with `inherits` merged in (child keys win).
fn profile(root: &Path, kind: &str, name: &str) -> Option<serde_json::Map<String, Value>> {
    let read = |n: &str| -> Option<serde_json::Map<String, Value>> {
        let direct = root.join(kind).join(format!("{n}.json"));
        let text = std::fs::read_to_string(direct).ok().or_else(|| {
            std::fs::read_dir(root.join(kind))
                .ok()?
                .flatten()
                .find_map(|e| {
                    let t = std::fs::read_to_string(e.path()).ok()?;
                    let v: Value = serde_json::from_str(&t).ok()?;
                    (v.get("name")?.as_str()? == n).then_some(t)
                })
        })?;
        serde_json::from_str::<Value>(&text)
            .ok()?
            .as_object()
            .cloned()
    };
    let mut merged = read(name)?;
    let mut parent = merged
        .get("inherits")
        .and_then(Value::as_str)
        .map(str::to_owned);
    while let Some(p) = parent.filter(|p| !p.is_empty()) {
        let up = read(&p)?;
        parent = up
            .get("inherits")
            .and_then(Value::as_str)
            .map(str::to_owned);
        for (k, v) in up {
            merged.entry(k).or_insert(v);
        }
    }
    Some(merged)
}

fn strs(o: &serde_json::Map<String, Value>, k: &str) -> Vec<String> {
    o.get(k)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// The bounding rectangle of Bambu `"XxY"` points.
fn rect(pts: &[&str]) -> Rect {
    let p: Vec<[f64; 2]> = pts
        .iter()
        .map(|s| {
            let (x, y) = s.trim().split_once('x').unwrap();
            [x.parse().unwrap(), y.parse().unwrap()]
        })
        .collect();
    let f = |i: usize, g: fn(f64, f64) -> f64, s: f64| p.iter().fold(s, |a, q| g(a, q[i]));
    Rect {
        min: [f(0, f64::min, f64::INFINITY), f(1, f64::min, f64::INFINITY)],
        max: [
            f(0, f64::max, f64::NEG_INFINITY),
            f(1, f64::max, f64::NEG_INFINITY),
        ],
    }
}

#[test]
#[ignore = "needs Bambu Studio; run with --ignored"]
fn printers_match_bambus_installed_profiles() {
    let Some(bin) = bambu_studio() else {
        eprintln!("skipping: Bambu Studio not found (set $BAMBU_STUDIO)");
        return;
    };
    let roots = profile_roots(&bin);
    assert!(
        !roots.is_empty(),
        "no Bambu profiles beside {}",
        bin.display()
    );
    for root in &roots {
        for (who, target) in targets() {
            let (model, printer_id, process_id, filaments, nozzles) = match &target {
                BambuTarget::Template(t) => (
                    t.printer_model.clone(),
                    t.printer_settings_id.clone(),
                    t.print_settings_id.clone(),
                    t.filament_settings_id.clone(),
                    t.nozzles,
                ),
                BambuTarget::PresetIds(p) => (
                    p.preset.model.clone(),
                    p.preset.printer_id.clone(),
                    p.preset.process_id.clone(),
                    p.preset.filaments.clone(),
                    p.preset.nozzles.len(),
                ),
            };
            let m = profile(root, "machine", &printer_id).unwrap_or_else(|| {
                panic!(
                    "{who}: no machine profile '{printer_id}' in {}",
                    root.display()
                )
            });
            let area: Vec<String> = strs(&m, "printable_area");
            let area = rect(&area.iter().map(String::as_str).collect::<Vec<_>>());
            assert_eq!(
                area.size(),
                target.plate(),
                "{who}: plate vs Bambu's printable_area"
            );
            assert_eq!(
                strs(&m, "nozzle_diameter").len(),
                nozzles,
                "{who}: nozzle count"
            );
            let model_of = m.get("printer_model").and_then(Value::as_str).unwrap_or("");
            assert_eq!(model_of, model, "{who}: printer_model");
            // Every nozzle's area: fab may pack only where they ALL reach.
            let mut shared = area;
            for poly in strs(&m, "extruder_printable_area") {
                let pts: Vec<&str> = poly.split(',').collect();
                shared = shared.intersect(&rect(&pts)).unwrap();
            }
            let r = target.reach();
            assert!(
                r.min[0] >= shared.min[0] - 1e-9
                    && r.min[1] >= shared.min[1] - 1e-9
                    && r.max[0] <= shared.max[0] + 1e-9
                    && r.max[1] <= shared.max[1] + 1e-9,
                "{who}: packs in {r:?}, outside the area every nozzle reaches {shared:?}"
            );
            // The process and filament presets exist, and Bambu lists this printer as compatible
            // (else the GUI silently swaps in another preset).
            let compatible = |kind: &str, name: &str| {
                let p = profile(root, kind, name).unwrap_or_else(|| {
                    panic!("{who}: no {kind} profile '{name}' in {}", root.display())
                });
                let list = strs(&p, "compatible_printers");
                assert!(
                    list.is_empty() || list.contains(&printer_id),
                    "{who}: {kind} '{name}' isn't compatible with '{printer_id}'"
                );
            };
            compatible("process", &process_id);
            for f in &filaments {
                compatible("filament", f);
            }
            eprintln!("ok: {who} against {}", root.display());
        }
    }
}
