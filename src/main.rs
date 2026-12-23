//! `fab` — a workflow layer around OpenSCAD.
//!
//! OpenSCAD is a great geometry engine with no workflow story; `fab` supplies the
//! lifecycle it lacks (render, slice, output, publish) and never reimplements the
//! geometry. Foundation: a CLI skeleton, a real `doctor` preflight, and the OpenSCAD
//! wrap (see [`openscad`]).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};

use fab_scad::openscad::{self, Openscad};
use fab_scad::{credentials, manifest, printers, project, slicing};

#[derive(Parser)]
#[command(
    name = "fab",
    version,
    about = "Workflow layer around OpenSCAD: render, slice, output, publish"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

/// The CLI face of [`fab_scad::gendiff::Surface`]. Separate so the library type carries no clap
/// derive — a lib that needs an arg parser to name its own inputs is a lib that cannot be called
/// from anything but this binary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, ValueEnum)]
enum GenSurface {
    /// OpenSCAD's builtins — reaches the dispatch machinery, never a transpiled native.
    #[default]
    Builtins,
    /// BOSL2's 1329 declared callables. Needs `libs/BOSL2`.
    Bosl2,
    /// MCAD's 39 — a library the emitter was never built against (AR.37). Needs `libs/MCAD`.
    Mcad,
}

impl From<GenSurface> for fab_scad::gendiff::Surface {
    fn from(g: GenSurface) -> Self {
        match g {
            GenSurface::Builtins => Self::Builtins,
            GenSurface::Bosl2 => Self::Bosl2,
            GenSurface::Mcad => Self::Mcad,
        }
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Environment preflight: OpenSCAD, Manifold, submodules, NAS, OPENSCADPATH.
    Doctor,
    /// SU.2 (sustainment): audit the intrinsic registry against a BOSL2 tree — per intrinsic +
    /// dep pin, does the library's definition still fingerprint-match the verified reference?
    /// Changed/Missing rows mean the intrinsic silently stops dispatching there (interpreted
    /// fallback — correct, just slow). Any non-matched row exits nonzero.
    Intrinsics {
        /// BOSL2 root (the directory holding std.scad). Default: the committed pin.
        #[arg(long, default_value = "libs/BOSL2")]
        bosl2: PathBuf,
        /// Emit the full matrix as JSON (the sustainment nightly's machine format).
        #[arg(long)]
        json: bool,
        /// Emit GitHub-flavored markdown (for `$GITHUB_STEP_SUMMARY` + the sustainment issue).
        #[arg(long, conflicts_with = "json")]
        md: bool,
    },
    /// AS.7 (sustainment): print the declared BUILTIN surface — the ONE declaration every consumer
    /// derives from. The sustainment nightly embeds this table in its report, so upstream ADDING a
    /// builtin becomes a diff against a list instead of a silent gap that surfaces years later as
    /// an `undef` in somebody's model.
    Builtins {
        /// Emit GitHub-flavored markdown (for `$GITHUB_STEP_SUMMARY` + the sustainment issue).
        #[arg(long)]
        md: bool,
    },
    /// SU.3 (sustainment): sweep upstream BOSL2's OWN corpus (tests/ assertions + examples/) through
    /// scad-rs at the COMMITTED pin and at a CANDIDATE checkout, and diff. The committed run is the
    /// baseline, so pre-existing failures never gate — the verdicts that exit nonzero are REGRESSIONS
    /// (passed committed, fails candidate) and NEW-FAILING (new upstream case we fail).
    CorpusDiff {
        /// The candidate BOSL2 checkout to evaluate (any path — staged under a `BOSL2` symlink
        /// automatically so `include <BOSL2/…>` resolves).
        #[arg(long)]
        candidate: PathBuf,
        /// The baseline BOSL2 tree (default: the committed pin).
        #[arg(long, default_value = "libs/BOSL2")]
        committed: PathBuf,
        /// Emit GitHub-flavored markdown (for `$GITHUB_STEP_SUMMARY` + the sustainment issue).
        #[arg(long)]
        md: bool,
    },
    /// SU.4 (sustainment): sweep an arbitrary MANIFEST of `.scad` files (one path per line) through
    /// scad-rs with crash isolation — the openscad-corpus lane. Eval-clean is the bar; the sweep is
    /// REPORT-ONLY (exit 0 regardless), because upstream's corpus carries no expectations we can
    /// hold ourselves to — the report is the signal.
    /// AJ.8: run generated programs through OUR engine AND the local OpenSCAD, diff echo output
    /// and compare wall time (startup-adjusted). Seed-deterministic — a divergent seed replays.
    GenDiff {
        /// How many seeds (0..N) to run.
        #[arg(long, default_value_t = 200)]
        seeds: u32,
        /// Per-program oracle timeout (seconds).
        #[arg(long, default_value_t = 20)]
        timeout: u64,
        /// Emit GitHub-flavored markdown.
        #[arg(long)]
        md: bool,
        /// Generate against a transpiled LIBRARY's declared callables instead of the builtins
        /// (AR.36) — the only lane that checks the TRANSPILER against OpenSCAD rather than against
        /// our own interpreter. Needs the matching submodule checked out.
        #[arg(long, value_enum, default_value_t = GenSurface::Builtins)]
        surface: GenSurface,
    },
    /// AO.4: the HEAVY perf lane — fab vs the OpenSCAD binary on programs big enough to time.
    /// `gen-diff`'s programs are deliberately cheap, so its oracle number is mostly process fork;
    /// this one dials complexity up until rendering dominates. Budgeted in WALL CLOCK, not seeds,
    /// because a heavy seed's cost varies by orders of magnitude.
    GenPerf {
        /// Complexity dials to sweep, comma-separated — several give AO.7's SCALING CURVE, which is
        /// the part a single median can't show. The budget splits evenly between them.
        #[arg(long, default_value = "4")]
        dials: String,
        /// Total wall-clock budget for the lane (seconds).
        #[arg(long, default_value_t = 300)]
        budget: u64,
        /// Per-program oracle timeout (seconds) — half the blowup guard.
        #[arg(long, default_value_t = 60)]
        timeout: u64,
        /// Our side's eval-step budget — the other half. 0 means unlimited.
        #[arg(long, default_value_t = 0)]
        eval_budget: u64,
        /// Emit GitHub-flavored markdown.
        #[arg(long)]
        md: bool,
    },
    ScadSweep {
        /// Manifest file: one `.scad` path per line (`#` comments + blanks skipped).
        #[arg(long)]
        manifest: PathBuf,
        /// An openscad checkout root (AE.1): failures upstream's own harness expects (golden
        /// `tests/regression/echo` errors, `FAILING_FILES`, `templates/`) report as upstream-parity
        /// instead of genuine. Omit to report every failure raw.
        #[arg(long)]
        upstream: Option<PathBuf>,
        /// Emit GitHub-flavored markdown (for `$GITHUB_STEP_SUMMARY` + the sustainment issue).
        #[arg(long)]
        md: bool,
    },
    /// Set the active project (or show it with no arg) so later commands need no name.
    Focus { project: Option<String> },
    /// Scaffold a new project (minimal manifest + starter scad) and focus it.
    New { name: String },
    /// Plan how to fit a part on the printer bed: orient/rotate, or (last resort) cut.
    Plan {
        /// Part bounding box as WxHxD in mm, e.g. 400x200x150.
        #[arg(long)]
        size: String,
        /// Printer name from printers.toml (default: the one flagged `default`).
        #[arg(long)]
        printer: Option<String>,
    },
    /// Emit + render a printable tolerance-test coupon (a joint swept across slop values).
    Coupon {
        /// Feature to test: "pin" (dowel socket) or "insert" (heat-set pocket).
        #[arg(long = "type", default_value = "pin")]
        kind: String,
        /// Screw size for insert pockets (M3/M4/M5).
        #[arg(long, default_value = "M3")]
        screw: String,
        /// Dowel diameter for pin sockets, in mm.
        #[arg(long, default_value_t = 6.0)]
        d: f64,
        /// Comma-separated slop values in mm.
        #[arg(long, default_value = "0,0.05,0.1,0.15,0.2,0.25")]
        slops: String,
        /// Output .scad path (default: ./coupon-<type>.scad).
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Slice a part per its project.toml [slicing] spec: freeze the source, apply cuts +
    /// connectors, render the pieces. The headless half of the GUI (5.2).
    Slice {
        /// The part .scad to slice (its project.toml [slicing] is consumed).
        target: PathBuf,
        /// Fan pieces out along each cut axis by this much, mm (0 = assembled in place).
        #[arg(long, default_value_t = 0.0)]
        spread: f64,
        /// Output STL (default: <dir>/out/<stem>-sliced.stl).
        #[arg(long)]
        out: Option<PathBuf>,
        /// Export a multi-object 3mf, pieces bin-packed onto the printer bed, instead of a merged STL.
        #[arg(long = "3mf")]
        threemf: bool,
        /// Printer whose bed the --3mf plate targets (default: [slicing].printer, else printers.toml's default).
        #[arg(long)]
        printer: Option<String>,
        /// Gap between pieces bin-packed on the --3mf plate, mm.
        #[arg(long, default_value_t = 5.0)]
        gap: f64,
    },
    /// Make a printable Bambu multi-plate project from a model in ONE shot: render, auto-slice,
    /// auto-connect, orient, pack, export. The headless twin of the GUI's auto-open (Track C 14.3).
    Make {
        /// The model .scad to make printable.
        target: PathBuf,
        /// Printer name from printers.toml (default: the one flagged `default`).
        #[arg(long)]
        printer: Option<String>,
        /// Output .3mf (default: <model>-plates.3mf next to the model).
        #[arg(long, short)]
        out: Option<PathBuf>,
        /// Spacing between packed pieces on a plate, mm.
        #[arg(long, default_value_t = 5.0)]
        gap: f64,
    },
    /// Render a .scad to geometry (+ optional PNG thumbnail), or smoke-render a whole tree with --all.
    Render {
        /// A .scad file to render; with --all, a directory to sweep (default: the workspace root).
        target: Option<PathBuf>,
        /// Smoke-render EVERY .scad under `target` in parallel — pass iff it renders to faces > 0 —
        /// and print a pass/fail summary. The correctness sweep (6.8); needs no manifests.
        #[arg(long)]
        all: bool,
        /// With --all, ignore the incremental cache and re-render every model.
        #[arg(long)]
        force: bool,
        /// Also write an auto-framed PNG thumbnail next to the output.
        #[arg(long)]
        png: bool,
        /// Output path (default: <dir>/out/<stem>.stl).
        #[arg(long)]
        out: Option<PathBuf>,
        /// Geometry engine: `openscad` (the trusted oracle, default) or `scad-rs` (OUR pure-Rust evaluator +
        /// Manifold kernel — dogfooding). `--engine scad-rs` never touches the OpenSCAD binary.
        #[arg(long, value_enum, default_value_t = Engine::Openscad)]
        engine: Engine,
        /// With `--engine scad-rs`, ALSO render through OpenSCAD and report the boolean-residual/genus
        /// divergence — so every real dogfood render doubles as a differential datapoint against the oracle.
        #[arg(long)]
        check: bool,
        /// Kill each render after this many seconds.
        #[arg(long, default_value_t = 120)]
        timeout: u64,
    },
    /// Publish a model to hotchkiss.io: render a cover + a low-`$fn` preview mesh + the full STL,
    /// upload them, and create/update the project page (Phase 15). Auth with an `hio_` API key.
    Publish {
        /// The model .scad to publish (its project.toml [project]/[publish] is consumed).
        target: PathBuf,
        /// hotchkiss.io base URL (default: $HIO_URL, else https://hotchkiss.io).
        #[arg(long)]
        url: Option<String>,
        /// API key `hio_…` (default: $HIO_API_KEY).
        #[arg(long)]
        api_key: Option<String>,
    },
    /// Pack a project DIRECTORY into a `.scadproj` — the portable multi-file unit the web app opens like a
    /// folder. It's just a stored zip; rename it to `.zip` to peek inside.
    Pack {
        /// The project directory to pack (its `.scad` files + assets).
        dir: PathBuf,
        /// Output `.scadproj` (default: `<dirname>.scadproj`).
        #[arg(long, short)]
        out: Option<PathBuf>,
        /// The entry `.scad` to render, relative to <dir> (default: the lone `.scad`).
        #[arg(long)]
        entry: Option<String>,
        /// Project title for publish (default: the directory name).
        #[arg(long)]
        title: Option<String>,
    },
    /// Unpack a `.scadproj` back into a directory (it's just a zip).
    Unpack {
        /// The `.scadproj` to unpack.
        file: PathBuf,
        /// Output directory (default: the archive's stem).
        #[arg(long, short)]
        out: Option<PathBuf>,
    },
    /// Render a `.scadproj`'s entry `.scad` to an STL — project-local includes resolve from the archive,
    /// workspace libraries (BOSL2 …) from the fab tree.
    Open {
        /// The `.scadproj` to render.
        file: PathBuf,
        /// Output STL (default: `<stem>.stl`).
        #[arg(long, short)]
        out: Option<PathBuf>,
    },
}

/// Parse `--dials 1,2,4,8` — every entry must be a positive integer, so a typo fails LOUD instead of
/// silently sweeping a shorter curve than asked for.
fn parse_dials(s: &str) -> Result<Vec<u32>> {
    let dials: Vec<u32> = s
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| {
            p.parse::<u32>()
                .map_err(|_| anyhow::anyhow!("--dials: `{p}` is not a positive integer"))
        })
        .collect::<Result<_>>()?;
    anyhow::ensure!(!dials.is_empty(), "--dials: no dials given");
    Ok(dials)
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Commands::Doctor => doctor(),
        Commands::Intrinsics { bosl2, json, md } => intrinsics_cmd(&bosl2, json, md),
        Commands::Builtins { md } => builtins_cmd(md),
        Commands::CorpusDiff {
            candidate,
            committed,
            md,
        } => corpus_diff_cmd(&candidate, &committed, md),
        Commands::GenDiff {
            seeds,
            timeout,
            md,
            surface,
        } => fab_scad::gendiff::run_surface(seeds, timeout, md, surface.into()),
        Commands::GenPerf {
            dials,
            budget,
            timeout,
            eval_budget,
            md,
        } => fab_scad::genperf::run(
            &parse_dials(&dials)?,
            std::time::Duration::from_secs(budget),
            std::time::Duration::from_secs(timeout),
            (eval_budget > 0).then_some(eval_budget),
            md,
        ),
        Commands::ScadSweep {
            manifest,
            upstream,
            md,
        } => scad_sweep_cmd(&manifest, upstream.as_deref(), md),
        Commands::Focus { project } => project::focus_cmd(&require_root()?, project),
        Commands::New { name } => project::new_cmd(&require_root()?, &name),
        Commands::Plan { size, printer } => plan_cmd(&size, printer),
        Commands::Coupon {
            kind,
            screw,
            d,
            slops,
            out,
        } => coupon_cmd(&kind, &screw, d, &slops, out),
        Commands::Slice {
            target,
            spread,
            out,
            threemf,
            printer,
            gap,
        } => slice_cmd(&target, spread, out, threemf, printer, gap),
        Commands::Make {
            target,
            printer,
            out,
            gap,
        } => make_cmd(&target, printer, out, gap),
        Commands::Render {
            target,
            all,
            force,
            png,
            out,
            engine,
            check,
            timeout,
        } => {
            if all {
                render_all_cmd(target, timeout, force)
            } else if let Some(target) = target {
                match engine {
                    Engine::Openscad => render_cmd(&target, out, png, timeout),
                    Engine::ScadRs => render_scadrs_cmd(&target, out, check, timeout),
                }
            } else {
                render_focus_cmd(png, timeout) // no target → the focused project's parts (6.9)
            }
        }
        Commands::Publish {
            target,
            url,
            api_key,
        } => publish_cmd(&target, url, api_key),
        Commands::Pack {
            dir,
            out,
            entry,
            title,
        } => pack_cmd(&dir, out, entry, title),
        Commands::Unpack { file, out } => unpack_cmd(&file, out),
        Commands::Open { file, out } => open_cmd(&file, out),
    }
}

