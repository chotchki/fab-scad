//! fab-gui — the slicing GUI (Phase 5.1). A Bevy 0.19 viewport over a model, with the printer
//! bed for reference and an egui control panel. A STACK of cut planes (each draggable in 3D
//! and toggleable on/off) drives `fab` in-process (the shared `fab_scad` lib) ON A BACKGROUND
//! THREAD; Re-slice swaps in the result. The cut stack is the unit a DAG cache will key on:
//! a slice is a pure function of (source, enabled cuts). Modes:
//!
//!   cargo run -p fab-gui -- part.scad                       # windowed: orbit, drag cuts, Re-slice
//!   cargo run -p fab-gui -- part.scad --shot out.png        # windowed self-verify: REAL window capture
//!   cargo run -p fab-gui -- part.scad --screenshot out.png  # headless render to PNG (self-verify)
//!   cargo run -p fab-gui -- part.scad --script "addcut 30; reslice; shot a.png"  # scripted harness

pub(crate) use bevy::ecs::system::SystemParam;
pub(crate) use bevy::{
    app::ScheduleRunnerPlugin,
    asset::{AssetPlugin, RenderAssetUsages},
    camera::{RenderTarget, visibility::RenderLayers},
    image::Image,
    input::mouse::{MouseMotion, MouseScrollUnit, MouseWheel},
    mesh::Indices,
    picking::{
        events::{PointerClick, PointerDrag, PointerDragEnd, PointerDragStart},
        mesh_picking::MeshPickingPlugin,
        pointer::PointerButton,
    },
    prelude::*,
    render::{
        render_resource::{PrimitiveTopology, TextureFormat, TextureUsages},
        view::screenshot::{Screenshot, save_to_disk},
    },
    tasks::{AsyncComputeTaskPool, Task, block_on, futures_lite::future},
    window::ExitCondition,
    winit::WinitPlugin,
};
pub(crate) use bevy_egui::{
    EguiContexts, EguiGlobalSettings, EguiPlugin, EguiPrimaryContextPass, PrimaryEguiContext, egui,
};
pub(crate) use fab_scad::stl;
// The geometry-service WIRE types (W.3): ungated (no kernel), so they name the seam on BOTH targets.
// `SolidId` is the base-solid handle a `Part` holds; the rest are the request/response envelope the
// task bodies drive `GeomPool` with. The Solid itself lives in the service, never here.
pub(crate) use fab_scad::geomsg::{Quality, Request, Response, SolidId, Source, WireConn};
pub(crate) use std::collections::{HashMap, HashSet};
pub(crate) use std::path::{Path, PathBuf};
// The shared geometry types the auto-slice/planner APIs take (J.6 unified on `fab_lang`'s Vec3). Aliased
// `FVec3` so it doesn't shadow Bevy's `Vec3`, which the scene code uses everywhere. Native-only: the sole
// user is `kick_auto_plan`'s bed-overflow pre-check (auto_slice), which is desktop-side (W.3.4).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use fab_lang::{Dims, Vec3 as FVec3};

