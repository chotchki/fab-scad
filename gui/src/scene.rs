//! Scene/environment spawning + the STL->Bevy mesh plumbing every mode shares.

use crate::*;

/// Point the asset server at this crate's `assets/` (where the icon font lives), regardless of CWD.
/// Dev builds use the baked crate path; a packaged .app doesn't have it, so fall back to `assets/`
/// next to the executable, then the bundle's `Contents/Resources/assets`.
pub(crate) fn assets_dir() -> AssetPlugin {
    let dev = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/assets"));
    let file_path = if dev.exists() {
        dev.to_path_buf()
    } else {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(Path::to_path_buf))
            .unwrap_or_default();
        let bundled = exe_dir.join("../Resources/assets");
        if bundled.exists() {
            bundled
        } else {
            exe_dir.join("assets")
        }
    };
    AssetPlugin {
        file_path: file_path.to_string_lossy().into_owned(),
        ..default()
    }
}

/// The primary-window config the windowed app runs under (W.3.5). On wasm it binds Bevy to the page's
/// `<canvas id="fab-gui">` and tracks its parent's size (the hosting document owns layout); on desktop
/// it's the default OS window. Same builder, both targets — a canvas swap, not a second app.
pub(crate) fn window_plugin() -> WindowPlugin {
    #[cfg(target_arch = "wasm32")]
    {
        WindowPlugin {
            primary_window: Some(Window {
                // The page provides <canvas id="fab-gui"> BEFORE init() — missing = panic (see
                // gui/web/index.html + docs/web-embed.md). fit_canvas_to_parent tracks the parent's size.
                canvas: Some("#fab-gui".into()),
                fit_canvas_to_parent: true,
                ..default()
            }),
            ..default()
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        WindowPlugin::default()
    }
}

/// The demo the wasm app renders when it boots without a source (W.3.6). INCLUDEs the packed demo lib
/// (`fabdemo.scad`) so it exercises the Stage-2 lib-closure fetch — the app pulls fabdemo.scad from
/// libs.json and hands it to the worker, proving real include-using models render on the web.
#[cfg(target_arch = "wasm32")]
pub(crate) const WEB_DEMO: &str = "\
// fab-gui on the web — a bracket from the demo library (exercises the include-closure fetch)\n\
$fn = $preview ? 24 : 64;\n\
include <fabdemo.scad>\n\
fab_bracket();\n";

#[allow(clippy::too_many_arguments)] // a Bevy startup system — params are dependencies, not a smell
pub(crate) fn setup_windowed(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))] mut scene: ResMut<SceneCfg>,
    mut job: ResMut<Job>,
    mut status: ResMut<Status>,
    mut gizmo_cfg: ResMut<GizmoConfigStore>,
    mut editor: ResMut<EditorBuf>,
    mut project: ResMut<crate::project::ProjectDoc>,
    // On wasm the native boot block (its only user) is cfg'd out; the `?model=` fetch sets it later.
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut, unused_variables))]
    mut pending_config: ResMut<PendingConfig>,
    #[cfg(target_arch = "wasm32")] mut model_fetch: ResMut<crate::jobs::ModelFetch>,
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut, unused_variables))] mut doc_state: ResMut<
        DocState,
    >,
    pool: Res<GeomPool>,
) {
    spawn_environment(&mut commands, &mut meshes, &mut materials, &scene);
    // Seed the file-tab + editor from the launch source (U.3.2): a folder pick repopulates both. The
    // source's fab:config block (W.3.8) is stripped from the buffer + stashed for poll_job to apply.
    // Phase Z / Z.3.6 + SW.3: a launched `.scad` opens as a loose PROJECT rooted at its own REAL folder
    // and homed at the real file, so Save writes back in place. The render rides `Source::Pack` — the
    // doc's live buffers ARE the render truth — so no temp shadow exists and the preview writes nothing.
    // TG.2: a `.scadproj` launch argument unpacks + opens as the project (it used to be dropped by the
    // arg picker, leaving a document-less app), and either kind goes through `adopt` like the Open
    // dialog. TG.5: a boot always ends holding an owned document — no argument or a failed one falls
    // back to an `untitled.scad` or the named file (`file_ops::boot_document`). Boot kicks its own
    // render below, so `source` is re-aimed at the entry's path there rather than via a `SwitchFile`.
    #[cfg(not(target_arch = "wasm32"))]
    let boot_err = crate::file_ops::boot_document(
        &mut project,
        &mut editor,
        &mut pending_config,
        &mut scene,
        &mut status,
        &mut doc_state,
    );
    // Web boot source (W.3.6 + W.3.12): a `?model=<url>` page parameter fetches that .scad into the
    // editor (poll_model_fetch lands it — async, so the fetch spawns here and the seed happens there);
    // without one, seed the NO-INCLUDE demo and arm the debounced preview, so the geom Worker renders
    // it (the browser's source is the buffer, not a path).
    #[cfg(target_arch = "wasm32")]
    if scene.source.is_none() {
        if let Some(url) = crate::web_host::query_param("model") {
            status.0 = format!("fetching {url}");
            // Z.3.9: keep the URL, not a name derived from it — `poll_model_fetch` names the document
            // from the response's `Content-Disposition` and only falls back to this basename.
            model_fetch.url = url.clone();
            model_fetch.task = Some(
                bevy::tasks::AsyncComputeTaskPool::get()
                    // Z.3.4: fetch BYTES — a `?model=` may point at a `.scadproj` (a zip), which
                    // `fetch_text`'s UTF-8 lossy decode would corrupt. A `.scad` round-trips fine.
                    .spawn(async move { crate::web_host::fetch_bytes(&url).await }),
            );
        } else {
            // Z.3.10 + TG.2: the buffer must be OWNED by the demo document (path AND id) — the flush
            // before a switch only writes back a buffer the document holds, and a demo seeded without
            // that silently dropped whatever had been typed into it on the first switch away.
            // `adopt` hydrates + stamps it; a `Fresh` demo posts no "opened" line.
            crate::file_ops::adopt(
                &mut project,
                &mut editor,
                &mut pending_config,
                &mut scene.source,
                &mut status,
                &mut doc_state,
                crate::project::ProjectDoc::single(
                    "demo.scad",
                    WEB_DEMO,
                    crate::project::ProjectHome::Fresh,
                ),
            );
            editor.edited_at = Some(0.0);
        }
    }
    let radius = scene.bed[0].max(scene.bed[1]).max(80.0);
    // Two cameras: a full-window UI camera (draws the panel + clears the dark bg) and the 3D camera,
    // whose viewport `split_viewport` insets to the right of the panel so the model centres in the
    // VISIBLE area. UI layout follows a camera's viewport, so the panel needs its own full-window one.
    // The 3D camera renders FIRST (order 0) and clears the dark bg in its inset; the UI camera renders
    // on top (order 1, no clear) so panel + dimension NUMBERS sit over the model and cut-plane
    // overlays instead of being occluded by them.
    commands.spawn((
        Camera2d,
        Camera {
            order: 1,
            clear_color: bevy::camera::ClearColorConfig::None,
            ..default()
        },
        bevy::ui::IsDefaultUiCamera,
        // U.3.9: the primary egui context lives HERE, explicitly. Auto-created, bevy_egui attaches
        // it to the "first found" camera — a registration-order lottery that can (and did) land on
        // the Camera3d, whose `split_viewport`-inset viewport becomes egui's screen_rect: the whole
        // UI then draws inset by one seam (the left/top black margin). egui's rect must derive from
        // a camera that always covers the window.
        PrimaryEguiContext,
    ));
    commands.spawn((
        Camera3d::default(),
        Camera {
            order: 0,
            ..default()
        },
        Transform::default(),
        Orbit {
            yaw: -0.7,
            pitch: 0.5,
            radius,
            target: Vec3::ZERO,
        },
        // Renders the model (layer 0) AND the gizmos (layer 1). Keeping gizmos on layer 1 means the
        // full-window Camera2d (layer 0) never re-draws them as flat 2D ghosts — the phantom
        // dimension bracket was exactly that: the 3D leader ortho-projected by the UI camera.
        RenderLayers::from_layers(&[0, 1]),
    ));
    // 3D gizmos live on layer 1 so ONLY the 3D camera draws them (see the Camera3d note above).
    gizmo_cfg
        .config_mut::<DefaultGizmoConfigGroup>()
        .0
        .render_layers = RenderLayers::layer(1);
    // Seed the camera-restore slot with the startup pose, so a mode entered before the first
    // normal-view frame still has something to hand back (manage_view_camera).
    commands.insert_resource(PrevCam(Some((-0.7, 0.5, radius, Vec3::ZERO))));
    // Render the model's parts off-thread; poll_job seeds each part + its first cut when bounds land.
    // Native: the project pack (live buffers, SW.3); wasm (or no project): the path/buffer flows.
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::jobs::kick_render_pack(&pool, &mut job, &mut status, &scene, &project, None, true);
        if let Some(e) = boot_err {
            status.0 = e;
        }
    }
    #[cfg(target_arch = "wasm32")]
    kick_render(&pool, &mut job, &mut status, &scene, true);
}