fn plan_cmd(size_str: &str, printer: Option<String>) -> Result<()> {
    use printers::Outcome;
    let size = parse_size(size_str)?;
    let pr = printers::resolve_toml(printers_toml().as_deref(), printer.as_deref())?;
    let plan = printers::plan(size, pr.bed);

    let f = |x: f64| {
        if x.fract() == 0.0 {
            format!("{}", x as i64)
        } else {
            format!("{x:.1}")
        }
    };
    println!(
        "printer {} (from {})  bed {} × {} × {} mm",
        pr.name,
        pr.source,
        f(pr.bed[0]),
        f(pr.bed[1]),
        f(pr.bed[2])
    );
    println!(
        "part    {} × {} × {} mm",
        f(size[0]),
        f(size[1]),
        f(size[2])
    );
    match &plan.outcome {
        Outcome::FitsAsIs { up } => {
            println!("→ fits whole ({} up); no cuts", printers::axis_name(*up));
        }
        Outcome::FitsRotated { up, degrees } => {
            println!(
                "→ fits whole, rotate {degrees:.1}° in XY ({} up); no cuts",
                printers::axis_name(*up)
            );
        }
        Outcome::NeedsCuts {
            oriented,
            cuts,
            pieces,
        } => {
            println!(
                "→ {pieces} pieces; orient [{} × {} × {}] mm on the bed:",
                f(oriented[0]),
                f(oriented[1]),
                f(oriented[2])
            );
            for c in cuts {
                let pos: Vec<String> = c.positions.iter().map(|p| f(*p)).collect();
                println!(
                    "   {} cut(s) on {} → slice(cuts=[{}], axis={})",
                    c.count,
                    c.axis,
                    pos.join(", "),
                    printers::slice_axis(c.axis)
                );
            }
        }
    }
    Ok(())
}

fn parse_size(s: &str) -> Result<[f64; 3]> {
    let parts: Vec<f64> = s
        .split(['x', 'X', '*'])
        .map(|p| p.trim().parse::<f64>())
        .collect::<std::result::Result<_, _>>()
        .map_err(|e| anyhow::anyhow!("bad --size '{s}': {e} (want WxHxD, e.g. 400x200x150)"))?;
    match parts[..] {
        [x, y, z] => Ok([x, y, z]),
        _ => bail!("--size must be three numbers WxHxD, got '{s}'"),
    }
}

