//! Print preview: per-piece orientation, shelf packing, feasibility + 3MF export.

use crate::*;

/// Rendered print pieces, each tagged with its PART index (T.2b co-pack — one preview holds all
/// parts' pieces).
pub(crate) type PartPieces = Vec<(usize, fab::PiecePrint)>;

/// Query filter for everything the preview spawns into the scene — the piece meshes and their
/// per-plate bed slabs — so a relayout or a preview-close despawns both in one sweep.
type PreviewSpawn = Or<(With<PrintPiece>, With<PrintPlate>)>;

/// The in-flight print-layout render (off-thread): renders + auto-orients every piece. Yields the
/// pieces (mesh + multi-index + build-up) on success, else an error string. The job fans
/// `print_layout_kernel` over every top-level part and concatenates.
#[derive(Resource, Default)]
pub(crate) struct PrintJob(pub(crate) Option<Task<Result<PartPieces, String>>>);

/// The last print-layout's rendered pieces (part index + piece), kept so a manual re-orient
/// re-lays-out from the cached meshes (no re-render). Cleared when the preview closes.
#[derive(Resource, Default)]
pub(crate) struct PrintPieces(pub(crate) Option<PartPieces>);

/// One laid-out piece in the print-orientation preview, tagged with its cross-part [`PrintId`]
/// (part + slab + comp) so a click→orient pick routes to the right part's orient. Despawned when
/// the preview closes.
#[derive(Component)]
pub(crate) struct PrintPiece(pub(crate) PrintId);

// ---- print-orientation preview --------------------------------------------------------
/// Enter/leave the print-orientation preview on a toggle. Entering hides the model + cut planes and
/// kicks the per-piece render/auto-orient job; leaving despawns the laid-out pieces and restores
/// the model. A `Local` tracks the last state so the initial (false) frame isn't a spurious leave.
#[allow(clippy::too_many_arguments)]
pub(crate) fn enter_exit_print(
    print: Res<PrintView>,
    edit: Res<EditCut>,
    mut was_on: Local<bool>,
    parts: Res<Parts>,
    mut job: ResMut<PrintJob>,
    mut cache: ResMut<PrintPieces>,
    mut status: ResMut<Status>,
    pool: Res<GeomPool>,
    preview_ents: Query<Entity, PreviewSpawn>,
    mut beds: Query<&mut Visibility, With<Bed>>,
    mut commands: Commands,
) {
    if print.0 == *was_on {
        return; // no transition (and not the initial add) — nothing to do
    }
    *was_on = print.0;
    // The single startup bed is one slab at the origin; the preview shows a GRID of per-plate slabs
    // (`sync_orientation`) instead, so hide the startup bed while the preview owns the floor.
    for mut v in &mut beds {
        *v = if print.0 {
            Visibility::Hidden
        } else {
            Visibility::Inherited
        };
    }
    if print.0 {
        cache.0 = None; // cuts may have moved — wait for a fresh render before laying out
        if job.0.is_none() {
            // CO-PACK (T.2b.4): gather EVERY part's slice spec so the job lays out + packs them all.
            let specs: Vec<PartPrintSpec> = parts
                .0
                .iter()
                .enumerate()
                .map(|(i, p)| PartPrintSpec {
                    part: i,
                    base: p.base,
                    cuts: p.cuts.enabled_cuts(),
                    conns: resolve_conns(&p.cuts, &p.conns),
                })
                .collect();
            kick_print_job(&pool, &mut job, &mut status, specs);
        }
    } else {
        for e in &preview_ents {
            commands.entity(e).despawn();
        }
        cache.0 = None;
        if edit.0.is_none() {
            status.0 = "ready".into(); // don't clobber the editor when print closed because it opened
        }
    }
    // The model + cut-plane visibility (hidden in the preview, shown otherwise) is owned by
    // apply_view_visibility; the camera hand-back is owned by manage_view_camera.
}

/// One part's inputs for the co-pack print layout (T.2b.4). All owned + Send — moved into the
/// off-thread job, which lays each part out off its HELD base handle (no Solid crosses the boundary).
pub(crate) struct PartPrintSpec {
    pub(crate) part: usize,
    pub(crate) base: Option<SolidId>,
    pub(crate) cuts: Vec<(char, f64)>,
    pub(crate) conns: Vec<fab::Conn>,
}