/// Drop the bed slab so its top meets the model's Z-floor — the model rests on the bed instead of
/// dipping below it (its native coords needn't put the bottom at z=0). Runs when the bounds change.
pub(crate) fn seat_bed(
    parts: Res<Parts>,
    active_part: Res<ActivePart>,
    mut beds: Query<&mut Transform, With<Bed>>,
) {
    if !parts.is_changed() {
        return;
    }
    let bounds = &parts.0[active_part.0].bounds;
    let Some((min, _)) = bounds.0 else {
        return;
    };
    for mut t in &mut beds {
        t.translation.z = min.z - 0.5; // the slab is 1.0 thick → its top lands at min.z
    }
}

/// React to a printer-bed change (the Parts-tab X/Y/Z fields, or a model's `fab:config` printer landing
/// at load): rebuild the slab mesh to the new footprint, and RE-ARM auto-plan for every part that has no
/// user cuts so `kick_auto_plan` re-decides whole-vs-cut against the new bed (a part that already carries
/// cuts is left alone — "Reset to auto" re-derives it). Gated on a REAL change (`SceneCfg` is only written
/// on a genuine edit/config-load, never every frame), so the re-arm doesn't thrash. On wasm the re-arm is
/// inert (auto-plan lands via the Worker), but the slab still needs resizing there.
pub(crate) fn resize_bed(
    scene: Res<SceneCfg>,
    mut parts: ResMut<Parts>,
    mut beds: Query<&mut Mesh3d, With<Bed>>,
    mut meshes: ResMut<Assets<Mesh>>,
) {
    if !scene.is_changed() {
        return;
    }
    for mut mesh in &mut beds {
        mesh.0 = meshes.add(Cuboid::new(scene.bed[0], scene.bed[1], 1.0));
    }
    for part in &mut parts.0 {
        if part.cuts.list.is_empty() {
            part.auto_planned.0 = None; // re-check whole-vs-cut against the resized bed
        }
    }
}