#[cfg(target_arch = "wasm32")]
mod clipboard; // W.3.29.7 — editor PASTE bridge (bevy_egui's own paste event is dead on desktop web); wasm only
mod config;
mod console; // W.3.16 — the in-app console (echo/warnings + tracing), a bottom-panel expander
mod cover; // W.3.29.3 — the offscreen gallery-cover scene, shared by desktop + web publish
mod customize;
mod cuts;
mod doc_view; // TG.7 — what the GUI says about the open document: card, window title, breadcrumb (pure, table-tested)
mod editor_brackets; // W.3.38 — bracket matching (pure token-based matcher, unit-tested)
mod editor_indent; // W.3.35 — Tab/Shift+Tab re-indents the editor selection (pure transform, unit-tested)
// Z.3.10 — Project-tab document mutations (rename/new/delete/set-entry) as cfg-free, unit-tested pure
// functions. The per-platform handlers are wiring shims over these; the RULES live here.
mod file_ops;
#[cfg(test)]
mod harness_tests;
mod highlight;
mod jobs;
// Web lib-closure delivery (W.3.6 Stage 2) — pure scan/normalize/BFS (native-tested) + the wasm fetch.
#[cfg(any(target_arch = "wasm32", test))]
mod lib_fetch;
mod panel;
mod print;
mod project; // Phase Z — the everything-is-a-project document model (ProjectDoc); EditorBuf is its active-file view
mod publish_dialog; // W.3.29.6 — the Publish dialog (editable title/desc); shared native + web
#[cfg(not(target_arch = "wasm32"))]
mod publish_native; // W.3.28 — desktop Publish via fab's own kernel/renderer (no OpenSCAD); native only
#[cfg(target_arch = "wasm32")]
mod publish_web; // W.3.29.4 — web Publish (fetch + session cookie, no OpenSCAD, no cover yet); wasm only
mod render_quality; // W.3.25.2 — the live view's Draft|Final quality (a global the render kicks read)
#[cfg(not(target_arch = "wasm32"))]
mod settings; // W.3.27 — the desktop Settings modal (hotchkiss.io publish key); native only
// Web save-back target derivation (W.5) — pure URL logic (native-tested), no web-sys. Derives the
// `PUT /media/<ref>/variants` target from the `?model=` deep-link; the wasm boot reads the param.
mod save; // TG.3 — the one save path: plan, DocSnapshot, atomic_write, save_doc_action
#[cfg(any(target_arch = "wasm32", test))]
mod save_target;
mod scene;
mod screenshot;
mod script;
mod state;
mod theme; // W.1 — central egui Visuals/Style + fonts + the 3D palette, ported from hotchkiss.io
#[cfg(target_os = "macos")]
mod update; // TB — macOS self-update: launch check, header badge, prompted install + relaunch
mod view; // U.3.11 — headless script-driven state-assertion tests for the Parts drill
// Web model NAMING (Z.3.9) — pure string logic (native-tested), no web-sys. Prefers the response's
// `Content-Disposition` filename over the `?model=` basename, which is an opaque `media_ref` hash.
#[cfg(any(target_arch = "wasm32", test))]
mod web_name;
#[allow(unused_imports)]
// each module re-exports its whole surface; the builders below use most of it
pub(crate) use {
    cuts::*, jobs::*, panel::*, print::*, scene::*, screenshot::*, script::*, state::*, view::*,
};
// Explicit: an explicit use outranks the globs — bevy_input's `Axis<T>` collides in the prelude.
pub(crate) use state::Axis;

mod fab;
// The native geometry-service transport (W.3.3) — a pool of kernel threads. Uses fab_scad::geomsvc
// (kernel), so native-only; the wasm Worker transport lands at W.3.6. `GeomPool` is the cloneable
// Bevy Resource every render/slice/plan/section op routes through — the ONE geometry path.
#[cfg(not(target_arch = "wasm32"))]
pub mod geom;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use geom::GeomPool;
// wasm's transport (W.3.6): GeomPool talks to the fab-geom Web Worker over postMessage (worker_rpc),
// the transport twin of the native kernel-thread pool — same app systems, a canvas-vs-thread swap.
#[cfg(target_arch = "wasm32")]
pub mod geom_wasm;
#[cfg(target_arch = "wasm32")]
mod web_host;
#[cfg(target_arch = "wasm32")]
mod worker_rpc;
#[cfg(target_arch = "wasm32")]
pub(crate) use geom_wasm::GeomPool;

/// Native entry: parse args + dispatch to the windowed / screenshot / scripted app builder. The wasm
/// build enters through a `#[wasm_bindgen(start)]` on the canvas instead (W.3.2), not here.
pub fn native_entry() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let printer = scene::resolve_printer();
    let bed = printer.as_ref().map(|t| t.bed).unwrap_or([256.0; 3]);
    // Absolute, so the document's home (what Save writes, what the status names) doesn't hang off cwd.
    let source = launch_source(&args).map(|p| launch_absolute(&p));
    // Prefer the OPENED MODEL's location for the workspace root over cwd (W.3.21): a double-clicked
    // `.app` launches with cwd `/`, so a cwd-based `find_root` returns None → no library paths → BOSL2
    // unresolvable → every module undefined → empty render. Walk up from the .scad's dir first; fall
    // back to cwd for a sourceless launch (dev `cargo run` from the workspace); then the app's OWN bundled
    // lib root (W.3.33) so a sourceless `.app` — where a PASTED model has no file to walk up from — still
    // resolves `<BOSL2/…>` against the shipped scad-lib.
    let root = source
        .as_deref()
        .and_then(|p| p.parent())
        .and_then(fab::find_root_from)
        .or_else(fab::find_root)
        .or_else(fab::packed_lib_root);
    let cfg = SceneCfg {
        source,
        stl: args.iter().find(|a| a.ends_with(".stl")).map(PathBuf::from),
        bed: [bed[0] as f32, bed[1] as f32, bed[2] as f32],
        printer,
        root,
        tmp: std::env::temp_dir().join("fab-gui"),
        reslice_on_start: args.iter().any(|a| a == "--reslice"),
        cut_pct: flag_value(&args, "--cut")
            .and_then(|v| v.parse().ok())
            .unwrap_or(50.0),
    };
    if let Some(script) = flag_value(&args, "--script") {
        run_scripted(cfg, parse_script(&script));
    } else if let Some(png) = flag_value(&args, "--screenshot") {
        run_screenshot(cfg, PathBuf::from(png));
    } else {
        run_windowed(cfg, flag_value(&args, "--shot").map(PathBuf::from));
    }
}