fn coupon_cmd(
    kind: &str,
    screw: &str,
    d: f64,
    slops_str: &str,
    out: Option<PathBuf>,
) -> Result<()> {
    if kind != "pin" && kind != "insert" {
        bail!("--type must be 'pin' or 'insert', got '{kind}'");
    }
    let root = require_root()?;
    let slops = parse_slops(slops_str)?;
    let list = slops
        .iter()
        .map(|s| format!("{s}"))
        .collect::<Vec<_>>()
        .join(", ");
    let driver = format!(
        "include <coupon.scad>\nslop_coupon(type = \"{kind}\", d = {d}, screw = \"{screw}\", slops = [{list}]);\n"
    );
    let scad = out.unwrap_or_else(|| PathBuf::from(format!("coupon-{kind}.scad")));
    std::fs::write(&scad, driver).with_context(|| format!("writing {}", scad.display()))?;
    println!("wrote {}", scad.display());

    let stl = scad.with_extension("stl");
    println!("render {} -> {}", scad.display(), stl.display());
    // Render the driver through fab's OWN kernel (W.3.30) — no OpenSCAD, no PNG thumbnail (the kernel has
    // no headless image renderer). `<coupon.scad>` resolves against the workspace libs via `root`.
    #[cfg(feature = "kernel")]
    {
        let root_str = root.to_string_lossy().into_owned();
        let solid = fab_scad::geomsvc::render_source_to_solid(
            &fab_scad::geomsg::Source::Path(scad.to_string_lossy().into_owned()),
            Some(&root_str),
        )?;
        solid
            .write_stl(&stl)
            .with_context(|| format!("writing {}", stl.display()))?;
        println!("  -> {}", stl.display());
        Ok(())
    }
    #[cfg(not(feature = "kernel"))]
    {
        let _ = (root, stl);
        bail!("fab coupon needs the `kernel` feature (built without it)");
    }
}

fn parse_slops(s: &str) -> Result<Vec<f64>> {
    let v: Vec<f64> = s
        .split(',')
        .map(|p| p.trim().parse::<f64>())
        .collect::<std::result::Result<_, _>>()
        .map_err(|e| anyhow::anyhow!("bad --slops '{s}': {e}"))?;
    if v.is_empty() {
        bail!("--slops needs at least one value");
    }
    Ok(v)
}

#[cfg(feature = "kernel")]
fn publish_cmd(target: &Path, url: Option<String>, api_key: Option<String>) -> Result<()> {
    use fab_scad::geomsg::{Quality, Request, Response, Source};
    use fab_scad::geomsvc::{SolidStore, handle_with_store};

    if !target.exists() {
        bail!("no such file: {}", target.display());
    }
    let m = manifest::Manifest::load(&find_manifest(target)?)?;
    let title = m
        .project
        .title
        .clone()
        .unwrap_or_else(|| m.project.name.clone());
    let description = m.publish.map(|p| p.description).unwrap_or_default();

    // --api-key/--url flags win; else resolve env-then-saved-file (W.3.27) — the same store the GUI
    // Settings screen writes, so a key saved there also unblocks the CLI.
    let resolved = credentials::resolve();
    let key = api_key.or(resolved.api_key).context(
        "no API key — pass --api-key, set HIO_API_KEY, or save one in fab-gui Settings (credentials.toml)",
    )?;
    let base = url.unwrap_or(resolved.url);

    let root = find_root().map(|r| r.to_string_lossy().into_owned());
    let stem = target
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "part".into());
    let out = target
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("out")
        .join("publish");
    std::fs::create_dir_all(&out)?;

    println!(
        "publishing {} to {base}… (kernel render → mesh variants)",
        target.display()
    );

    // W.3.28: render the mesh variants through fab's OWN geometry service — the SAME `handle_with_store`
    // the GUI's pool drives — NOT external OpenSCAD. `fab publish` no longer needs `openscad` on PATH.
    let mut store = SolidStore::new(0);
    let id = match handle_with_store(
        &mut store,
        Request::RenderWhole {
            source: Source::Path(target.to_string_lossy().into_owned()),
            root,
            preview: false,
            quality: Quality::Final,
        },
    ) {
        Response::Rendered { id, .. } => id,
        // W.3.37: surface the failing user line when the eval error mapped to one.
        Response::Failed { error, line } => {
            let at = line.map(|l| format!("line {l}: ")).unwrap_or_default();
            bail!("render failed: {at}{error}")
        }
        _ => bail!("render: unexpected service response"),
    };
    let (low_b, high_b, ext) = match handle_with_store(
        &mut store,
        Request::SaveMeshes {
            base: id,
            budget: None,
        },
    ) {
        Response::SavedMeshes { low, high, ext } => (low, high, ext),
        Response::Failed { error, .. } => bail!("mesh export failed: {error}"),
        _ => bail!("save-meshes: unexpected service response"),
    };
    let low = out.join(format!("{stem}-preview.{ext}"));
    let high = out.join(format!("{stem}.{ext}"));
    std::fs::write(&low, low_b)?;
    std::fs::write(&high, high_b)?;

    let mut downloads = Vec::new();
    // The printable plate .3mf, if `fab make` left one beside the source (best-effort standalone
    // download). An empty one is skipped and said so (TH.7).
    let plates = fab_scad::publish::plates_beside(target).unwrap_or_else(|skipped| {
        eprintln!("  {skipped}");
        None
    });
    if let Some(plates) = &plates {
        downloads.push(fab_scad::publish::Media {
            path: plates,
            title: format!("{title} — print plates (.3mf)"),
        });
    }

    // Coverless from the CLI — there's no 3D view to capture (the GUI Publish button supplies one). The
    // `.scad` source rides the model item (a variant) so the embed offers "Open in the slicer".
    let page_url = fab_scad::publish::upload_model(
        &base,
        &key,
        &title,
        &description,
        None,
        &[&low, &high],
        Some(target),
        downloads,
    )?;
    println!("published → {page_url}");
    Ok(())
}

#[cfg(not(feature = "kernel"))]
fn publish_cmd(_: &Path, _: Option<String>, _: Option<String>) -> Result<()> {
    bail!("fab publish needs the `kernel` feature (built without it)")
}

#[cfg(feature = "kernel")]
fn make_cmd(target: &Path, printer: Option<String>, out: Option<PathBuf>, gap: f64) -> Result<()> {
    if !target.exists() {
        bail!("no such file: {}", target.display());
    }
    // TH.5: a found printers.toml picks the printer, else the built-in default (H2C). The root is only
    // for library paths now, so `fab make` works outside a fab-scad tree on a library-free model.
    let root = find_root();
    let pr = printers::resolve_toml(printers_toml().as_deref(), printer.as_deref())?;
    let bambu = pr.bambu()?;
    let stem = target
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "part".into());
    let out_3mf = out.unwrap_or_else(|| target.with_file_name(format!("{stem}-plates.3mf")));
    let f = |x: f64| {
        if x.fract() == 0.0 {
            format!("{}", x as i64)
        } else {
            format!("{x:.1}")
        }
    };
    println!(
        "make {} on {} from {} ({} × {} × {} mm bed)",
        target.display(),
        pr.name,
        pr.source,
        f(pr.bed[0]),
        f(pr.bed[1]),
        f(pr.bed[2])
    );
    let root_str = root.map(|r| r.to_string_lossy().into_owned());
    let sum = fab_scad::auto::make(
        target,
        root_str.as_deref(),
        fab_lang::Dims::from_array(pr.bed),
        bambu,
        &out_3mf,
        gap,
    )?;
    println!(
        "  -> {} piece(s) on {} plate(s) ({:.0}% full) -> {}",
        sum.pieces,
        sum.plates,
        sum.fill * 100.0,
        out_3mf.display()
    );
    Ok(())
}

#[cfg(not(feature = "kernel"))]
fn make_cmd(_: &Path, _: Option<String>, _: Option<PathBuf>, _: f64) -> Result<()> {
    bail!("fab make needs the `kernel` feature (built without it)")
}