/// TG.7: the desktop window title names the open document — `bracket.scadproj (unsaved) — fab-scad`
/// ([`doc_view::window_title`](crate::doc_view::window_title)). Written ONLY when the string changes:
/// bevy_winit calls `set_title` for every changed `Window`, and the comparison reads through `Deref`, so
/// an unchanged frame never marks it. Native only — on the web the host page owns `<title>`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn sync_window_title(
    project: Res<crate::project::ProjectDoc>,
    doc: Res<DocState>,
    mut windows: Query<&mut Window, With<bevy::window::PrimaryWindow>>,
) {
    let Ok(mut window) = windows.single_mut() else {
        return; // the offscreen harnesses run windowless
    };
    let title = crate::doc_view::window_title(&project, doc.dirty);
    if window.title != title {
        window.title = title;
    }
}

// ---- shared scene ---------------------------------------------------------------------
/// The bed + lights (everything but the model + cut planes, which load via a job / synchronously).
pub(crate) fn spawn_environment(
    commands: &mut Commands,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    cfg: &SceneCfg,
) {
    commands.spawn((
        Mesh3d(meshes.add(Cuboid::new(cfg.bed[0], cfg.bed[1], 1.0))),
        MeshMaterial3d(materials.add(StandardMaterial {
            base_color: theme::BED_SLATE,
            ..default()
        })),
        Transform::from_xyz(0.0, 0.0, -0.5),
        Bed,
    ));
    commands.spawn((
        DirectionalLight {
            illuminance: 6000.0,
            ..default()
        },
        Transform::from_xyz(80.0, -120.0, 160.0).looking_at(Vec3::ZERO, Vec3::Z),
    ));
    commands.spawn((
        DirectionalLight {
            illuminance: 2000.0,
            ..default()
        },
        Transform::from_xyz(-120.0, 100.0, 60.0).looking_at(Vec3::ZERO, Vec3::Z),
    ));
    // Ambient FILL so no face ever renders near-black. Both key lights come from ABOVE, so an upright
    // piece (the print-orientation preview stands parts on end) had its vertical faces catching almost
    // nothing — Bevy's default ambient is only 80, ~1% of the key. A generous fill keeps the model
    // readable at any orientation on both platforms (the desktop/wasm illumination gap chotchki hit —
    // desktop happened to be a FLAT part catching the key, wasm an upright one that wasn't). W.3.36.
    commands.insert_resource(GlobalAmbientLight {
        brightness: 1800.0,
        ..default()
    });
}