/// Flags whose NEXT argument is their value, not a positional — [`launch_source`] skips those.
const VALUE_FLAGS: [&str; 4] = ["--script", "--screenshot", "--shot", "--cut"];

/// TG.2: the document to open at launch — the first positional `.scad` or `.scadproj` (any case). The
/// old picker matched only a `.scad` suffix, so `fab-gui x.scadproj` booted with NO document: nothing
/// to render, and the `--script`/`--screenshot` harnesses wait on bounds that never come, forever.
/// Flag values are skipped, so a `--script "open other.scad"` names no launch document; `.stl` is
/// `SceneCfg::stl`'s, not a document.
fn launch_source(args: &[String]) -> Option<PathBuf> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if VALUE_FLAGS.contains(&a.as_str()) {
            it.next();
            continue;
        }
        let p = std::path::Path::new(a);
        let doc = jobs::is_scadproj(p)
            || p.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("scad"));
        if doc {
            return Some(p.to_path_buf());
        }
    }
    None
}

/// TG.2: the launch document as an absolute path with `.` and `..` folded out LEXICALLY —
/// `std::path::absolute` keeps `..`, so `fab-gui ../models/x.scad` named its home `…/fab-scad/../models`
/// in the open status and, later, in Save. Not `canonicalize`: that resolves symlinks (macOS `/tmp` →
/// `/private/tmp`), naming a folder the user never typed. Lexical folding can disagree with the
/// filesystem only through a symlinked directory followed by `..`, which a launch argument doesn't do
/// in practice. Falls back to the path as given when there's no cwd to resolve against.
fn launch_absolute(p: &std::path::Path) -> PathBuf {
    use std::path::Component;
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::CurDir => {}
            // `pop` refuses to climb past the root, which is where `/..` lands anyway.
            Component::ParentDir
                if matches!(out.components().next_back(), Some(Component::Normal(_))) =>
            {
                out.pop();
            }
            Component::ParentDir if out.has_root() => {}
            c => out.push(c),
        }
    }
    out
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

/// wasm entry (W.3.5): the browser calls this on module load. Binds Bevy to the page's
/// `<canvas id="fab-gui">` (via [`window_plugin`]) and boots the SAME windowed app as desktop over an
/// EMPTY scene — geometry lands when the W.3.6 Worker fills the `GeomPool` stub. The panic hook routes
/// Rust panics to the console (a bare wasm trap is otherwise opaque). This is the egui-on-wasm smoke.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    // No printers.toml on the web: the built-in printer (TH.6), its usable volume the starting bed, which
    // a model's fab:config narrows.
    let printer = scene::builtin_printer();
    let bed = printer.as_ref().map(|t| t.bed).unwrap_or([256.0; 3]);
    run_windowed(
        SceneCfg {
            source: None,
            stl: None,
            bed: [bed[0] as f32, bed[1] as f32, bed[2] as f32],
            printer,
            root: None,
            tmp: PathBuf::from("/tmp/fab-gui"),
            reslice_on_start: false,
            cut_pct: 50.0,
        },
        None,
    );
}