#[allow(clippy::too_many_arguments)] // a CLI verb — every arg is a distinct user-facing flag
fn slice_cmd(
    target: &Path,
    spread: f64,
    out: Option<PathBuf>,
    threemf: bool,
    printer: Option<String>,
    gap: f64,
) -> Result<()> {
    if !target.exists() {
        bail!("no such file: {}", target.display());
    }
    let root = find_root();
    let manifest_path = find_manifest(target)?;
    let m = manifest::Manifest::load(&manifest_path)?;
    let spec = m
        .slicing
        .as_ref()
        .with_context(|| format!("no [slicing] spec in {}", manifest_path.display()))?;

    // U.3.14 Phase E — the --3mf plate targets a printer: --printer > [slicing].printer > printers.toml's
    // default > the built-in default (TH.5). `None` = STL output (no bed). Resolved once here; the kernel
    // slice paths pack onto it.
    let printer_target = if threemf {
        let pr = printers::resolve_toml(
            printers_toml().as_deref(),
            printer.as_deref().or(spec.printer.as_deref()),
        )?;
        println!(
            "  printer {} from {} ({:.0}×{:.0}mm bed)",
            pr.name, pr.source, pr.bed[0], pr.bed[1]
        );
        pr.bambu()?;
        Some(pr)
    } else {
        None
    };
    let plate = match &printer_target {
        Some(pr) => Some((pr.bambu()?, [pr.bed[0], pr.bed[1]], gap)),
        None => None,
    };

    // U.3.14 Phase D — per-part slicing. A `[[slicing.part]]` spec addresses each `build_geo_parts`
    // part individually; it XORs with the flat whole-model `[slicing]` (a spec carrying BOTH is
    // ambiguous). It's the in-process kernel path — the split needs the evaluated tree, not one
    // OpenSCAD-rendered whole mesh — so route here BEFORE discovering OpenSCAD (per-part needs none).
    if !spec.parts.is_empty() {
        let has_flat =
            !spec.cut.is_empty() || !spec.connector.is_empty() || !spec.orient.is_empty();
        if has_flat {
            bail!(
                "slicing spec in {} mixes flat [slicing] cuts and [[slicing.part]] blocks — use one",
                manifest_path.display()
            );
        }
        #[cfg(all(feature = "kernel", feature = "native"))]
        {
            let outdir = target
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("out");
            println!(
                "slice {} (per-part -> {})",
                target.display(),
                if threemf { "3mf" } else { "stl" }
            );
            let produced =
                slicing::slice_model_parts(target, &scadrs_libs(), spec, spread, &outdir, plate)?;
            let final_out = match out {
                Some(o) => {
                    std::fs::copy(&produced, &o)
                        .with_context(|| format!("writing {}", o.display()))?;
                    o
                }
                None => produced,
            };
            println!("  -> {}", final_out.display());
            return Ok(());
        }
        #[cfg(not(all(feature = "kernel", feature = "native")))]
        bail!("per-part slicing ([[slicing.part]]) needs the `kernel` feature (built without it)");
    }

    // The one and only flat-spec slice path (W.3.30 retired the OpenSCAD scad-driver): fab's kernel renders
    // the base AND slices in-process — no OpenSCAD. `plate` (from --3mf) bin-packs onto the bed; otherwise
    // a merged STL fanned by `spread`.
    #[cfg(feature = "kernel")]
    {
        let outdir = target
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("out");
        println!(
            "slice {} -> {}",
            target.display(),
            if threemf { "3mf" } else { "stl" }
        );
        let root_str = root.as_ref().map(|r| r.to_string_lossy().into_owned());
        let produced =
            slicing::slice_part_kernel(target, root_str.as_deref(), spec, spread, &outdir, plate)?;
        let final_out = match out {
            Some(o) => {
                std::fs::copy(&produced, &o).with_context(|| format!("writing {}", o.display()))?;
                o
            }
            None => produced,
        };
        println!("  -> {}", final_out.display());
        Ok(())
    }
    #[cfg(not(feature = "kernel"))]
    {
        let _ = (spread, out, threemf, plate, spec);
        bail!("fab slice needs the `kernel` feature (built without it)");
    }
}

/// Walk up from a target file to the nearest `project.toml`.
fn find_manifest(target: &Path) -> Result<PathBuf> {
    let abs = target
        .canonicalize()
        .with_context(|| format!("resolving {}", target.display()))?;
    let mut dir = abs.parent();
    while let Some(d) = dir {
        let m = d.join("project.toml");
        if m.exists() {
            return Ok(m);
        }
        dir = d.parent();
    }
    bail!("no project.toml found above {}", target.display());
}

/// Which geometry engine `fab render` uses. OpenSCAD is the default + the trusted oracle; scad-rs is our own
/// evaluator, exposed here for DOGFOODING (Q.1) — run real parts through our pipeline to generate the real
/// usage samples the perf tier (N/O/P) should be cut from, not a fixed model set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, ValueEnum)]
enum Engine {
    /// The OpenSCAD binary (the oracle; the default).
    #[default]
    Openscad,
    /// scad-rs — our pure-Rust evaluator + Manifold kernel, no OpenSCAD.
    #[value(name = "scad-rs")]
    ScadRs,
}

/// The library search path scad-rs's loader resolves `<lib.scad>` against — the workspace `libs/` (BOSL2) +
/// `scad-lib`, mirroring the `OPENSCADPATH` fab injects for the oracle (so `<BOSL2/std.scad>` /
/// `<connectors.scad>` resolve identically). Same-dir includes resolve against the target's own parent inside
/// the loader, so they need no entry here.
fn scadrs_libs() -> Vec<PathBuf> {
    find_root().map_or_else(Vec::new, |root| {
        vec![root.join("libs"), root.join("scad-lib")]
    })
}

/// Print an evaluation console to stderr, one line per message (`ECHO:` / `WARNING:` / `ERROR:`).
fn print_console(console: &[fab_lang::Message]) {
    for message in console {
        eprintln!("{}", message.render());
    }
}

/// `fab render --engine scad-rs` (Q.1 dogfooding) — render a `.scad` through OUR pipeline (fab-lang eval →
/// Manifold kernel → STL), never the OpenSCAD binary. With `--check`, ALSO render through OpenSCAD and report
/// the boolean-residual/genus divergence, so a real print doubles as a differential sample. Set
/// `FAB_EVAL_CACHE=1` to exercise the eval-memo cache (N.2c) on real work.
fn render_scadrs_cmd(
    target: &Path,
    out: Option<PathBuf>,
    check: bool,
    _timeout_secs: u64,
) -> Result<()> {
    use fab_scad::backend::{ManifoldBackend, build_geo};
    if !target.exists() {
        bail!("no such file: {}", target.display());
    }
    let libs = scadrs_libs();
    let stl = out.unwrap_or_else(|| default_out(target, "stl"));

    // Timed in TWO halves, because "how long did it take" is the less useful question. EVAL is the
    // language tier — the interpreter, the intrinsics, and whatever replaces them; GEOMETRY is the
    // Manifold kernel, which is broadly the same algorithm OpenSCAD runs. Only the eval half is
    // addressable by a transpiler (AR), so the split IS that bet's ceiling: a model that is 90%
    // kernel cannot be rescued by compiling its language tier, however fast the compiler.
    let start = std::time::Instant::now();
    // The console goes to stderr whichever way the run ends, as the OpenSCAD binary prints it. A
    // statement-position `assert` is an `ERROR:` line on a run that still SUCCEEDS with the geometry
    // built before it (L.5.8), so dropping the console made that case a clean exit with a short part
    // and nothing on either stream.
    let run =
        fab_scad::import::resolve_geometry_file_full(target, &libs, fab_lang::Config::from_env());
    let eval_ms = start.elapsed().as_millis();
    let tree = match run {
        Ok((tree, console)) => {
            print_console(&console);
            tree
        }
        Err(failure) => {
            print_console(&failure.messages);
            return Err(anyhow::Error::new(failure.error)
                .context(format!("scad-rs eval of {}", target.display())));
        }
    };
    let build_start = std::time::Instant::now();
    let solid = build_geo(&tree, &ManifoldBackend)
        .filter(|s| !s.is_empty())
        .with_context(|| {
            format!(
                "scad-rs rendered EMPTY geometry (no faces) for {}",
                target.display()
            )
        })?;
    let geo_ms = build_start.elapsed().as_millis();
    let ms = start.elapsed().as_millis();
    // Honour the requested EXTENSION (SY.1). This used to hardcode STL, so `--out x.3mf` wrote STL
    // bytes into a 3mf-named file — and since `--engine openscad` is the default, the only way anyone
    // ever got a `.3mf` out of `fab render` was the ORACLE writing it. That made "compare fab's colors
    // against OpenSCAD's" quietly impossible from the CLI: the obvious command compares the oracle
    // with itself and always agrees. STL carries no color at all, so this is the only route to seeing
    // what our own kernel actually assigns.
    let bytes = match stl.extension().and_then(|e| e.to_str()) {
        Some(e) if e.eq_ignore_ascii_case("3mf") => solid.to_3mf_bytes(),
        _ => solid.to_stl_bytes(),
    };
    std::fs::write(&stl, bytes).with_context(|| format!("writing {}", stl.display()))?;
    #[allow(
        clippy::cast_precision_loss,
        reason = "a percentage of a millisecond count; precision past 1% is noise"
    )]
    let eval_pct = if ms == 0 {
        0.0
    } else {
        eval_ms as f64 / ms as f64 * 100.0
    };
    println!(
        "scad-rs  {} -> {}  (vol {:.3}, genus {}, {ms} ms = {eval_ms} eval + {geo_ms} geo, {eval_pct:.0}% eval)",
        target.display(),
        stl.display(),
        solid.volume(),
        solid.genus(),
    );

    if check {
        // Reuse the differential: renders BOTH engines to `Solid` and agrees-or-explains (boolean residual +
        // genus). A real render is now a correctness datapoint against the oracle.
        match fab_scad::differ::diff_files(target, &libs) {
            Ok(()) => println!("check    AGREES with OpenSCAD (within residual tolerance)"),
            Err(detail) => println!("check    DIVERGES vs OpenSCAD: {detail}"),
        }
    }
    Ok(())
}

fn render_cmd(target: &Path, out: Option<PathBuf>, png: bool, timeout_secs: u64) -> Result<()> {
    if !target.exists() {
        bail!("no such file: {}", target.display());
    }
    let root = find_root();
    let oscad = Openscad::discover(root.as_deref())?;
    let timeout = Duration::from_secs(timeout_secs);

    let stl = out.unwrap_or_else(|| default_out(target, "stl"));
    println!("render {} -> {}", target.display(), stl.display());
    let r = oscad.render(target, &stl, timeout)?;
    print_report(&r);

    if png {
        let thumb = stl.with_extension("png");
        println!("thumb  {} -> {}", target.display(), thumb.display());
        let t = oscad.thumbnail(target, &thumb, (512, 512), timeout)?;
        print_report(&t);
    }

    if !r.ok {
        bail!("render failed");
    }
    Ok(())
}