/// Spawn the per-piece render + auto-orient on the compute pool (off-thread, so the UI stays live
/// while the plate lays out). CO-PACK (T.2b.4): fans `print_layout_kernel` over EVERY part's spec
/// and concatenates the pieces, each tagged with its part index, so one preview holds all parts.
pub(crate) fn kick_print_job(
    pool: &GeomPool,
    job: &mut PrintJob,
    status: &mut Status,
    specs: Vec<PartPrintSpec>,
) {
    if specs.iter().all(|s| s.base.is_none()) {
        status.0 = "nothing to print".into();
        return;
    }
    let pool = pool.clone();
    let task = AsyncComputeTaskPool::get().spawn(async move {
        // Through the geometry service (W.3.3): each part laid out off its HELD base, both passes on
        // that base. Pieces from all parts concatenate, tagged with the part index; only STL bytes +
        // orientations cross back (the Solid never leaves the service).
        let mut all: Vec<(usize, fab::PiecePrint)> = Vec::new();
        for s in &specs {
            let Some(base) = s.base else {
                continue; // an un-rendered part — skip it
            };
            let connectors = fab::to_wire_conns(&s.conns);
            match pool
                .call(Request::PrintLayout {
                    base,
                    cuts: s.cuts.clone(),
                    connectors,
                })
                .await
            {
                Ok(Response::LaidOut { pieces }) => {
                    for wp in pieces {
                        let mesh = stl::load_stl_bytes(&wp.stl).map_err(|e| format!("{e:#}"))?;
                        all.push((
                            s.part,
                            fab::PiecePrint {
                                piece: wp.piece,
                                comp: wp.comp,
                                mesh,
                                up: wp.up,
                            },
                        ));
                    }
                }
                Ok(Response::Failed { error, .. }) => return Err(error),
                Ok(_) => return Err("print layout: unexpected service response".to_string()),
                Err(e) => return Err(format!("{e:#}")),
            }
        }
        Ok(all)
    });
    job.0 = Some(task);
    status.0 = "orienting pieces".into();
}

/// Poll the print-layout job; when it lands, cache the rendered pieces (so a manual re-orient can
/// re-lay-out without re-rendering) and seed every piece's auto-orientation. A fresh render is a
/// fresh auto-pick: it resets the orientations (dropping prior manual overrides — re-entering the
/// preview is the reset gesture). `relayout_pieces` does the actual layout from here.
pub(crate) fn poll_print_job(
    mut job: ResMut<PrintJob>,
    mut parts: ResMut<Parts>,
    mut cache: ResMut<PrintPieces>,
    mut status: ResMut<Status>,
    mut pipeline: ResMut<Pipeline>,
) {
    let Some(task) = job.0.as_mut() else {
        return;
    };
    let Some(result) = block_on(future::poll_once(task)) else {
        return;
    };
    job.0 = None;
    let pieces = match result {
        Ok(p) => p,
        Err(e) => {
            error!("{e}");
            status.0 = format!("error: {e}");
            return;
        }
    };
    // A fresh render is a fresh auto-pick across ALL parts — clear every part's orient, then seed
    // each piece's build-up into ITS OWN part's map ((slab,comp) collides across parts, so route by
    // part index) (T.2b.4 co-pack).
    for p in &mut parts.0 {
        p.orient.map.clear();
        p.orient.manual.clear();
    }
    for (part, pp) in &pieces {
        if let Some(p) = parts.0.get_mut(*part) {
            p.orient.map.insert((pp.piece, pp.comp), pp.up);
        }
    }
    let n = pieces.len();
    cache.0 = Some(pieces);
    // The print layout now matches the current slice config — clear the Orientation/Export stale flag
    // (U.3.7). (Orientation changes don't count: sync_orientation / estimate_copack apply them live.)
    pipeline.layout_of = Some(jobs::slice_config_hash(&parts.0));
    status.0 = format!(
        "{n} piece{}: click a face to set print-down",
        if n == 1 { "" } else { "s" }
    );
}