/// Load an STL into a mesh and its AABB (None on failure → placeholder mesh, no bounds).
pub(crate) fn mesh_and_bounds(
    meshes: &mut Assets<Mesh>,
    stl: &Path,
) -> (Handle<Mesh>, Option<(Vec3, Vec3)>) {
    match stl::load_stl(stl) {
        Ok(s) => {
            info!("loaded {} ({} tris)", stl.display(), s.positions.len() / 3);
            (meshes.add(build_mesh(&s)), aabb_of(&s))
        }
        Err(e) => {
            error!("loading {}: {e:#}", stl.display());
            (meshes.add(Cuboid::new(60.0, 40.0, 30.0)), None)
        }
    }
}

/// Build a mesh from in-memory STL bytes (the geometry service's render/reslice output, W.3.3) —
/// the byte twin of [`mesh_and_bounds`], with no disk round-trip. Bounds come from the wire bbox, so
/// this returns only the handle. A parse failure falls back to a placeholder box (and logs).
/// Carries the model's own COLOR (SX.3). `colors` is one entry per STL corner — the shape
/// [`Solid::to_stl_with_colors`] emits — so it drops straight onto `ATTRIBUTE_COLOR` alongside the
/// positions with no re-indexing. An outer `None` (or a length that doesn't match the parsed corner
/// count, which would mean the wire and the mesh disagree) leaves the mesh uncolored and
/// [`part_material`] paints it the default gold.
///
/// TWO conversions happen here, both load-bearing (SY.3):
///
/// 1. An UNPAINTED corner (inner `None`) becomes [`theme::MODEL_GOLD`] — the same default the
///    fully-uncolored branch uses, so the uncolored half of a MIXED model reads identically to a
///    model with no colors at all. The kernel deliberately doesn't pick this: "what does uncolored
///    look like" is the viewer's question. Before SY.2 there was no way to ASK it — Manifold's
///    zero-fill made unpainted geometry indistinguishable from `color("transparent")`, and the
///    viewport painted it opaque black.
/// 2. sRGB → LINEAR. Bevy reads `ATTRIBUTE_COLOR` as linear, while `color("blue")` and our theme
///    constants are sRGB. Skipping this is invisible on primary colors — 0 and 1 are fixed points of
///    the transfer curve, which is exactly why `frame_upper`'s blue/white hid it — and washes out
///    every mid-tone.
pub(crate) fn mesh_from_bytes(
    meshes: &mut Assets<Mesh>,
    bytes: &[u8],
    colors: Option<&[Option<[f32; 4]>]>,
) -> Handle<Mesh> {
    match stl::load_stl_bytes(bytes) {
        Ok(s) => {
            let mut mesh = build_mesh(&s);
            if let Some(cs) = colors.filter(|c| c.len() == s.positions.len()) {
                let gold = theme::MODEL_GOLD.to_linear().to_f32_array();
                let linear: Vec<[f32; 4]> = cs
                    .iter()
                    .map(|c| {
                        c.map_or(gold, |[r, g, b, a]| {
                            Color::srgba(r, g, b, a).to_linear().to_f32_array()
                        })
                    })
                    .collect();
                mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, linear);
            }
            meshes.add(mesh)
        }
        Err(e) => {
            error!("parsing service STL ({} bytes): {e:#}", bytes.len());
            meshes.add(Cuboid::new(60.0, 40.0, 30.0))
        }
    }
}