// ---- windowed -------------------------------------------------------------------------
fn run_windowed(scene: SceneCfg, shot: Option<PathBuf>) {
    let mut app = App::new();
    app.add_plugins((
        DefaultPlugins
            .set(assets_dir())
            .set(window_plugin())
            // W.3.16: mirror the tracing stream into the in-app console (the "Full" feed) — the only
            // way to see the app's logs on web, where there's no terminal.
            .set(bevy::log::LogPlugin {
                custom_layer: console::log_layer,
                // W.3.23: admit DEBUG from OUR crates so the console's level dropdown can reach it; keep
                // bevy/wgpu at their defaults so DEBUG doesn't flood. (The console still shows INFO by
                // default; on native the terminal also gets fab DEBUG — a dev-tool tradeoff, and the web
                // has no terminal.)
                filter: "wgpu=error,naga=warn,fab_scad=debug,fab_lang=debug,fab_gui=debug,\
                         fab_manifold=debug,fab_geom=debug"
                    .into(),
                ..default()
            }),
        MeshPickingPlugin,
        EguiPlugin::default(),
    ))
    .insert_resource(ClearColor(theme::VIEWPORT))
    .insert_resource(scene)
    // The geometry service (W.3.3): one kernel-thread shard to start. Every render/slice/plan/
    // section op routes through it — Solids stay on this thread, only bytes/handles cross.
    .insert_resource(GeomPool::new(1))
    .insert_resource(WindowShot(shot))
    // U.3.9: we pin the primary egui context to the full-window Camera2d ourselves (see
    // setup_windowed). Auto-create picks the "first found" camera — an archetype-order lottery.
    .insert_resource(EguiGlobalSettings {
        auto_create_primary_context: false,
        ..default()
    })
    .init_resource::<Job>()
    .insert_resource(Parts(vec![Part::default()]))
    .init_resource::<ActivePart>()
    .init_resource::<ActiveConn>()
    .init_resource::<EditCut>()
    .init_resource::<XSection>()
    .init_resource::<PrintView>()
    .init_resource::<PrintJob>()
    .init_resource::<PrintPieces>()
    .init_resource::<CoPack>()
    .init_resource::<Platform>()
    .init_resource::<Pipeline>()
    .init_resource::<AutoJob>()
    // W.5.7: the save-back target (derived from `?model=` on wasm; always None on desktop → no Save
    // affordance).
    .init_resource::<SaveTarget>()
    .init_resource::<console::ConsoleUi>()
    .init_resource::<Tab>()
    .init_resource::<theme::ThemeReady>()
    .init_resource::<EditorBuf>()
    .init_resource::<PrevCam>()
    .init_resource::<Feas>()
    .init_resource::<DraggingCut>()
    .init_resource::<project::ProjectDoc>()
    .init_resource::<RenameUi>()
    // Z.3.10: panel_ui reads both on EVERY platform (the rename affordance is gated on
    // MediaItem being Some, which it only is on the web) — so both must exist everywhere
    // panel_ui runs, or the Res lookup panics.
    .init_resource::<MediaItem>()
    .init_resource::<ItemRenameUi>()
    .init_resource::<BackLink>()
    .init_resource::<OpenDialog>()
    .init_resource::<AddFileDialog>()
    .init_resource::<print::ExportJob>()
    .init_resource::<SliceInBackground>()
    .init_resource::<PendingConfig>()
    .init_resource::<PanelSeam>()
    .init_resource::<DocState>() // TG.1 — the document's unsaved state every Save surface reads
    .insert_resource(Status("rendering".into()))
    .add_message::<ReSlice>()
    .add_message::<AutoPlace>()
    .add_message::<SwitchFile>()
    .add_message::<PanelCmd>()
    .add_observer(on_drag_start)
    .add_observer(on_drag)
    .add_observer(on_drag_end)
    .add_observer(on_click)
    .add_observer(place_on_profile_click)
    .add_observer(orient_piece_on_click)
    .add_systems(Startup, setup_windowed)
    .add_systems(
        Update,
        (
            orbit,
            request_reslice,
            poll_job,
            // Auto-on-open: a fresh too-big model auto-slices + connects (kick), then the plan
            // lands and seeds cuts + connectors (poll). After poll_job so bounds are set.
            (kick_auto_plan, poll_auto_plan).chain().after(poll_job),
            // TG.2: chained so an open's SwitchFile resets + re-renders in the SAME frame it's adopted —
            // unordered, the outgoing model's render could land in the gap and claim the "opened" line.
            (
                (poll_open_dialog, apply_switch_file).chain(),
                preview_edited_buffer,
            ),
            sync_overlays,
            sync_overlay_visuals,
            sync_dim_labels,
            sync_conn_markers,
            edit_mode,
            draw_profile,
            (auto_reslice, revert_on_edit),
            (auto_scale, split_viewport, seat_bed, resize_bed),
            // The panel's button commands (heavy actions the egui `panel_ui` writes as PanelCmd).
            (
                toggle_view,
                auto_slice_action,
                export_plates_action,
                poll_export,
                save::save_doc_action, // TG.3 — Save + Cmd/Ctrl+S, every platform and home
            ),
            (
                sync_tab_modes,
                enforce_exclusive_modes,
                apply_view_visibility,
                manage_view_camera,
                enter_exit_print,
                // poll seeds the auto-orient, then sync_orientation lays out + flags downgrades.
                (poll_print_job, sync_orientation).chain(),
                color_conn_markers,
                do_auto_place,
                estimate_copack, // U.3.5 — reactive co-pack metric for the Export tab
                sync_pipeline,   // U.3.7 — per-node stale flags + busy for the tab-bar feedback
                sync_doc_state,  // TG.1 — the document's unsaved state (Save, Cmd/Ctrl+S, markers)
            ),
        ),
    )
    // After `orbit` so the corner axis gizmo reads THIS frame's orbit state (no swim/flicker).
    .add_systems(Update, draw_axis_gizmo.after(orbit))
    .add_systems(Update, window_shot)
    .add_systems(
        EguiPrimaryContextPass,
        (
            theme::install_theme,
            panel_ui.run_if(theme::theme_ready),
            // The host's splash-removal cue, fired once the themed UI is up (docs/web-embed.md).
            signal_ready.run_if(theme::theme_ready),
        )
            .chain(),
    );
    // Z.3.3: the Project-tab file management (set entry, add/new/delete files). This is the NATIVE
    // half — the ops touch the fs + drive the rfd multi-picker; the web half is
    // `project_files_action_web` (registered above), sharing the document rules via `file_ops`.
    // Registered ahead of nothing in particular; SwitchFiles it emits land next frame. TG.5's Save As
    // (dialog + landing) rides here too: the rfd dialog is the native half of it.
    #[cfg(not(target_arch = "wasm32"))]
    app.init_resource::<save::SaveAsJob>().add_systems(
        Update,
        (
            project_files_action,
            poll_add_dialog,
            save::save_as_action,
            save::poll_save_as,
            // TG.7: after the doc sync, so the title reads this frame's unsaved state.
            sync_window_title.after(sync_doc_state),
        ),
    );
    // W.3.27: the desktop Settings modal (hotchkiss.io publish key). Native only — the web publishes via
    // the site session cookie, so there's no key to set there. Draws its own egui Modal in the egui pass.
    #[cfg(not(target_arch = "wasm32"))]
    app.init_resource::<settings::SettingsUi>().add_systems(
        EguiPrimaryContextPass,
        settings::settings_modal.run_if(theme::theme_ready),
    );
    // W.3.28: the desktop Publish flow (kernel render + offscreen cover + upload). Native only.
    #[cfg(not(target_arch = "wasm32"))]
    app.init_resource::<publish_native::PubFlow>().add_systems(
        Update,
        (publish_native::publish_kick, publish_native::publish_flow).chain(),
    );
    // W.3.29.6: the Publish dialog (editable title/description). Draws in the egui pass; its `confirmed`
    // flag is what `publish_kick` fires off.
    #[cfg(not(target_arch = "wasm32"))]
    app.init_resource::<publish_dialog::PublishDialog>()
        .add_systems(
            EguiPrimaryContextPass,
            publish_dialog::publish_dialog.run_if(theme::theme_ready),
        );
    // TB: macOS self-update — check at launch (packaged builds only), poll the check/install tasks,
    // draw the dialog. Windowed app only: screenshot/scripted runs must never swap the bundle
    // under themselves, so they simply don't register any of this (the panel badge reads the
    // resource as `Option` for exactly that reason).
    #[cfg(target_os = "macos")]
    app.init_resource::<update::UpdateState>()
        .add_systems(Startup, update::update_check_startup)
        .add_systems(Update, update::update_action)
        .add_systems(
            EguiPrimaryContextPass,
            update::update_dialog.run_if(theme::theme_ready),
        );
    // Browser-only file-IO surface (W.3.12): the `?model=` fetch resource + its landing system, plus
    // the save-back (W.5.7/.8): derive the `PUT /media/<ref>/variants` target from the SAME `?model=`
    // deep-link (the stable ref rides its path — no separate param), which gates the Save affordance,
    // and run the save-mesh export + upload job.
    // Z.3.10: the web twin of `project_files_action` — rename / new / delete / set-entry against the
    // in-memory ProjectDoc. Registered here rather than beside its native sibling because the two take
    // different params (no rfd, no fs); see its doc comment for the ordering hazard that keeps
    // it from reusing `SwitchFile`.
    #[cfg(target_arch = "wasm32")]
    app.init_resource::<jobs::WebFilePick>().add_systems(
        Update,
        (jobs::project_files_action_web, jobs::poll_web_file_pick),
    );
    #[cfg(target_arch = "wasm32")]
    app.init_resource::<jobs::ModelFetch>()
        .init_resource::<jobs::SaveJob>()
        .init_resource::<publish_web::PubWebFlow>()
        .init_resource::<publish_web::CoverSink>()
        .init_resource::<publish_dialog::PublishDialog>()
        .init_resource::<clipboard::WebPaste>()
        .init_resource::<jobs::RenameItemJob>()
        .insert_resource(SaveTarget(
            crate::web_host::query_param("model")
                .as_deref()
                .and_then(save_target::derive),
        ))
        // Z.3.10: the ITEM behind that same `?model=` — its metadata (the title) is a `PUT` on the item
        // itself, one level up from the `/variants` bytes. Same gate, so rename and save-back can never
        // disagree about which URLs are writable.
        .insert_resource(MediaItem(
            crate::web_host::query_param("model")
                .as_deref()
                .and_then(save_target::item),
        ))
        // W.3.7.4: `?back=<path>` makes the wordmark the way home, for a host page that gives the tool
        // the whole viewport and so has no nav of its own left on screen. Validated to a relative
        // same-origin path — the raw value ends up in `location.href`.
        .insert_resource(BackLink::from_param(
            crate::web_host::query_param("back").as_deref(),
        ))
        // W.5.9: `?e2e=save` auto-fires the Save once the model renders (headless boot-gate hook).
        .insert_resource(jobs::E2eSave(
            crate::web_host::query_param("e2e").as_deref() == Some("save"),
        ))
        .add_systems(
            Update,
            (
                jobs::poll_model_fetch,
                jobs::save_action,
                jobs::poll_save,
                jobs::e2e_autosave,
                // Z.3.10: rename the media ITEM on the site (PUT /media/<ref> {title}) — the metadata
                // twin of the save-back's byte write.
                jobs::rename_item_action,
                jobs::poll_rename_item,
                // W.3.29.4/.3: the web Publish flow (create a NEW /3d item, with cover) — distinct from
                // the save-back. A phased state machine: render → offscreen cover → capture → upload.
                publish_web::publish_web_kick,
                publish_web::publish_web_flow,
                // W.3.29.7: bridge Cmd/Ctrl+V into egui (bevy_egui's own paste event is dead on desktop web).
                clipboard::web_paste_kick,
                clipboard::web_paste_apply,
            ),
        )
        // W.3.29.6: the Publish dialog draws in the egui pass; its `confirmed` flag is what
        // `publish_web_kick` fires off (the web mirror of the desktop registration above).
        .add_systems(
            EguiPrimaryContextPass,
            publish_dialog::publish_dialog.run_if(theme::theme_ready),
        )
        // W.3.29.8: sync bevy_egui's modifier state to the browser's ground truth (metaKey/etc off key
        // events) so a dropped Cmd/Ctrl keyup can't leave text input blocked forever (winit never fires
        // the KeyboardFocusLost that would reset it on web). Before the keyboard reader → same-frame fix.
        .add_systems(Startup, clipboard::install_modifier_watch)
        .add_systems(
            PreUpdate,
            clipboard::sync_modifiers
                .before(bevy_egui::input::write_keyboard_input_messages_system),
        );
    app.run();
}