/// `fab render --all [PATH]` (6.8) — the correctness sweep: find every renderable `.scad` under
/// `path` (or the workspace root), smoke-render them in parallel, and print a pass/fail summary.
/// Exits non-zero if any model fails, so it drops straight into CI or a pre-refactor baseline.
fn render_all_cmd(path: Option<PathBuf>, timeout_secs: u64, force: bool) -> Result<()> {
    use fab_scad::{deps, smoke};
    use rayon::prelude::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let root = find_root();
    // Sweep the given path, else the workspace root, else the current dir.
    let sweep = path
        .or_else(|| root.clone())
        .unwrap_or_else(|| PathBuf::from("."));
    let files = smoke::scad_files(&sweep);
    if files.is_empty() {
        println!("no renderable .scad under {}", sweep.display());
        return Ok(());
    }
    let oscad = Openscad::discover(root.as_deref())?;
    let tmp = std::env::temp_dir();
    let timeout = Duration::from_secs(timeout_secs);
    let total = files.len();

    // Incremental (6.2): key each file's cache entry on the content-hash of its include closure,
    // resolved against the workspace OPENSCADPATH. Same hash + a prior pass ⇒ skip the render.
    let search: Vec<PathBuf> = root
        .as_ref()
        .map(|r| vec![r.join("libs"), r.join("scad-lib")])
        .unwrap_or_default();
    let version = oscad.tool_version().unwrap_or_default();
    let cache_dir = root.clone().unwrap_or_else(|| sweep.clone());
    let cache_path = cache_dir.join(".fab/smoke-cache");
    let cache = if force {
        smoke::SweepCache::empty()
    } else {
        smoke::SweepCache::load(&cache_path, &version)
    };
    println!(
        "smoke-rendering {total} .scad under {} ...",
        sweep.display()
    );

    // Parallel across the rayon pool; a running counter to stderr so a long sweep isn't silent.
    let done = AtomicUsize::new(0);
    let mut results: Vec<(smoke::Smoke, u64)> = files
        .par_iter()
        .map(|f| {
            let hash = deps::content_hash(f, &search);
            let s = match cache.hit(f, hash) {
                Some(faces) => smoke::Smoke {
                    input: f.clone(),
                    pass: true,
                    faces,
                    duration: Duration::ZERO,
                    detail: "cached".into(),
                },
                None => smoke::smoke(&oscad, f, &tmp, timeout),
            };
            let n = done.fetch_add(1, Ordering::Relaxed) + 1;
            eprint!("\r  {n}/{total} checked");
            (s, hash)
        })
        .collect();
    eprintln!();
    results.sort_by(|a, b| a.0.input.cmp(&b.0.input));

    let rel = |p: &Path| p.strip_prefix(&sweep).unwrap_or(p).display().to_string();
    let (mut passed, mut cached) = (0, 0);
    let mut passing = Vec::new();
    for (s, hash) in &results {
        if s.pass {
            passed += 1;
            passing.push((s.input.clone(), *hash, s.faces));
            if s.detail == "cached" {
                cached += 1;
                println!("  ok    {} ({} faces, cached)", rel(&s.input), s.faces);
            } else {
                println!(
                    "  ok    {} ({} faces, {:.1}s)",
                    rel(&s.input),
                    s.faces,
                    s.duration.as_secs_f64()
                );
            }
        } else {
            println!("  FAIL  {} — {}", rel(&s.input), s.detail);
        }
    }
    // Persist the passing set so the next sweep skips the unchanged ones. Failures are omitted, so
    // they always re-run. Best-effort — a cache we can't write just means no speedup next time.
    let _ = smoke::SweepCache::save(&cache_path, &version, &passing);

    let failed = total - passed;
    let tail = if failed > 0 {
        format!(", {failed} FAILED")
    } else {
        String::new()
    };
    let cache_note = if cached > 0 {
        format!(" ({cached} cached)")
    } else {
        String::new()
    };
    println!("\n{passed}/{total} passed{tail}{cache_note}");
    if failed > 0 {
        bail!("{failed} model(s) failed to render");
    }
    Ok(())
}

/// `fab render` with no target (6.9): render every `[[part]]` of the FOCUSED project. Paths resolve
/// against the project dir (`src = "src/foo.scad"`), outputs land in `renders/` unless `out` overrides.
/// The zero-argument entry point — `fab focus <name>` once, then just `fab render`.
fn render_focus_cmd(png: bool, timeout_secs: u64) -> Result<()> {
    let root = require_root()?;
    let name = project::read_focus(&root)
        .context("no focused project — run `fab focus <name>`, or pass a .scad target / --all")?;
    let pdir = project::project_dir(&root, &name);
    let manifest = manifest::Manifest::load(&pdir.join("project.toml"))?;
    if manifest.part.is_empty() {
        bail!("project '{name}' has no [[part]] entries to render");
    }
    let oscad = Openscad::discover(Some(&root))?;
    let timeout = Duration::from_secs(timeout_secs);
    let total = manifest.part.len();
    println!("render project '{name}' — {total} part(s)");

    let mut failed = 0;
    for (i, part) in manifest.part.iter().enumerate() {
        let src = pdir.join(&part.src);
        let stem = src
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "part".into());
        let label = part.name.clone().unwrap_or_else(|| stem.clone());
        let out = part
            .out
            .as_ref()
            .map(|o| pdir.join(o))
            .unwrap_or_else(|| pdir.join("renders").join(format!("{stem}.stl")));
        println!("  [{}/{total}] {label}", i + 1);
        if !src.exists() {
            println!("        FAIL — no such src: {}", src.display());
            failed += 1;
            continue;
        }
        match oscad.render(&src, &out, timeout) {
            Ok(r) if r.ok => {
                println!(
                    "        -> {} ({:.1}s)",
                    out.display(),
                    r.duration.as_secs_f64()
                );
                if png {
                    let thumb = out.with_extension("png");
                    let _ = oscad.thumbnail(&src, &thumb, (512, 512), timeout);
                }
            }
            Ok(_) => {
                println!("        FAIL — openscad error or empty output");
                failed += 1;
            }
            Err(e) => {
                println!("        FAIL — {e:#}");
                failed += 1;
            }
        }
    }
    if failed > 0 {
        bail!("{failed}/{total} part(s) failed to render");
    }
    Ok(())
}

fn default_out(target: &Path, ext: &str) -> PathBuf {
    let stem = target
        .file_stem()
        .map(|s| s.to_os_string())
        .unwrap_or_else(|| "out".into());
    target
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("out")
        .join(stem)
        .with_extension(ext)
}

fn print_report(r: &openscad::Report) {
    let status = if r.timed_out {
        "TIMEOUT".to_string()
    } else if r.ok {
        format!("ok ({:.1?})", r.duration)
    } else {
        "FAILED".to_string()
    };
    println!("  [{status}] {}", r.output.display());
    for w in &r.warnings {
        println!("    {w}");
    }
}

#[derive(Clone, Copy)]
enum Level {
    Ok,
    Warn,
    Fail,
}

type Check = (Level, String, String);