/// React to a change in cuts / connectors / orientations / cache: recompute every connector's onion
/// feasibility (drives the marker colour + the downgrade count), and — in the preview — lay the
/// cached pieces out rotated to their build-up, shelf-packed and centred on the bed (z=0). ONE
/// system so feasibility and layout share a run: the status's downgrade count is always the count
/// for the orientation just laid out, never a frame stale. Re-runs from the mesh cache (no OpenSCAD).
#[allow(clippy::too_many_arguments)]
pub(crate) fn sync_orientation(
    print: Res<PrintView>,
    parts: Res<Parts>,
    active_part: Res<ActivePart>,
    cache: Res<PrintPieces>,
    cfg: Res<SceneCfg>,
    mut feas: ResMut<Feas>,
    existing: Query<Entity, PreviewSpawn>,
    mut cams: Query<&mut Orbit>,
    mut status: ResMut<Status>,
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    if !(parts.is_changed() || cache.is_changed()) {
        return;
    }
    let part = &parts.0[active_part.0];
    let cuts = &part.cuts;
    let conns = &part.conns;
    let orient = &part.orient;

    // Feasibility: resolve placed connectors to the enabled-cut indexing (tracking their source
    // index), run the SAME gate the slice applies, write flags back aligned with `Conns::list`.
    let enabled = cuts.enabled_indices();
    let mut resolved = Vec::new();
    let mut src = Vec::new();
    for (i, pc) in conns.list.iter().enumerate() {
        if let Some(ei) = enabled.iter().position(|&si| si == pc.cut) {
            resolved.push(fab::Conn {
                cut: ei,
                pos: [pc.pos[0] as f64, pc.pos[1] as f64],
                size: pc.size as f64,
                kind: pc.kind,
                screw: pc.screw.label(),
            });
            src.push(i);
        }
    }
    let mut flags = vec![true; conns.list.len()];
    match fab::conn_feasibility(&cuts.enabled_cuts(), &resolved, &orient_inputs(orient)) {
        Ok(f) => {
            for (k, ok) in f.into_iter().enumerate() {
                flags[src[k]] = ok;
            }
        }
        Err(e) => error!("feasibility: {e:#}"),
    }
    let down = flags.iter().filter(|&&ok| !ok).count();
    feas.0 = flags;

    // Layout: only in the preview, only once a render has populated the cache.
    if !print.0 {
        return;
    }
    let Some(pieces) = &cache.0 else {
        return;
    };
    for e in &existing {
        commands.entity(e).despawn();
    }
    if pieces.is_empty() {
        status.0 = "no pieces to lay out".into(); // nothing rendered — skip the pack (empty → NaN grid)
        return;
    }

    // Pass 1: rotate each piece to its build-up (+Z) and measure its footprint, then bin-pack onto the
    // fewest bed-sized plates with the SHARED packer + grid the `.3mf` export uses (`pack::pack` +
    // `pack::plate_origin`) — so the preview shows exactly the plate count + arrangement the export
    // writes and the panel's "N plates" text reports, not a private single-bed shelf-pack that only
    // ever drew one plate in a straight line.
    // The SAME layout the export writes (TH.6): pack within the printer's reach narrowed by the
    // configured bed, grid on the printer's own plate.
    let layout = match cfg.layout() {
        Ok(l) => l,
        Err(e) => {
            status.0 = format!("can't lay out plates: {e}");
            return;
        }
    };
    let bed = layout.pack_size();
    let plate = layout.plate;
    let plate_f = [plate[0] as f32, plate[1] as f32];
    let mut rots: Vec<Quat> = Vec::with_capacity(pieces.len());
    let mut foots: Vec<fab_scad::pack::Footprint> = Vec::with_capacity(pieces.len());
    let mut bb_z = 0.0_f32; // tallest tilted piece — frame for it
    for (pidx, pp) in pieces {
        // Each piece resolves its build-up against ITS OWN part's orient (co-pack, T.2b.4).
        let up = Vec3::from_array(parts.0[*pidx].orient.up_or((pp.piece, pp.comp), pp.up))
            .normalize_or_zero();
        let rot = if up == Vec3::ZERO {
            Quat::IDENTITY
        } else {
            Quat::from_rotation_arc(up, Vec3::Z)
        };
        let (rmin, rmax) = rotated_bounds(&pp.mesh.positions, rot);
        bb_z = bb_z.max(rmax.z - rmin.z);
        rots.push(rot);
        foots.push(fab_scad::pack::Footprint {
            w: (rmax.x - rmin.x) as f64,
            h: (rmax.y - rmin.y) as f64,
        });
    }
    let placements = match fab_scad::pack::pack(&foots, bed, PLATE_GAP) {
        Ok(p) => p,
        Err(e) => {
            // A piece can't fit the bed in either orientation — the export would fail the same way;
            // say so and leave the floor empty (the pieces despawned above) rather than draw a lie.
            status.0 = format!("can't pack for print: {e:#}");
            return;
        }
    };
    let plate_n = fab_scad::pack::plate_count(&placements);
    let cols = fab_scad::pack::grid_cols(plate_n);

    // Centre the whole plate grid on the origin: its cells span [0, X] × [-Y, bed] (columns advance
    // +X, rows descend into -Y), so shift by minus the grid-AABB centre for a tidy, framed layout.
    let (mut gx0, mut gx1, mut gy0, mut gy1) = (
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
    );
    for p in 0..plate_n {
        let [ox, oy] = fab_scad::pack::plate_origin(p, cols, plate);
        gx0 = gx0.min(ox);
        gx1 = gx1.max(ox + plate[0]);
        gy0 = gy0.min(oy);
        gy1 = gy1.max(oy + plate[1]);
    }
    let shift = Vec3::new(
        -((gx0 + gx1) * 0.5) as f32,
        -((gy0 + gy1) * 0.5) as f32,
        0.0,
    );

    // Pass 2a: spawn one bed slab per packed plate at its (centred) grid cell.
    let plate_mat = materials.add(StandardMaterial {
        base_color: theme::BED_SLATE,
        ..default()
    });
    for p in 0..plate_n {
        let [ox, oy] = fab_scad::pack::plate_origin(p, cols, plate);
        commands.spawn((
            Mesh3d(meshes.add(Cuboid::new(plate_f[0], plate_f[1], 1.0))),
            MeshMaterial3d(plate_mat.clone()),
            Transform::from_xyz(
                (ox + plate[0] * 0.5) as f32 + shift.x,
                (oy + plate[1] * 0.5) as f32 + shift.y,
                -0.5,
            ),
            PrintPlate,
        ));
    }

    // Pass 2b: place each piece at its plate cell + in-plate offset, applying the packer's 90° swap
    // when it rotated the footprint to landscape (matches `bambu::export_plates_to`'s re-seat), seated
    // on z=0.
    for (i, pl) in placements.iter().enumerate() {
        let rot = if pl.rotated {
            Quat::from_rotation_z(std::f32::consts::FRAC_PI_2) * rots[i]
        } else {
            rots[i]
        };
        let (qmin, _) = rotated_bounds(&pieces[i].1.mesh.positions, rot);
        let [cx, cy] = piece_corner(&layout, cols, pl);
        let t = Vec3::new(
            cx as f32 + shift.x - qmin.x,
            cy as f32 + shift.y - qmin.y,
            -qmin.z,
        );
        // HSL rainbow, retuned for the navy well: +25° phase steers pieces off the blue wedge (so a
        // blue piece never sinks into the #0f182d bg) and lightness 0.62 keeps them bright; 47° stride
        // still separates N pieces.
        let mat = materials.add(StandardMaterial {
            base_color: Color::hsl((i as f32 * 47.0 + 25.0) % 360.0, 0.58, 0.62),
            perceptual_roughness: 0.7,
            ..default()
        });
        commands.spawn((
            Mesh3d(meshes.add(build_mesh(&pieces[i].1.mesh))),
            MeshMaterial3d(mat),
            Transform {
                translation: t,
                rotation: rot,
                ..default()
            },
            PrintPiece((pieces[i].0, pieces[i].1.piece, pieces[i].1.comp)),
        ));
    }
    // Frame the whole grid ONLY when the pieces are freshly (re)laid — the cache changed (preview
    // entered / re-rendered), NOT every `parts` tick. `parts` is dirtied every frame (panel_ui derefs
    // it), so re-framing on it would stomp a wheel-zoom (which writes o.radius) the very next frame:
    // orbit still works (yaw/pitch untouched) but zoom snaps back and the view "fights" you. A manual
    // re-orient re-packs the pieces but must not yank the camera.
    if cache.is_changed() {
        let span = ((gx1 - gx0) as f32)
            .max((gy1 - gy0) as f32)
            .max(bb_z)
            .max(80.0);
        for mut o in &mut cams {
            o.target = Vec3::new(0.0, 0.0, bb_z * 0.4);
            o.radius = span * 1.3;
        }
    }
    let n = pieces.len();
    let pl = if plate_n == 1 {
        "1 plate".to_string()
    } else {
        format!("{plate_n} plates")
    };
    status.0 = if down > 0 {
        format!(
            "{n} pieces on {pl}, {down} onion{} -> bolt (this orientation)",
            if down == 1 { "" } else { "s" }
        )
    } else {
        format!("{n} pieces on {pl}, onions print clean")
    };
}