fn run_screenshot(scene: SceneCfg, png: PathBuf) {
    App::new()
        .add_plugins(
            DefaultPlugins
                .set(assets_dir())
                .set(WindowPlugin {
                    primary_window: None,
                    exit_condition: ExitCondition::DontExit,
                    ..default()
                })
                .disable::<WinitPlugin>(),
        )
        .add_plugins(ScheduleRunnerPlugin::run_loop(
            std::time::Duration::from_secs_f64(1.0 / 60.0),
        ))
        .add_plugins(EguiPlugin::default())
        // U.3.9: explicit primary context (see run_windowed) — no auto-attach lottery.
        .insert_resource(EguiGlobalSettings {
            auto_create_primary_context: false,
            ..default()
        })
        .insert_resource(ClearColor(theme::VIEWPORT))
        .insert_resource(scene)
        .insert_resource(GeomPool::new(1)) // the geometry service (W.3.3); setup_offscreen renders through it
        .insert_resource(ScreenshotPng(png))
        .init_resource::<project::ProjectDoc>()
        .init_resource::<RenameUi>()
        // Z.3.10: panel_ui reads both on EVERY platform (the rename affordance is gated on
        // MediaItem being Some, which it only is on the web) — so both must exist everywhere
        // panel_ui runs, or the Res lookup panics.
        .init_resource::<MediaItem>()
        .init_resource::<ItemRenameUi>()
        .init_resource::<BackLink>()
        .init_resource::<OpenDialog>()
        .init_resource::<AddFileDialog>()
        .insert_resource(Parts(vec![Part::default()]))
        .init_resource::<ActivePart>()
        .init_resource::<ActiveConn>()
        .init_resource::<EditCut>()
        .init_resource::<PrintView>()
        .init_resource::<Tab>()
        .init_resource::<theme::ThemeReady>()
        .init_resource::<EditorBuf>()
        .init_resource::<XSection>()
        .init_resource::<DraggingCut>()
        .init_resource::<SliceInBackground>()
        .init_resource::<Job>()
        .init_resource::<PendingConfig>()
        .init_resource::<PanelSeam>()
        .init_resource::<PrintPieces>()
        .init_resource::<CoPack>()
        .init_resource::<Platform>()
        .init_resource::<Pipeline>()
        // panel_ui reads SaveTarget (W.5) + ConsoleUi (W.3.16); the harness apps must init them too or
        // panel_ui panics on a missing resource.
        .init_resource::<SaveTarget>()
        .init_resource::<console::ConsoleUi>()
        .init_resource::<DocState>() // TG.1: panel_ui reads it; a still frame never runs the sync
        .insert_resource(Status("rendering".into()))
        .add_message::<ReSlice>()
        .add_message::<AutoPlace>()
        .add_message::<SwitchFile>()
        .add_message::<PanelCmd>()
        .add_systems(Startup, setup_offscreen)
        .add_systems(Update, (capture_then_exit, split_viewport, seat_bed))
        .add_systems(
            EguiPrimaryContextPass,
            (theme::install_theme, panel_ui.run_if(theme::theme_ready)).chain(),
        )
        .run();
}