/// SU.2: the intrinsic parity matrix against `bosl2`. Human mode prints counts + only the drifted rows
/// (matched is the quiet default); `--json` prints every row; `--md` prints a GitHub-flavored summary
/// (drifted rows as a table, the full matrix behind `<details>`) for `$GITHUB_STEP_SUMMARY` and the
/// sustainment issue. Any non-matched row exits nonzero — the CI gate and the nightly both key off
/// that. JSON is hand-formatted: five ASCII-identifier fields per row (serde_json is feature-gated
/// behind mesh-io, and this must audit on every build shape).
/// AS.7 — the declared builtin surface as a table: one row per declaration entry, capability
/// included (an optional param carries `?`). The sustainment issue's `## builtins` section is this
/// output verbatim; behavior drift is gen-diff's job, this is the SURFACE watch.
fn builtins_cmd(md: bool) -> Result<()> {
    let cap = |b: &fab_lang::surface::BuiltinDecl| match b.capability {
        fab_lang::surface::BuiltinCapability::Pure => "pure",
        fab_lang::surface::BuiltinCapability::Named => "named (reads argument names)",
        fab_lang::surface::BuiltinCapability::Stream => "stream (advances the run's RNG)",
        fab_lang::surface::BuiltinCapability::Stack => "stack (reads the module stack)",
    };
    let params = |b: &fab_lang::surface::BuiltinDecl| {
        b.decl
            .params
            .iter()
            .map(|p| {
                if p.required {
                    p.name.to_string()
                } else {
                    format!("{}?", p.name)
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let surface = fab_lang::surface::BUILTIN_SURFACE;
    if md {
        println!("### Declared builtin surface ({} functions)", surface.len());
        println!();
        println!("| builtin | capability |");
        println!("|---|---|");
        for b in surface {
            println!("| `{}({})` | {} |", b.decl.name, params(b), cap(b));
        }
    } else {
        for b in surface {
            println!("{}({})\t{}", b.decl.name, params(b), cap(b));
        }
    }
    Ok(())
}

fn intrinsics_cmd(bosl2: &Path, json: bool, md: bool) -> Result<()> {
    // AGAINST THE PRODUCT'S OWN REGISTRY, not fab-lang's default: the audit answers "did the library
    // drift out from under the rows we dispatch on", so it has to be looking at those rows.
    //
    // AND THE PROBE HAS TO SPAN WHAT THAT REGISTRY CLAIMS. A row the probe cannot see audits as
    // `Missing`, which the gate treats as drift — so a probe narrower than the registry reports
    // false drift, loudly, for every row outside it. That is exactly what AR.26 caused and nobody
    // saw for a week: pointing this at the product registry took the audited set from ~66 hand rows
    // (all inside std's closure) to 1395 transpiled ones spanning EVERY BOSL2 file, while the probe
    // stayed `include <std.scad>`. 431 rows — `_adendum` from gears, `_ISO_thread_tolerance` from
    // threading, the whole `3dtri_` family — reported as drifted when nothing had drifted at all.
    // The band was dispatching correctly the entire time; only the auditor was wrong.
    //
    // So the probe is DERIVED from the libraries rather than written down: every top-level `.scad`
    // of every DECLARED library, which is the same set the transpilers emitted from. Sorted, so the
    // audit is reproducible and a double-definition (BOSL2 has them — `_sort_vectors` is the known
    // one) resolves the same way on every run rather than by directory order.
    //
    // EVERY library, not just BOSL2, for the same reason: the registry is the product's, and the
    // product's carries MCAD too. Probing only the BOSL2 tree left MCAD's 39 rows — `involute`,
    // `bearingDimensions`, the `linearBearing_*` family — permanently un-probed and therefore
    // permanently "drifted". `libraries()` is the SAME declaration the registry is built from
    // (SZ.2), so a fourth library cannot be added to one and forgotten in the other.
    let scads = |dir: &Path, prefix: &str| -> Vec<String> {
        let mut out: Vec<String> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(std::result::Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "scad"))
            .filter_map(|p| {
                p.file_name()
                    .map(|n| format!("{prefix}{}", n.to_string_lossy()))
            })
            .collect();
        out.sort();
        out
    };

    // The library under audit is rooted at `bosl2` and included BARE (the sustainment nightly points
    // this at a CANDIDATE checkout, so it must not resolve through the committed pin's prefix).
    #[allow(
        unused_mut,
        reason = "a build without `mcad` compiles out the only extend below"
    )]
    let mut includes = scads(bosl2, "");
    if includes.is_empty() {
        bail!(
            "no .scad under {} — is the submodule checked out?",
            bosl2.display()
        );
    }
    // The OTHER banded library resolves by prefix against the workspace `libs/`. Gated on the same
    // feature that puts its rows in the registry, because the probe has to track the ROWS, not the
    // source declaration: `libraries()` lists source unconditionally (SZ.4.3 — a lean build still
    // has to RESOLVE a library it interprets), so driving the probe off it would include libraries
    // that contributed nothing to audit.
    //
    // machineblocks is deliberately absent even under its feature: `libraries()` maps it
    // `libs/machineblocks/lib` -> `machineblocks/`, a rewrite that exists only in the flat web pack,
    // so `include <machineblocks/axis.scad>` does not resolve natively at all. Its 57 rows audit as
    // Missing under `--features machineblocks`, which is the audit reporting a real gap — that
    // native/web asymmetry is worth its own fix, not a workaround here.
    let root = find_root();
    let search: Vec<PathBuf> = root.iter().map(|r| r.join("libs")).collect();
    #[cfg(feature = "mcad")]
    if let Some(r) = &root {
        includes.extend(scads(&r.join("libs/MCAD"), "MCAD/"));
    }
    let probe: String = includes
        .iter()
        .map(|f| format!("include <{f}>\n"))
        .collect();

    let rows = fab_lang::intrinsic_matrix_with_registry(
        &probe,
        bosl2,
        &search,
        fab_scad::import::registry(),
    )
    .map_err(|e| anyhow::anyhow!("intrinsic audit against {}: {e}", bosl2.display()))?;
    let status = |r: &fab_lang::IntrinsicMatrixRow| match r.status {
        fab_lang::IntrinsicMatrixStatus::Matched => "matched",
        fab_lang::IntrinsicMatrixStatus::Changed => "changed",
        fab_lang::IntrinsicMatrixStatus::Missing => "missing",
    };
    let kind = |r: &fab_lang::IntrinsicMatrixRow| if r.pin { "pin" } else { "intrinsic" };
    let fp_or = |fp: Option<fab_lang::surface::Fingerprint>, absent: &str| {
        fp.map_or_else(|| absent.to_string(), |fp| fp.to_string())
    };
    let drifted: Vec<_> = rows
        .iter()
        .filter(|r| r.status != fab_lang::IntrinsicMatrixStatus::Matched)
        .collect();
    if json {
        let body: Vec<String> = rows
            .iter()
            .map(|r| {
                format!(
                    "  {{\"name\": \"{}\", \"pin\": {}, \"status\": \"{}\", \"defined_fp\": {}, \
                     \"reference_fp\": \"{}\"}}",
                    r.name,
                    r.pin,
                    status(r),
                    r.defined_fp.map_or("null".into(), |fp| format!("\"{fp}\"")),
                    r.reference_fp,
                )
            })
            .collect();
        println!("[\n{}\n]", body.join(",\n"));
    } else if md {
        println!("### Intrinsic matrix vs `{}`", bosl2.display());
        println!();
        println!(
            "**{} audited — {} matched, {} drifted.**{}",
            rows.len(),
            rows.len() - drifted.len(),
            drifted.len(),
            if drifted.is_empty() {
                " Every intrinsic dispatches on this tree. ✅"
            } else {
                " Drifted intrinsics silently fall back to the interpreter on this tree \
                 (correct, but the speedup is gone). ⚠️"
            }
        );
        if !drifted.is_empty() {
            println!();
            println!("| name | kind | status | defined fp | reference fp |");
            println!("|---|---|---|---|---|");
            for r in &drifted {
                println!(
                    "| `{}` | {} | **{}** | `{}` | `{}` |",
                    r.name,
                    kind(r),
                    status(r),
                    fp_or(r.defined_fp, "(absent)"),
                    fp_or(Some(r.reference_fp), ""),
                );
            }
        }
        println!();
        println!(
            "<details><summary>Full matrix ({} rows)</summary>\n",
            rows.len()
        );
        println!("| name | kind | status |");
        println!("|---|---|---|");
        for r in &rows {
            println!("| `{}` | {} | {} |", r.name, kind(r), status(r));
        }
        println!("\n</details>");
    } else {
        println!(
            "intrinsic matrix vs {}: {} audited, {} matched, {} drifted",
            bosl2.display(),
            rows.len(),
            rows.len() - drifted.len(),
            drifted.len(),
        );
        for r in &drifted {
            println!(
                "  {} {}{} — defined {} vs reference {} → INTERPRETED there",
                status(r),
                r.name,
                if r.pin { " (pin)" } else { "" },
                fp_or(r.defined_fp, "(absent)"),
                r.reference_fp,
            );
        }
    }
    if !drifted.is_empty() {
        bail!(
            "{} intrinsic(s) do not match this BOSL2 tree",
            drifted.len()
        );
    }
    Ok(())
}

/// SU.3: the corpus differential — upstream's tests/ + examples/ swept at the committed pin AND a
/// candidate checkout, diffed per lane. Regressions + new-failing exit nonzero; pre-existing failures
/// are baseline, not noise. The candidate is staged under a `BOSL2`-named symlink when needed (the
/// examples lane's `include <BOSL2/…>` resolves against the checkout's parent).
fn corpus_diff_cmd(candidate: &Path, committed: &Path, md: bool) -> Result<()> {
    use fab_scad::corpus::{Lane, check_worker, diff_results, run_corpus_isolated};

    let worker = std::env::current_exe()
        .context("locating fab")?
        .with_file_name("corpus_worker");
    check_worker(&worker)?;

    // Stage: the examples lane needs the checkout AT `…/BOSL2`. A candidate already named that runs
    // in place; anything else gets a throwaway parent holding a `BOSL2` symlink to it.
    let candidate = candidate
        .canonicalize()
        .with_context(|| format!("candidate {}", candidate.display()))?;
    let (_stage, candidate_root) = if candidate.file_name().is_some_and(|n| n == "BOSL2") {
        (None, candidate)
    } else {
        let stage = std::env::temp_dir().join(format!("fab-sustain-{}", std::process::id()));
        std::fs::create_dir_all(&stage).context("creating the staging dir")?;
        let link = stage.join("BOSL2");
        let _ = std::fs::remove_file(&link);
        // Per-platform symlink APIs — the v1.0.1 Windows release build caught the unix-only call
        // (first Windows compile of this code path; the sweep itself only runs on the ubuntu nightly).
        #[cfg(unix)]
        std::os::unix::fs::symlink(&candidate, &link).context("staging the candidate")?;
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&candidate, &link).context("staging the candidate")?;
        (Some(Cleanup(stage.clone())), link)
    };

    let mut gate_failures = 0usize;
    for lane in [Lane::Tests, Lane::Examples] {
        eprintln!("sweeping {} lane (committed)…", lane.label());
        let base = run_corpus_isolated(committed, &worker, lane)?;
        eprintln!("sweeping {} lane (candidate)…", lane.label());
        let cand = run_corpus_isolated(&candidate_root, &worker, lane)?;
        let d = diff_results(&base, &cand);
        gate_failures += d.regressions.len() + d.new_failing.len();
        let (bp, bt, cp, ct) = d.counts;
        if md {
            println!("### Corpus `{}` lane", lane.label());
            println!();
            println!(
                "**committed {bp}/{bt} pass → candidate {cp}/{ct} pass** — {} regression(s), \
                 {} new-failing, {} fixed, {} still-failing, {} removed.",
                d.regressions.len(),
                d.new_failing.len(),
                d.fixed.len(),
                d.still_failing,
                d.removed.len(),
            );
            if !(d.regressions.is_empty() && d.new_failing.is_empty()) {
                println!();
                println!("| case | verdict | bucket | detail |");
                println!("|---|---|---|---|");
                for (file, name, bucket, detail) in &d.regressions {
                    println!(
                        "| `{file}` :: {name} | **regression** | {} | {detail} |",
                        bucket.label()
                    );
                }
                for (file, name, bucket, detail) in &d.new_failing {
                    println!(
                        "| `{file}` :: {name} | new-failing | {} | {detail} |",
                        bucket.label()
                    );
                }
            }
            println!();
        } else {
            println!(
                "{} lane: committed {bp}/{bt} → candidate {cp}/{ct} | {} regressions, {} new-failing, \
                 {} fixed, {} still-failing, {} removed",
                lane.label(),
                d.regressions.len(),
                d.new_failing.len(),
                d.fixed.len(),
                d.still_failing,
                d.removed.len(),
            );
            for (file, name, bucket, detail) in &d.regressions {
                println!(
                    "  REGRESSION {file} :: {name} [{}] {detail}",
                    bucket.label()
                );
            }
            for (file, name, bucket, detail) in &d.new_failing {
                println!(
                    "  new-failing {file} :: {name} [{}] {detail}",
                    bucket.label()
                );
            }
        }
    }
    if gate_failures > 0 {
        bail!("{gate_failures} corpus regression(s)/new-failure(s) on the candidate");
    }
    Ok(())
}