pub(crate) fn aabb_of(s: &stl::StlMesh) -> Option<(Vec3, Vec3)> {
    let mut iter = s.positions.iter().map(|p| Vec3::from_array(*p));
    let first = iter.next()?;
    let (mut min, mut max) = (first, first);
    for v in iter {
        min = min.min(v);
        max = max.max(v);
    }
    Some((min, max))
}

pub(crate) fn load_model(meshes: &mut Assets<Mesh>, stl: Option<&Path>) -> Handle<Mesh> {
    match stl {
        Some(p) if p.exists() => mesh_and_bounds(meshes, p).0,
        _ => meshes.add(Cuboid::new(60.0, 40.0, 30.0)),
    }
}

/// The Model view's material (SX.3). `colored` says the mesh carries `ATTRIBUTE_COLOR` — the model's
/// own `color()`/`color_this()`. Bevy MULTIPLIES `base_color` by the vertex color, so a colored mesh
/// needs a WHITE base or every model color would come out tinted gold; an uncolored one keeps
/// [`theme::MODEL_GOLD`], which is what the viewport has always shown and what a plain `cube(10);`
/// should still look like. Roughness stays put either way so the lighting reads the same.
pub(crate) fn part_material(
    materials: &mut Assets<StandardMaterial>,
    colored: bool,
) -> Handle<StandardMaterial> {
    materials.add(StandardMaterial {
        base_color: if colored {
            Color::WHITE
        } else {
            theme::MODEL_GOLD
        },
        perceptual_roughness: 0.7,
        ..default()
    })
}

pub(crate) fn build_mesh(s: &stl::StlMesh) -> Mesh {
    let n = s.positions.len() as u32;
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, s.positions.clone())
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, s.normals.clone())
    .with_inserted_indices(Indices::U32((0..n).collect()))
}

/// The target printer (TH.6): the nearest `printers.toml` walking up from the CWD (a dev run inside the
/// repo), else the built-in default. A Finder-launched `.app` starts in `/` and the web has no CWD, so
/// both land on the built-in, which is the point: before TH they exported a config naming no printer,
/// and Bambu 2.8.2 dropped its plates. A broken `printers.toml` warns and falls back, it doesn't block.
pub(crate) fn resolve_printer() -> Result<fab_scad::printers::Target, String> {
    resolve_printer_from(std::env::current_dir().ok())
}