/// Headless, but runs the FULL windowed systems + an offscreen camera, then walks the script.
fn run_scripted(scene: SceneCfg, actions: Vec<Action>) {
    let mut app = App::new();
    app.add_plugins(
        DefaultPlugins
            .set(assets_dir())
            .set(WindowPlugin {
                primary_window: None,
                exit_condition: ExitCondition::DontExit,
                ..default()
            })
            .disable::<WinitPlugin>(),
    )
    .add_plugins(ScheduleRunnerPlugin::run_loop(
        std::time::Duration::from_secs_f64(1.0 / 60.0),
    ))
    .add_plugins(EguiPlugin::default())
    // U.3.9: explicit primary context (see run_windowed) — no auto-attach lottery.
    .insert_resource(EguiGlobalSettings {
        auto_create_primary_context: false,
        ..default()
    })
    .insert_resource(ClearColor(theme::VIEWPORT))
    .insert_resource(scene)
    .insert_resource(GeomPool::new(1)) // the geometry service (W.3.3); setup_script + the poll loop drive it
    .init_resource::<Job>()
    .insert_resource(Parts(vec![Part::default()]))
    .init_resource::<ActivePart>()
    .init_resource::<ActiveConn>()
    .init_resource::<EditCut>()
    .init_resource::<XSection>()
    .init_resource::<PrintView>()
    .init_resource::<PrintJob>()
    .init_resource::<PrintPieces>()
    .init_resource::<CoPack>()
    .init_resource::<Platform>()
    .init_resource::<AutoJob>() // sync_pipeline reads it for the busy/loading feedback
    .init_resource::<Pipeline>()
    .init_resource::<SaveTarget>() // panel_ui reads it (W.5); default None = no Save affordance
    .init_resource::<console::ConsoleUi>() // panel_ui reads it (W.3.16)
    .init_resource::<Tab>()
    .init_resource::<theme::ThemeReady>()
    .init_resource::<EditorBuf>()
    .init_resource::<PrevCam>()
    .init_resource::<Feas>()
    .init_resource::<project::ProjectDoc>()
    .init_resource::<RenameUi>()
    // Z.3.10: panel_ui reads both on EVERY platform (the rename affordance is gated on
    // MediaItem being Some, which it only is on the web) — so both must exist everywhere
    // panel_ui runs, or the Res lookup panics.
    .init_resource::<MediaItem>()
    .init_resource::<ItemRenameUi>()
    .init_resource::<BackLink>()
    .init_resource::<OpenDialog>()
    .init_resource::<AddFileDialog>()
    .init_resource::<print::ExportJob>()
    .init_resource::<SliceInBackground>()
    .init_resource::<PendingConfig>()
    .init_resource::<PanelSeam>()
    .init_resource::<DocState>() // TG.1
    .insert_resource(Status("rendering".into()))
    .insert_resource(ScriptRunner::new(actions))
    .add_message::<ReSlice>()
    .add_message::<AutoPlace>()
    .add_message::<SwitchFile>()
    .add_message::<PanelCmd>()
    .add_systems(Startup, setup_script)
    .add_systems(
        Update,
        (
            request_reslice,
            poll_job,
            // Auto-on-open (kick) + the plan landing (poll) — the offscreen harness ran WITHOUT
            // these, so it never auto-sliced an overflowing part (unfaithful to run_windowed).
            (kick_auto_plan, poll_auto_plan).chain().after(poll_job),
            apply_switch_file,
            preview_edited_buffer,
            sync_overlays,
            sync_overlay_visuals,
            sync_dim_labels,
            sync_conn_markers,
            edit_mode,
            draw_profile,
            auto_reslice,
            revert_on_edit,
            (
                sync_tab_modes,
                enforce_exclusive_modes,
                apply_view_visibility,
                manage_view_camera,
                enter_exit_print,
                // poll seeds the auto-orient, then sync_orientation lays out + flags downgrades.
                (poll_print_job, sync_orientation).chain(),
                color_conn_markers,
                do_auto_place,
                split_viewport,
                seat_bed,
                resize_bed,
                export_plates_action, // the `export` script verb → co-pack .3mf (T.2b.4)
            ),
            sync_pipeline, // U.3.7 feedback: keep the offscreen harness faithful to run_windowed
            sync_doc_state, // TG.1, likewise
            run_script,
        ),
    )
    .add_systems(
        EguiPrimaryContextPass,
        (theme::install_theme, panel_ui.run_if(theme::theme_ready)).chain(),
    )
    // TG.8: the `save` verb is a real PanelCmd::Save, so the one save path must be here to answer it.
    .add_systems(Update, save::save_doc_action);
    // TG.8: the Project tab's native file handlers, as `run_windowed` registers them — including the
    // every-frame flush of the live buffer into the document, so a scripted run sees the same unsaved
    // state a window would. Save As stays out: its rfd dialog would block a headless run, and the
    // `saveas <path>` verb is its dialog-free twin.
    #[cfg(not(target_arch = "wasm32"))]
    app.add_systems(Update, (project_files_action, poll_add_dialog));
    // W.3.27: the Settings modal in the scripted harness — a headless real-frame check of the publish
    // key screen (the `settings` verb opens it). Native only (settings/credentials are desktop-only).
    #[cfg(not(target_arch = "wasm32"))]
    app.init_resource::<settings::SettingsUi>().add_systems(
        EguiPrimaryContextPass,
        settings::settings_modal.run_if(theme::theme_ready),
    );
    // W.3.28/.29.6: the Publish flow + dialog in the scripted harness — the `publish` verb opens the
    // dialog (headless render check of the modal); confirm feeds publish_kick. Native only.
    #[cfg(not(target_arch = "wasm32"))]
    app.init_resource::<publish_native::PubFlow>()
        .init_resource::<publish_dialog::PublishDialog>()
        .add_systems(
            Update,
            (publish_native::publish_kick, publish_native::publish_flow).chain(),
        )
        .add_systems(
            EguiPrimaryContextPass,
            publish_dialog::publish_dialog.run_if(theme::theme_ready),
        );
    // TG.8: a failed `expect` (or an open that opened nothing) exits non-zero, so a script is a check.
    if let AppExit::Error(code) = app.run() {
        std::process::exit(i32::from(code.get()));
    }
}