/// Click a piece's face in the preview to lay that face on the bed: the new build-up is the
/// model-space direction opposite the clicked face (the piece's current rotation maps model→world,
/// so invert it to bring the hit normal back to model space). Recorded as a manual override.
pub(crate) fn orient_piece_on_click(
    ev: On<Pointer<Click>>,
    print: Res<PrintView>,
    pieces: Query<(&PrintPiece, &Transform)>,
    mut parts: ResMut<Parts>,
) {
    if !print.0 || ev.event.button != PointerButton::Primary {
        return;
    }
    let (Ok((pp, tf)), Some(world_n)) = (pieces.get(ev.entity), ev.event.hit.normal) else {
        return;
    };
    let up_model = -(tf.rotation.inverse() * world_n);
    // The PrintId carries the part index — route the manual override to THAT part's orient (co-pack).
    let (part, slab, comp) = pp.0;
    if let Some(p) = parts.0.get_mut(part) {
        p.orient
            .set_manual((slab, comp), up_model.normalize_or_zero().to_array());
    }
}

/// AABB of `positions` after applying `rot` (the print-up rotation), for shelf-packing the piece.
pub(crate) fn rotated_bounds(positions: &[[f32; 3]], rot: Quat) -> (Vec3, Vec3) {
    let mut it = positions.iter().map(|p| rot * Vec3::from_array(*p));
    let first = it.next().unwrap_or(Vec3::ZERO);
    let (mut min, mut max) = (first, first);
    for v in it {
        min = min.min(v);
        max = max.max(v);
    }
    (min, max)
}