/// [`resolve_printer`] walking up from `start` (testable without touching the process CWD).
pub(crate) fn resolve_printer_from(
    start: Option<PathBuf>,
) -> Result<fab_scad::printers::Target, String> {
    let mut dir = start;
    while let Some(d) = dir {
        let toml = d.join("printers.toml");
        if toml.exists() {
            match fab_scad::printers::resolve_toml(Some(&toml), None) {
                Ok(t) => return Ok(t),
                Err(e) => {
                    warn!("{}: {e:#} — using the built-in printer", toml.display());
                    break;
                }
            }
        }
        dir = d.parent().map(Path::to_path_buf);
    }
    builtin_printer()
}

/// The built-in default printer (the H2C), with no `printers.toml` consulted.
pub(crate) fn builtin_printer() -> Result<fab_scad::printers::Target, String> {
    fab_scad::printers::resolve(None, None).map_err(|e| format!("{e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// TH.6: a launch with no printers.toml above it (Finder starts a `.app` in `/`) targets the
    /// built-in H2C; one found above wins; a broken one falls back instead of blocking.
    #[test]
    fn the_printer_comes_from_printers_toml_else_the_builtin() {
        let base = std::env::temp_dir().join(format!("fab_gui_printer_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let deep = base.join("models/thing");
        std::fs::create_dir_all(&deep).unwrap();
        let h2c = resolve_printer_from(Some(deep.clone())).unwrap();
        assert_eq!((h2c.name.as_str(), h2c.bed), ("H2C", [300.0, 320.0, 325.0]));

        std::fs::write(
            base.join("printers.toml"),
            "[[printer]]\nname = \"Mine\"\nbed = [200, 200, 200]\n[printer.bambu]\ntemplate = \"H2C-0.4\"\n",
        )
        .unwrap();
        let mine = resolve_printer_from(Some(deep.clone())).unwrap();
        assert_eq!(
            (mine.name.as_str(), mine.bed),
            ("Mine", [200.0, 200.0, 200.0])
        );

        std::fs::write(base.join("printers.toml"), "[[printer]]\nname = 7\n").unwrap();
        assert_eq!(resolve_printer_from(Some(deep)).unwrap().name, "H2C");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// How many frames the primary `Window` read as changed — what bevy_winit's `set_title` keys on.
    #[derive(Resource, Default)]
    struct Changes(u32);

    fn count_changes(q: Query<(), Changed<Window>>, mut n: ResMut<Changes>) {
        n.0 += q.iter().count() as u32;
    }

    /// TG.7: the title names the document and its unsaved state, and is written ONLY when that string
    /// changes — a per-frame write would mark the window changed (and re-`set_title`) every frame.
    #[test]
    fn window_title_writes_only_on_change() {
        let doc = crate::project::ProjectDoc::single(
            "main.scad",
            "",
            crate::project::ProjectHome::ScadProj("/m/bracket.scadproj".into()),
        );
        let mut app = App::new();
        app.insert_resource(doc)
            .init_resource::<DocState>()
            .init_resource::<Changes>()
            .add_systems(Update, (sync_window_title, count_changes).chain());
        let win = app
            .world_mut()
            .spawn((Window::default(), bevy::window::PrimaryWindow))
            .id();
        let title = |app: &App| app.world().get::<Window>(win).unwrap().title.clone();
        let changes = |app: &App| app.world().resource::<Changes>().0;

        app.update();
        assert_eq!(title(&app), "bracket.scadproj — fab-scad");
        assert_eq!(
            changes(&app),
            1,
            "the spawn + first title land as one change"
        );
        app.update();
        app.update();
        assert_eq!(
            changes(&app),
            1,
            "an unchanged title never re-marks the window"
        );

        app.world_mut().resource_mut::<DocState>().dirty = true;
        app.update();
        assert_eq!(title(&app), "bracket.scadproj (unsaved) — fab-scad");
        app.update();
        assert_eq!(changes(&app), 2, "one write for the one change");
    }
}