#[cfg(test)]
mod launch_tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    /// TG.2: the launch-argument picker takes a `.scad` or a `.scadproj` (any case) — the `.scadproj`
    /// it used to drop is what left `fab-gui x.scadproj` with no document — and never an `.stl` or a
    /// flag's value.
    #[test]
    fn launch_source_takes_scad_and_scadproj_only() {
        let pick = |a: &[&str]| launch_source(&args(a));
        assert_eq!(pick(&["m/a.scad"]), Some(PathBuf::from("m/a.scad")));
        assert_eq!(
            pick(&["~/models/bracket.scadproj"]),
            Some(PathBuf::from("~/models/bracket.scadproj"))
        );
        assert_eq!(pick(&["B.SCADPROJ"]), Some(PathBuf::from("B.SCADPROJ")));
        assert_eq!(pick(&["part.stl"]), None);
        assert_eq!(
            pick(&["part.stl", "x.scadproj"]),
            Some(PathBuf::from("x.scadproj"))
        );
        assert_eq!(pick(&[]), None);
        assert_eq!(
            pick(&["notes.scadx", "scad"]),
            None,
            "an extension, not a suffix"
        );
        // A flag's value is not a positional, even when it ends in .scad.
        assert_eq!(pick(&["--script", "open other.scad"]), None);
        assert_eq!(
            pick(&["--screenshot", "out.png", "--cut", "40", "m.scadproj"]),
            Some(PathBuf::from("m.scadproj"))
        );
        assert_eq!(
            pick(&["--reslice", "m.scad"]),
            Some(PathBuf::from("m.scad"))
        );
    }

    /// TG.2 review: the launch path is absolute with `.`/`..` folded, so the status and Save never
    /// name `~/workspace/fab-scad/../models`.
    #[test]
    fn launch_absolute_folds_dot_segments() {
        let p = |s: &str| launch_absolute(std::path::Path::new(s));
        assert_eq!(
            p("/w/fab-scad/../models/x.scad"),
            PathBuf::from("/w/models/x.scad")
        );
        assert_eq!(p("/w/./m/./x.scad"), PathBuf::from("/w/m/x.scad"));
        assert_eq!(
            p("/../x.scad"),
            PathBuf::from("/x.scad"),
            "never climbs past the root"
        );
        let rel = p("../x.scad");
        assert!(rel.is_absolute(), "relative resolves against cwd: {rel:?}");
        assert!(
            !rel.components()
                .any(|c| c == std::path::Component::ParentDir),
            "{rel:?}"
        );
        assert_eq!(
            rel,
            std::env::current_dir()
                .unwrap()
                .parent()
                .unwrap()
                .join("x.scad")
        );
    }
}