/// SU.4: the manifest sweep — every listed `.scad` through scad-rs, crash-isolated, bucketed.
/// Report-only by design: upstream's corpus carries no expectations we can hold ourselves to, so the
/// report IS the deliverable (the nightly pastes it into the sustainment issue) and the exit is 0.
fn scad_sweep_cmd(manifest: &Path, upstream: Option<&Path>, md: bool) -> Result<()> {
    use fab_scad::corpus::{Bucket, Lane, check_worker, run_corpus_isolated};
    use fab_scad::sweep_expect::UpstreamExpectations;

    let worker = std::env::current_exe()
        .context("locating fab")?
        .with_file_name("corpus_worker");
    check_worker(&worker)?;
    let expectations = upstream.map(UpstreamExpectations::load).transpose()?;
    if let Some(root) = upstream {
        // AH lane: workers diff passing files' ECHO output against upstream's recorded goldens.
        let _ = fab_scad::corpus::ECHO_GOLDEN_DIR.set(root.join("tests/regression/echo"));
    }
    let results = run_corpus_isolated(manifest, &worker, Lane::Files)?;

    // Split failures into genuine vs upstream-parity (AE.1) — a failure upstream's harness DEMANDS
    // is agreement, not divergence, and burying the 2 real gaps under 24 expected ones is how a
    // report stops being read.
    let mut genuine = Vec::new();
    let mut expected = Vec::new();
    for r in results.iter().filter(|r| r.bucket != Bucket::Pass) {
        match expectations
            .as_ref()
            .and_then(|e| e.classify(&r.file, r.bucket, &r.detail))
        {
            Some(reason) => expected.push((r, reason)),
            None => genuine.push(r),
        }
    }
    let passed = results.len() - genuine.len() - expected.len();
    let mut counts: std::collections::BTreeMap<Bucket, usize> = std::collections::BTreeMap::new();
    for r in &genuine {
        *counts.entry(r.bucket).or_default() += 1;
    }
    let summary: Vec<String> = counts
        .iter()
        .map(|(b, n)| format!("{} {}", n, b.label()))
        .collect();
    let parity = if expected.is_empty() {
        String::new()
    } else {
        format!(" {} expected-fail (upstream parity).", expected.len())
    };
    // The AH lane's coverage line: how many swept files were actually held to a golden. Diverged
    // counts from the buckets; checked recomputes worker-side eligibility (golden exists, no
    // ERROR line) so "129 files have goldens" can't be misread as "129 were checked".
    let echo_cover = upstream.map_or(String::new(), |root| {
        let dir = root.join("tests").join("regression").join("echo");
        let diverged = results
            .iter()
            .filter(|r| r.bucket == Bucket::EchoDiff)
            .count();
        let checked = results
            .iter()
            .filter(|r| {
                matches!(r.bucket, Bucket::Pass | Bucket::EchoDiff)
                    && fab_scad::sweep_expect::golden_echo_lines(&dir, &r.file).is_some()
            })
            .count();
        format!(" Echo goldens: {}/{checked} matched.", checked - diverged)
    });
    // "Genuine" is a filtered-run claim — an unfiltered sweep only knows "failures".
    let failure_word = if expectations.is_some() {
        "Genuine failures"
    } else {
        "Failures"
    };
    if md {
        println!("### scad sweep — {} file(s)", results.len());
        println!();
        println!(
            "**{passed}/{} eval clean.**{parity}{echo_cover}{}",
            results.len(),
            if summary.is_empty() {
                String::new()
            } else {
                format!(" {failure_word}: {}.", summary.join(", "))
            }
        );
        if !genuine.is_empty() {
            println!();
            println!("| file | bucket | detail |");
            println!("|---|---|---|");
            for r in &genuine {
                println!("| `{}` | {} | {} |", r.file, r.bucket.label(), r.detail);
            }
        }
        if !expected.is_empty() {
            println!();
            println!(
                "<details><summary>Expected failures ({}) — upstream also fails these</summary>",
                expected.len()
            );
            println!();
            println!("| file | bucket | why upstream expects it |");
            println!("|---|---|---|");
            for (r, reason) in &expected {
                println!("| `{}` | {} | {reason} |", r.file, r.bucket.label());
            }
            println!();
            println!("</details>");
        }
    } else {
        println!(
            "scad sweep: {passed}/{} eval clean{}{}{}",
            results.len(),
            if expected.is_empty() {
                String::new()
            } else {
                format!(", {} expected-fail", expected.len())
            },
            if summary.is_empty() {
                String::new()
            } else {
                format!(" ({})", summary.join(", "))
            },
            echo_cover
        );
        for r in &genuine {
            println!("  {} {} — {}", r.bucket.label(), r.file, r.detail);
        }
        for (r, reason) in &expected {
            println!("  expected {} {} — {}", r.bucket.label(), r.file, reason);
        }
    }
    Ok(())
}

/// Best-effort staging-dir removal on drop (the sweep can bail anywhere).
struct Cleanup(PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn doctor() -> Result<()> {
    let mut checks: Vec<Check> = Vec::new();

    let root = find_root();
    match &root {
        Some(r) => checks.push((Level::Ok, "fab-scad root".into(), r.display().to_string())),
        None => checks.push((
            Level::Warn,
            "fab-scad root".into(),
            "not found — run inside the fab-scad tree".into(),
        )),
    }

    match openscad::find_bin() {
        Some(p) => {
            let ver = openscad::version(&p).unwrap_or_else(|| "unknown version".into());
            checks.push((
                Level::Ok,
                "OpenSCAD".into(),
                format!("{ver} ({})", p.display()),
            ));
            let (lvl, detail) = if openscad::has_manifold(&p) {
                (Level::Ok, "available".into())
            } else {
                (
                    Level::Warn,
                    "not confirmed (need a Manifold-capable build)".into(),
                )
            };
            checks.push((lvl, "Manifold backend".into(), detail));
        }
        None => checks.push((
            Level::Fail,
            "OpenSCAD".into(),
            "not found — set $OPENSCAD or install OpenSCAD".into(),
        )),
    }

    if let Some(r) = &root {
        for (name, rel) in [
            ("BOSL2", "libs/BOSL2"),
            ("machineblocks", "libs/machineblocks"),
        ] {
            let p = r.join(rel);
            if dir_has_contents(&p) {
                let tag = git_describe(&p).unwrap_or_else(|| "present".into());
                checks.push((Level::Ok, format!("submodule {name}"), tag));
            } else {
                checks.push((
                    Level::Fail,
                    format!("submodule {name}"),
                    "missing — run `git submodule update --init`".into(),
                ));
            }
        }

        let scad_lib = r.join("scad-lib");
        if scad_lib.join("version_stamp.scad").exists() {
            checks.push((Level::Ok, "scad-lib".into(), "present".into()));
        } else {
            checks.push((Level::Warn, "scad-lib".into(), "missing".into()));
        }

        let libs = r.join("libs");
        let want = format!("{}:{}", libs.display(), scad_lib.display());
        let have = std::env::var("OPENSCADPATH").unwrap_or_default();
        if have.split(':').any(|d| Path::new(d) == libs) {
            checks.push((Level::Ok, "OPENSCADPATH".into(), "set".into()));
        } else {
            checks.push((
                Level::Warn,
                "OPENSCADPATH".into(),
                format!("not set for interactive OpenSCAD; want: {want}"),
            ));
        }
    }

    let nas = Path::new("/Volumes/NAS");
    if nas.exists() {
        checks.push((
            Level::Ok,
            "NAS cold archive".into(),
            "/Volumes/NAS mounted".into(),
        ));
    } else {
        checks.push((
            Level::Warn,
            "NAS cold archive".into(),
            "/Volumes/NAS not mounted".into(),
        ));
    }

    for (lvl, name, detail) in &checks {
        let mark = match lvl {
            Level::Ok => "ok  ",
            Level::Warn => "warn",
            Level::Fail => "FAIL",
        };
        println!("[{mark}] {name:<20} {detail}");
    }

    if checks.iter().any(|(l, _, _)| matches!(l, Level::Fail)) {
        bail!("doctor found blocking problems");
    }
    Ok(())
}

/// The fab-scad root, or a clear error — the workflow commands all need it.
fn require_root() -> Result<PathBuf> {
    find_root().context(
        "not inside a fab-scad tree — no `printers.toml` + `scad-lib/` found above the current dir",
    )
}

/// The workspace's `printers.toml`, if the cwd is inside a fab-scad tree. `None` makes the printer
/// resolver fall back to the built-in templates (TH.4).
fn printers_toml() -> Option<PathBuf> {
    find_root().map(|r| r.join("printers.toml"))
}

/// Walk up from the cwd to the fab-scad root (the dir holding `printers.toml` + `scad-lib`).
fn find_root() -> Option<PathBuf> {
    let mut dir = std::env::current_dir().ok()?;
    loop {
        if dir.join("printers.toml").exists() && dir.join("scad-lib").is_dir() {
            return Some(dir);
        }
        if !dir.pop() {
            return None;
        }
    }
}

fn git_describe(dir: &Path) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["describe", "--tags", "--always"])
        .output()
        .ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        None
    }
}