/// Between-piece + edge spacing left on the export plates (mm).
pub(crate) const PLATE_GAP: f64 = 5.0;

/// The in-flight desktop Save-As export (W.3.32): the native Save dialog + the 3mf write run off-thread
/// (rfd's dialog can't block Bevy's event loop), yielding the status message. Empty until a windowed
/// Export fires; the headless harness never uses it (it writes to a fixed path with no dialog). Present
/// but inert on the web — that export downloads a Blob, no dialog/task.
#[derive(Resource, Default)]
pub(crate) struct ExportJob(pub(crate) Option<Task<Result<String, String>>>);

/// Land the Save-As export: report where it saved, an error, or the cancel. Both outcomes touch only the
/// status line (gui-reactive-standard). No-op on the web (no task is ever spawned there).
pub(crate) fn poll_export(mut job: ResMut<ExportJob>, mut status: ResMut<Status>) {
    let Some(task) = job.0.as_mut() else {
        return;
    };
    let Some(result) = block_on(future::poll_once(task)) else {
        return;
    };
    job.0 = None;
    match result {
        Ok(msg) => {
            status.0 = msg;
            info!("{}", status.0);
        }
        Err(e) => status.0 = e,
    }
}

/// Export the print-oriented pieces as a Bambu multi-plate project `.3mf`. In the windowed app it pops a
/// native Save-As dialog (W.3.32 — the expected UX, esp. for a web-opened model with no on-disk home);
/// the headless harness (no window) writes to a fixed path inline. The bed comes from the loaded scene, so
/// it must match the printer the project opens on (Bambu bins pieces to plates by position).
pub(crate) fn export_plates_action(
    mut ev: MessageReader<PanelCmd>,
    pieces: Res<PrintPieces>,
    parts: Res<Parts>,
    scene: Res<SceneCfg>,
    #[cfg(not(target_arch = "wasm32"))] windows: Query<&Window>,
    #[cfg(not(target_arch = "wasm32"))] mut export_job: ResMut<ExportJob>,
    // Z.3.11: the web download's name. Native reads `scene.source`, which the browser doesn't have —
    // the DOCUMENT is the only name there is.
    #[cfg(target_arch = "wasm32")] project: Res<crate::project::ProjectDoc>,
    mut status: ResMut<Status>,
) {
    if !ev.read().any(|c| *c == PanelCmd::Export) {
        return;
    }
    let Some(list) = pieces.0.as_ref().filter(|l| !l.is_empty()) else {
        status.0 = "no pieces to export — slice first".into();
        return;
    };
    // Co-pack ALL parts' pieces (T.2b.4): each piece's build-up resolves against ITS OWN part's
    // orient (manual override if set, else the auto-pick); bambu bin-packs the flat list onto shared
    // plates, re-seating every piece so cross-part model positions don't matter.
    let refs: Vec<&fab::PiecePrint> = list.iter().map(|(_, pp)| pp).collect();
    let ups: Vec<[f64; 3]> = list
        .iter()
        .map(|(part, pp)| {
            let u = parts.0[*part].orient.up_or((pp.piece, pp.comp), pp.up);
            [u[0] as f64, u[1] as f64, u[2] as f64]
        })
        .collect();
    let bed = [scene.bed[0] as f64, scene.bed[1] as f64]; // narrows where pieces pack
    // The printer the file names (TH.6): every export carries one, or says why it can't.
    let target = match scene.bambu() {
        Ok(t) => t,
        Err(e) => {
            status.0 = format!("export failed: {e}");
            return;
        }
    };
    // Which printer, and from where: a Finder-launched app takes the built-in while a repo run reads
    // printers.toml, so the status says which one the file names.
    let on = scene
        .printer
        .as_ref()
        .map(|t| format!("{} ({})", t.name, t.source))
        .unwrap_or_default();
    // Delivery splits per platform (W.3.13): native writes next to the source (BambuStudio opens it
    // from there); the browser has NO fs — the .3mf zips into memory and lands as a Blob download.
    // Same layout/pack/emit either way (`bambu::export_plates_to` under both).
    #[cfg(not(target_arch = "wasm32"))]
    {
        let stem = scene
            .source
            .as_ref()
            .and_then(|s| s.file_stem())
            .and_then(|n| n.to_str())
            .unwrap_or("model");
        let filename = format!("{stem}-plates.3mf");

        // Headless harness (no window) → write to a fixed path inline; a Save-As dialog would hang it.
        if windows.is_empty() {
            let out = match &scene.source {
                Some(s) => s.with_file_name(&filename),
                None => scene.tmp.join(&filename),
            };
            match fab::export_plates(&refs, &ups, target, bed, PLATE_GAP, &out) {
                Ok(sum) => {
                    status.0 = format!(
                        "exported {} piece(s) on {} plate(s) for {on}, {}% full -> {}",
                        sum.pieces,
                        sum.plates,
                        (sum.fill * 100.0).round() as i32,
                        out.display()
                    );
                    info!("{}", status.0);
                }
                Err(e) => status.0 = format!("export failed: {e:#}"),
            }
            return;
        }

        // Windowed: pop a native Save-As. Build the bytes HERE (the piece borrows can't cross into the
        // task), then dialog + write off-thread so rfd doesn't block Bevy's event loop.
        if export_job.0.is_some() {
            status.0 = "already exporting…".into();
            return;
        }
        let (sum, bytes) = match fab::export_plates_bytes(&refs, &ups, target, bed, PLATE_GAP) {
            Ok(x) => x,
            Err(e) => {
                status.0 = format!("export failed: {e:#}");
                return;
            }
        };
        let summary = (sum.pieces, sum.plates, (sum.fill * 100.0).round() as i32);
        let dir = scene
            .source
            .as_ref()
            .and_then(|s| s.parent())
            .map(|p| p.to_path_buf());
        export_job.0 = Some(AsyncComputeTaskPool::get().spawn(async move {
            let mut dlg = rfd::AsyncFileDialog::new()
                .add_filter("Bambu 3mf", &["3mf"])
                .set_file_name(&filename);
            if let Some(d) = dir {
                dlg = dlg.set_directory(d);
            }
            let Some(handle) = dlg.save_file().await else {
                return Err("export cancelled".to_string());
            };
            let path = handle.path();
            std::fs::write(path, &bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
            Ok(format!(
                "exported {} piece(s) on {} plate(s) for {on}, {}% full -> {}",
                summary.0,
                summary.1,
                summary.2,
                path.display()
            ))
        }));
        status.0 = "export: choose where to save…".into();
    }
    #[cfg(target_arch = "wasm32")]
    {
        // Z.3.11: name it after the DOCUMENT, matching native's `<source stem>-plates.3mf`. It used to
        // be the literal `plates.3mf` for every model, so exporting two projects in a session left you
        // with `plates.3mf` and `plates (1).3mf` in Downloads with nothing to tell them apart.
        let stem = project.doc_stem().unwrap_or_else(|| "model".into());
        let filename = format!("{stem}-plates.3mf");
        match fab::export_plates_bytes(&refs, &ups, target, bed, PLATE_GAP) {
            Ok((sum, bytes)) if crate::web_host::download_bytes(&filename, "model/3mf", &bytes) => {
                status.0 = format!(
                    "exported {} piece(s) on {} plate(s) for {on}, {}% full -> {filename} downloaded",
                    sum.pieces,
                    sum.plates,
                    (sum.fill * 100.0).round() as i32,
                );
                info!("{}", status.0);
            }
            Ok(_) => status.0 = "export failed: browser download did not start".into(),
            Err(e) => status.0 = format!("export failed: {e:#}"),
        }
    }
}

/// Where the print preview puts a packed piece's footprint min-corner (before centring the grid): the
/// SAME world point the export writes as that piece's build item (TH.6), so the preview can't drift
/// from the file Bambu bins.
pub(crate) fn piece_corner(
    layout: &fab_scad::pack::PlateLayout,
    cols: usize,
    pl: &fab_scad::pack::Placement,
) -> [f64; 2] {
    let [ox, oy] = layout.pack_origin(pl.plate, cols);
    [ox + pl.x, oy + pl.y]
}

/// Co-pack the current print pieces into a Bambu multi-plate `.3mf` (bytes) for the web save-back's
/// plate variant (W.3.18) — the same layout/pack/emit as the Export button, factored so `save_action`
/// doesn't re-plumb the ref/ups + printer. `None` when nothing is staged yet (no pieces sliced/oriented)
/// OR the pack fails: the plate is best-effort, it must never sink the mesh + source upload.
#[cfg(target_arch = "wasm32")]
pub(crate) fn plate_3mf_bytes(
    pieces: &PrintPieces,
    parts: &Parts,
    scene: &SceneCfg,
) -> Option<Vec<u8>> {
    let list = pieces.0.as_ref().filter(|l| !l.is_empty())?;
    let refs: Vec<&fab::PiecePrint> = list.iter().map(|(_, pp)| pp).collect();
    let ups: Vec<[f64; 3]> = list
        .iter()
        .map(|(part, pp)| {
            let u = parts.0[*part].orient.up_or((pp.piece, pp.comp), pp.up);
            [u[0] as f64, u[1] as f64, u[2] as f64]
        })
        .collect();
    let bed = [scene.bed[0] as f64, scene.bed[1] as f64];
    fab::export_plates_bytes(&refs, &ups, scene.bambu().ok()?, bed, PLATE_GAP)
        .ok()
        .map(|(_, bytes)| bytes)
}

/// Reactively recompute the co-pack preview summary (U.3.5) whenever the print pieces or their
/// orientations change — the Export tab's `plates · pieces · fits WxH` metric, no button. Cheap: a
/// footprint-only bin-pack (`fab::copack_summary`), no 3mf written. Clears the summary when there are
/// no pieces (or none fit the bed). Guards stale part indices — it runs on ANY `parts` change, which
/// can briefly precede `PrintPieces` being rebuilt.
pub(crate) fn estimate_copack(
    pieces: Res<PrintPieces>,
    parts: Res<Parts>,
    scene: Res<SceneCfg>,
    mut copack: ResMut<CoPack>,
) {
    if !pieces.is_changed() && !parts.is_changed() && !scene.is_changed() {
        return; // scene.is_changed() re-packs when the printer bed is resized on the Parts tab
    }
    copack.bed = [scene.bed[0], scene.bed[1]]; // the copack display grid is x/y only
    let Some(list) = pieces.0.as_ref().filter(|l| !l.is_empty()) else {
        copack.summary = None;
        return;
    };
    // Co-pack ALL parts' pieces, each build-up resolved against its OWN part's orient. Skip a piece
    // whose part index is momentarily out of range (PrintPieces stale vs a just-changed Parts).
    let (refs, ups): (Vec<&fab::PiecePrint>, Vec<[f64; 3]>) = list
        .iter()
        .filter_map(|(part, pp)| {
            parts.0.get(*part).map(|p| {
                let u = p.orient.up_or((pp.piece, pp.comp), pp.up);
                (pp, [u[0] as f64, u[1] as f64, u[2] as f64])
            })
        })
        .unzip();
    copack.summary = scene
        .layout()
        .ok()
        .and_then(|layout| fab::copack_summary(&refs, &ups, &layout, PLATE_GAP).ok());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An axis-aligned box as a preview mesh (unwelded triangles), min corner at the origin.
    fn box_mesh(w: f32, d: f32, h: f32) -> fab_scad::stl::StlMesh {
        let v = [
            [0.0, 0.0, 0.0],
            [w, 0.0, 0.0],
            [w, d, 0.0],
            [0.0, d, 0.0],
            [0.0, 0.0, h],
            [w, 0.0, h],
            [w, d, h],
            [0.0, d, h],
        ];
        let tris: [[usize; 3]; 12] = [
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
        let positions: Vec<[f32; 3]> = tris.iter().flat_map(|t| t.map(|i| v[i])).collect();
        let normals = vec![[0.0f32, 0.0, 1.0]; positions.len()];
        fab_scad::stl::StlMesh { positions, normals }
    }

    /// TH.6: across 8 plates (3 columns, rows into -Y), every piece's preview corner IS the build
    /// item the export writes for it.
    #[test]
    fn preview_corners_are_the_exported_build_items() {
        let printer = crate::scene::builtin_printer().unwrap();
        let target = printer.bambu().unwrap();
        let bed = [300.0, 320.0];
        let layout = target.layout(bed);
        let pieces: Vec<fab::PiecePrint> = (0..8)
            .map(|_| fab::PiecePrint {
                piece: [0, 0, 0],
                comp: 0,
                mesh: box_mesh(280.0, 290.0, 5.0),
                up: [0.0, 0.0, 1.0],
            })
            .collect();
        let refs: Vec<&fab::PiecePrint> = pieces.iter().collect();
        let ups = vec![[0.0, 0.0, 1.0]; pieces.len()];
        let (sum, bytes) = fab::export_plates_bytes(&refs, &ups, target, bed, PLATE_GAP).unwrap();
        assert_eq!(sum.plates, 8);

        // The writer stores entries uncompressed: its build items are readable straight off the bytes.
        let text = String::from_utf8_lossy(&bytes);
        let mut items: Vec<[f64; 2]> = text
            .lines()
            .filter(|l| l.contains("<item "))
            .map(|l| {
                let xf: Vec<f64> = l
                    .split("transform=\"")
                    .nth(1)
                    .and_then(|r| r.split('"').next())
                    .unwrap()
                    .split_whitespace()
                    .map(|v| v.parse().unwrap())
                    .collect();
                [xf[9], xf[10]]
            })
            .collect();

        let foots = vec![fab_scad::pack::Footprint { w: 280.0, h: 290.0 }; pieces.len()];
        let placements = fab_scad::pack::pack(&foots, layout.pack_size(), PLATE_GAP).unwrap();
        let cols = fab_scad::pack::grid_cols(placements.len());
        let mut corners: Vec<[f64; 2]> = placements
            .iter()
            .map(|pl| piece_corner(&layout, cols, pl))
            .collect();
        let by_pos = |a: &[f64; 2], b: &[f64; 2]| a.partial_cmp(b).unwrap();
        items.sort_by(by_pos);
        corners.sort_by(by_pos);
        assert_eq!(items.len(), corners.len());
        for (i, c) in items.iter().zip(&corners) {
            assert!(
                (i[0] - c[0]).abs() < 1e-6 && (i[1] - c[1]).abs() < 1e-6,
                "export item {i:?} vs preview corner {c:?}"
            );
        }
    }
}