fn dir_has_contents(p: &Path) -> bool {
    p.read_dir()
        .map(|mut d| d.next().is_some())
        .unwrap_or(false)
}

/// Recursively gather regular files under `dir` into a `{relative-path → bytes}` map (forward slashes),
/// skipping dotfiles and dotdirs (`.git`, `.fab`, …) so packing a project doesn't sweep in VCS junk.
#[cfg(feature = "mesh-io")]
fn collect_project_files(dir: &Path) -> Result<std::collections::BTreeMap<String, Vec<u8>>> {
    fn walk(
        base: &Path,
        cur: &Path,
        out: &mut std::collections::BTreeMap<String, Vec<u8>>,
    ) -> Result<()> {
        for entry in std::fs::read_dir(cur).with_context(|| format!("reading {}", cur.display()))? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue; // skip .git / .fab / dotfiles
            }
            let path = entry.path();
            let ft = entry.file_type()?;
            if ft.is_dir() {
                walk(base, &path, out)?;
            } else if ft.is_file() {
                let rel = path
                    .strip_prefix(base)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                let bytes =
                    std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
                out.insert(rel, bytes);
            }
        }
        Ok(())
    }
    let mut out = std::collections::BTreeMap::new();
    walk(dir, dir, &mut out)?;
    Ok(out)
}

/// `fab pack <dir>` — zip a project directory into a `.scadproj`.
#[cfg(feature = "mesh-io")]
fn pack_cmd(
    dir: &Path,
    out: Option<PathBuf>,
    entry: Option<String>,
    title: Option<String>,
) -> Result<()> {
    use fab_scad::scadproj;
    if !dir.is_dir() {
        bail!("{} is not a directory", dir.display());
    }
    let dirname = dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "project".into());
    let title = title.or_else(|| Some(dirname.clone()));
    let out = out.unwrap_or_else(|| PathBuf::from(format!("{dirname}.{}", scadproj::PROJECT_EXT)));

    let files = collect_project_files(dir)?;
    if files.is_empty() {
        bail!("no files to pack under {}", dir.display());
    }
    let project = scadproj::project_from_files(files, entry, title)?;
    let bytes = scadproj::write_scadproj(&project)?;
    std::fs::write(&out, &bytes).with_context(|| format!("writing {}", out.display()))?;
    println!(
        "packed {} files ({} bytes) -> {} (entry: {})",
        project.files.len(),
        bytes.len(),
        out.display(),
        project.manifest.entry
    );
    Ok(())
}

#[cfg(not(feature = "mesh-io"))]
fn pack_cmd(
    _dir: &Path,
    _out: Option<PathBuf>,
    _entry: Option<String>,
    _title: Option<String>,
) -> Result<()> {
    bail!("fab pack needs the `mesh-io` feature (built without it)")
}

/// `fab unpack <file.scadproj>` — extract a project back into a directory (+ a regenerated manifest).
#[cfg(feature = "mesh-io")]
fn unpack_cmd(file: &Path, out: Option<PathBuf>) -> Result<()> {
    use fab_scad::scadproj;
    let bytes = std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
    let project = scadproj::read_scadproj(&bytes)?;
    let out = out.unwrap_or_else(|| {
        PathBuf::from(
            file.file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "project".into()),
        )
    });
    std::fs::create_dir_all(&out).with_context(|| format!("creating {}", out.display()))?;
    let manifest = serde_json::to_vec_pretty(&project.manifest)?;
    std::fs::write(out.join(scadproj::MANIFEST_ENTRY), manifest)?;
    for (rel, body) in &project.files {
        let dest = out.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dest, body).with_context(|| format!("writing {}", dest.display()))?;
    }
    println!(
        "unpacked {} files -> {}/ (entry: {})",
        project.files.len(),
        out.display(),
        project.manifest.entry
    );
    Ok(())
}

#[cfg(not(feature = "mesh-io"))]
fn unpack_cmd(_file: &Path, _out: Option<PathBuf>) -> Result<()> {
    bail!("fab unpack needs the `mesh-io` feature (built without it)")
}

/// `fab open <file.scadproj>` — render the project's entry `.scad` to an STL. Unpacks to a scratch dir so
/// the native fs resolver handles BOTH the project's own files (its `include <hook.scad>`) AND the
/// workspace libraries (BOSL2 …) that live OUTSIDE the zip — the web path feeds a byte pack instead, but
/// reusing `Source::Path` here resolves libraries for free.
#[cfg(all(feature = "mesh-io", feature = "kernel"))]
fn open_cmd(file: &Path, out: Option<PathBuf>) -> Result<()> {
    use fab_scad::geomsg::Source;
    use fab_scad::{geomsvc, scadproj};

    let bytes = std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
    let project = scadproj::read_scadproj(&bytes)?;

    let stem = file
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "project".into());
    let scratch = std::env::temp_dir().join(format!("fab-open-{stem}-{}", std::process::id()));
    std::fs::create_dir_all(&scratch)?;
    for (rel, body) in &project.files {
        let dest = scratch.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dest, body)?;
    }

    let entry_path = scratch.join(&project.manifest.entry);
    let root = find_root().map(|r| r.to_string_lossy().into_owned());
    // Render, then clean the scratch dir REGARDLESS of the outcome (it has served its purpose either way).
    let rendered = geomsvc::render_source_to_solid(
        &Source::Path(entry_path.to_string_lossy().into_owned()),
        root.as_deref(),
    );
    let _ = std::fs::remove_dir_all(&scratch);
    let solid = rendered?;

    let out = out.unwrap_or_else(|| PathBuf::from(format!("{stem}.stl")));
    solid
        .write_stl(&out)
        .with_context(|| format!("writing {}", out.display()))?;
    println!(
        "rendered {} (entry {}) -> {} ({} tris)",
        file.display(),
        project.manifest.entry,
        out.display(),
        solid.to_indexed().1.len()
    );
    Ok(())
}

#[cfg(not(all(feature = "mesh-io", feature = "kernel")))]
fn open_cmd(_file: &Path, _out: Option<PathBuf>) -> Result<()> {
    bail!("fab open needs the `mesh-io` + `kernel` features (built without them)")
}

#[cfg(test)]
mod tests {
    use super::Cli;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    /// Pack a real directory tree, unpack it elsewhere, and assert the files survive byte-for-byte.
    #[cfg(feature = "mesh-io")]
    #[test]
    fn pack_unpack_round_trips_a_directory() {
        let src = tempfile::tempdir().unwrap();
        std::fs::write(
            src.path().join("main.scad"),
            b"include <hook.scad>\ncube(1);\n",
        )
        .unwrap();
        std::fs::write(src.path().join("hook.scad"), b"module hook(){}\n").unwrap();
        std::fs::create_dir(src.path().join("assets")).unwrap();
        std::fs::write(src.path().join("assets/logo.svg"), b"<svg/>").unwrap();
        std::fs::create_dir(src.path().join(".git")).unwrap();
        std::fs::write(src.path().join(".git/HEAD"), b"junk").unwrap();

        let zip = src.path().join("out.scadproj");
        super::pack_cmd(
            src.path(),
            Some(zip.clone()),
            Some("main.scad".into()),
            None,
        )
        .unwrap();

        let dst = tempfile::tempdir().unwrap();
        super::unpack_cmd(&zip, Some(dst.path().to_path_buf())).unwrap();

        assert_eq!(
            std::fs::read(dst.path().join("main.scad")).unwrap(),
            b"include <hook.scad>\ncube(1);\n"
        );
        assert_eq!(
            std::fs::read(dst.path().join("assets/logo.svg")).unwrap(),
            b"<svg/>"
        );
        // dotdirs are skipped on pack
        assert!(!dst.path().join(".git").exists());
        assert!(dst.path().join("fab-project.json").exists());
    }
}
