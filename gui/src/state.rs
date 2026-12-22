//! Shared vocabulary: the resources, components, messages and plain types used across concerns. Everything else depends downward on this, never sideways.

use crate::*;

pub(crate) const SPREAD: f64 = 50.0;

/// Scene inputs shared by both modes.
#[derive(Resource, Clone)]
pub(crate) struct SceneCfg {
    pub(crate) source: Option<PathBuf>, // .scad source (sliceable, preferred)
    pub(crate) stl: Option<PathBuf>,    // .stl to display directly (when there's no source)
    pub(crate) bed: [f32; 3], // configured build volume [x,y,z] — narrows where pieces pack (never past the printer's reach), z bounds tall parts
    /// The target printer (TH.6): the nearest `printers.toml` on desktop, else the built-in default. Its
    /// plate is the Bambu export's grid; `Err` carries why there is none (only a broken build).
    pub(crate) printer: Result<fab_scad::printers::Target, String>,
    pub(crate) root: Option<PathBuf>, // workspace root, for OPENSCADPATH
    // Scratch dir for rendered/sliced STLs. Unread on wasm since W.3.13 (the .3mf export downloads
    // instead of writing to a tmp path), but the field stays: SceneCfg is the ONE boot config both
    // platforms share.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) tmp: PathBuf,
    pub(crate) reslice_on_start: bool, // screenshot --reslice: display the sliced result
    pub(crate) cut_pct: f32,           // screenshot --cut <0..100>: where along X to cut
}

impl SceneCfg {
    /// Set the build volume from an EXPLICIT config — a model's `fab:config` printer or the Parts-tab
    /// X/Y/Z fields. It only narrows where pieces pack: the plate stays the printer's own (TH.6). It used
    /// to slave the export plate to this bed (W.3.8, when the web had no real plate), which wrote a plate
    /// Bambu then replaced with the printer's, misbinning every piece past plate 0.
    pub(crate) fn set_configured_bed(&mut self, bed: [f32; 3]) {
        self.bed = bed;
    }

    /// The Bambu target exports write for, or why there is none.
    pub(crate) fn bambu(&self) -> Result<&fab_scad::bambu::BambuTarget, String> {
        self.printer
            .as_ref()
            .map_err(Clone::clone)?
            .bambu()
            .map_err(|e| format!("{e:#}"))
    }

    /// The plate grid + packing area the print preview, the co-pack summary and every export share
    /// (TH.6): the printer's plate, packed within its reach narrowed by the configured bed.
    pub(crate) fn layout(&self) -> Result<fab_scad::pack::PlateLayout, String> {
        let bed = [self.bed[0] as f64, self.bed[1] as f64];
        Ok(self.bambu()?.layout(bed))
    }
}

/// Marks the displayed model entity, so re-slice can swap it out.
#[derive(Component)]
pub(crate) struct Model;

/// Tags a displayed model entity with its part index (into [`Parts`]). The mesh-swap systems
/// (explode/collapse/edit-revert/reslice) filter on it so an edit to one part swaps only THAT
/// part's mesh, never the others (T.2b). One part → always `PartId(0)`.
#[derive(Component, Clone, Copy)]
pub(crate) struct PartId(pub(crate) usize);

/// Marks the printer-bed slab, so `seat_bed` can drop it to the model's Z-floor (the model's native
/// coords may put its bottom below z=0; move the bed to meet it rather than shift the model — which
/// would desync the cut positions from the source the slicer re-renders).
#[derive(Component)]
pub(crate) struct Bed;

/// One plate slab in the print-orientation preview — a bed-sized floor tile at its cell in the
/// near-square plate grid (`pack::plate_origin`). `sync_orientation` spawns one per packed plate so
/// the preview shows the SAME grid the `.3mf` export writes; despawned with the pieces when the
/// preview relays out or closes. The single startup [`Bed`] hides while these are up.
#[derive(Component)]
pub(crate) struct PrintPlate;

/// Button → "re-slice the source and swap the mesh".
#[derive(Message)]
pub(crate) struct ReSlice;

/// Button / `autoplace` verb → "fill the open cut's cross-section with auto-sized onions".
#[derive(Message)]
pub(crate) struct AutoPlace;

/// A Project-tab file-row click / the `open` script verb / the picker landing → "make file `i` the active
/// (viewed) file": the switch indexes [`ProjectDoc`](crate::project::ProjectDoc)`.native_paths()` and
/// re-hydrates the editor; a container keeps rendering its entry, a loose switch renders the switched file
/// (`apply_switch_file`). Z.3.6 retired the old `FileList` — ProjectDoc IS the file model now.
#[derive(Message, Clone, Copy)]
pub(crate) struct SwitchFile(pub(crate) usize);

/// The in-flight native file pick (5.3.1), off the main thread like a render job. `Some(path)` on
/// pick, `None` if the user cancelled; `poll_open_dialog` drains it into a [`ProjectDoc`].
#[derive(Resource, Default)]
pub(crate) struct OpenDialog(pub(crate) Option<Task<Option<PathBuf>>>);

/// The Model-tab code editor's live buffer (U.3.2): the active file's text, edited in place. The
/// buffer — NOT the file on disk — is the render source; `preview_edited_buffer` writes it to a
/// hidden temp beside the real file (so relative includes resolve) and re-renders after a debounce.
/// `dirty` = this buffer was edited since it was loaded (TG.1: one input to [`DocState`], never the
/// Save gate itself); `edited_at` (Bevy elapsed secs at the last keystroke) drives the preview.
#[derive(Resource, Default)]
pub(crate) struct EditorBuf {
    pub(crate) text: String,
    pub(crate) path: PathBuf,
    /// TG.2: the document whose `files[active]` this buffer holds — stamped by [`doc_into_editor`],
    /// cleared by [`read_into_editor`] (a path-loaded buffer belongs to no document). Half of
    /// [`ProjectDoc::editor_holds`](crate::project::ProjectDoc::editor_holds).
    pub(crate) owner: Option<crate::project::DocId>,
    pub(crate) dirty: bool,
    pub(crate) edited_at: Option<f64>,
}

/// Load `path`'s text into the editor buffer, EXTRACTING its `fab:config` block (W.3.8): the block is
/// stripped from the buffer (the editor shows the clean model — chotchki's call) and its parsed config
/// RETURNED for the caller to stash into [`PendingConfig`] + apply once the parts are built. Clean (not
/// dirty, no pending edit). Used on the launch seed + every file switch.
pub(crate) fn read_into_editor(editor: &mut EditorBuf, path: &Path) -> Option<config::FabConfig> {
    editor.path = path.to_path_buf();
    editor.owner = None;
    let raw = std::fs::read_to_string(path).unwrap_or_default();
    let cfg = config::read_config_block(&raw);
    editor.text = config::strip_config_block(&raw);
    editor.dirty = false;
    editor.edited_at = None;
    cfg
}

/// [`read_into_editor`]'s DOC-based twin (SW.3): hydrate the editor from project file `i` — once a
/// project is open the DOC is the text truth (an unsaved edit to a non-active file lives only
/// there; disk changes on Save), so view-switch hydration must read it, not a possibly-stale disk
/// path. Same fab:config strip; `editor.path` keeps the native path identity (`editor_holds`),
/// and the file's own dirty flag survives the round-trip. The strip is DISPLAY-only — the block
/// survives the write-back because
/// [`flush_active`](crate::project::ProjectDoc::flush_active) carries it across.
pub(crate) fn doc_into_editor(
    editor: &mut EditorBuf,
    project: &crate::project::ProjectDoc,
    i: usize,
) -> Option<config::FabConfig> {
    editor.path = project.editor_path(i);
    editor.owner = Some(project.id());
    let (raw, dirty) = project
        .files
        .get(i)
        .map(|f| (f.text.clone(), f.dirty))
        .unwrap_or_default();
    let cfg = config::read_config_block(&raw);
    editor.text = config::strip_config_block(&raw);
    editor.dirty = dirty;
    editor.edited_at = None;
    cfg
}

/// TG.1: the open document's unsaved state — the ONE answer every document-level gate and mark reads
/// (Save, Cmd/Ctrl+S, the Model badge, chip, card, title). Per-row markers read
/// [`ProjectDoc::file_unsaved`](crate::project::ProjectDoc::file_unsaved) instead. `dirty` is derived each frame by `sync_doc_state` from the document's own flags
/// ([`ProjectDoc::is_dirty`](crate::project::ProjectDoc::is_dirty)), the live editor buffer, and the
/// cut plan + bed against [`baseline`](Self::rebaseline). `EditorBuf::dirty` is NOT the save gate: it
/// is reloaded from the viewed file on every switch, which is how unsaved work used to vanish.
#[derive(Resource, Default)]
pub(crate) struct DocState {
    pub(crate) dirty: bool,
    /// The `fab:config` Save last wrote, or the one the document opened with. `None` until the first
    /// sync takes it from whatever is live (boot, or right after a model-state reset).
    baseline: Option<config::ConfigFp>,
    /// TG.2: the "opened <name> (<folder>)" line [`file_ops::adopt`](crate::file_ops::adopt) posted,
    /// held until the open's render lands — the render's own "rendering" / "ready" statuses would
    /// otherwise wipe it within a frame. `poll_job` takes it.
    opened: Option<String>,
}

impl DocState {
    /// Re-take the whole config baseline (TG.1): after a fresh parts build, once the pending
    /// `fab:config` is applied (`poll_job`), and on save success with the fingerprint the save wrote.
    pub(crate) fn rebaseline(&mut self, fp: config::ConfigFp) {
        self.baseline = Some(fp);
    }

    /// Drop the baseline with the model state it describes (`ModelState::reset`). The next sync re-takes
    /// it from the reset parts, so a document mid-open never reads unsaved against the OLD model's plan.
    pub(crate) fn forget_baseline(&mut self) {
        self.baseline = None;
    }

    /// Take the baseline from `live` if there is none yet; `sync_doc_state`'s first step.
    pub(crate) fn baseline_or(&mut self, live: &config::ConfigFp) {
        if self.baseline.is_none() {
            self.baseline = Some(live.clone());
        }
    }

    /// An auto-plan landed on part `i` (TG.1). A part whose baseline is EMPTY had no saved plan, so a
    /// reopen re-derives this same plan: adopt it as saved. A part that HAD a saved plan keeps it, so
    /// Reset-to-auto over a hand-tuned plan reads unsaved.
    pub(crate) fn auto_planned(&mut self, i: usize, fp: Option<u64>) {
        if let Some(slot) = self.baseline.as_mut().and_then(|b| b.parts.get_mut(i))
            && slot.is_none()
        {
            *slot = fp;
        }
    }

    /// Hold an open's status line for the render that follows it (TG.2).
    pub(crate) fn announce_open(&mut self, line: String) {
        self.opened = Some(line);
    }

    /// The held open line, once: `poll_job` folds it into the landed render's status.
    pub(crate) fn take_opened(&mut self) -> Option<String> {
        self.opened.take()
    }

    /// Does `live` differ from the baseline? No baseline yet reads clean.
    pub(crate) fn config_dirty(&self, live: &config::ConfigFp) -> bool {
        self.baseline.as_ref().is_some_and(|b| b != live)
    }

    /// The predicate itself (TG.1): the document's flags, OR an edited live buffer (it reaches the
    /// document only on a flush), OR a cut plan / bed Save would write differently.
    pub(crate) fn derive(
        &self,
        project: &crate::project::ProjectDoc,
        editor_dirty: bool,
        live: &config::ConfigFp,
    ) -> bool {
        project.is_dirty() || editor_dirty || self.config_dirty(live)
    }
}

/// The `fab:config` block parsed from a freshly-loaded source (W.3.8), waiting for `poll_job` to apply it
/// once the parts are built (the block loads BEFORE the render that makes the parts): the per-part
/// slicing binds back to the parts, and the optional printer overwrites [`SceneCfg::bed`]. `read_into_editor`
/// fills it; `poll_job` takes it. `None` = no block → parts auto-derive + the boot printer stands.
#[derive(Resource, Default)]
pub(crate) struct PendingConfig(pub(crate) Option<config::FabConfig>);

/// A finished render/slice job's payload (T.2b). A whole render mints ALL top-level parts' base solids
/// in the geometry service (W.3.3); a reslice reads ONE held base and hands back the sliced STL bytes.
pub(crate) enum JobResult {
    /// Every rendered top-level part (minted handle + display STL + bbox + provenance). `fresh` = a new
    /// source (replace the parts list); else a reload of the SAME source (refresh geometry in place,
    /// keeping each part's cuts/connectors) — the old handles are freed either way (`poll_job`).
    Rendered {
        fresh: bool,
        parts: Vec<RenderedPart>,
    },
    /// One part's sliced STL BYTES — the part index it belongs to (its `Model` entity carries `PartId`).
    /// `colors` is the model's own per-corner color (SX.2): a slice is still the MODEL view, just cut.
    Resliced {
        part: usize,
        stl: Vec<u8>,
        colors: Option<Vec<Option<[f32; 4]>>>,
    },
}

/// One rendered top-level part off the wire: its minted base handle, display STL bytes, world-space
/// bbox, and provenance name. `poll_job` builds a `Part` + `Model` entity from each (mesh from bytes,
/// bounds from min/max) — no disk round-trip.
pub(crate) struct RenderedPart {
    pub(crate) base: SolidId,
    pub(crate) stl: Vec<u8>,
    /// The model's own color, one rgba per STL corner (SX.2); `None` for uncolored geometry.
    pub(crate) colors: Option<Vec<Option<[f32; 4]>>>,
    pub(crate) min: [f64; 3],
    pub(crate) max: [f64; 3],
    pub(crate) name: Option<String>,
}

/// The in-flight render/slice (off the main thread). Yields a [`JobResult`] on success, else an error.
#[derive(Resource, Default)]
pub(crate) struct Job(pub(crate) Option<Task<Result<JobResult, String>>>);

/// One-line status shown in the panel (e.g. "slicing", "ready").
#[derive(Resource)]
pub(crate) struct Status(pub(crate) String);

/// The axis a cut plane is normal to (which way it slices).
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(crate) enum Axis {
    #[default]
    X,
    Y,
    Z,
}

impl Axis {
    pub(crate) fn index(self) -> usize {
        match self {
            Axis::X => 0,
            Axis::Y => 1,
            Axis::Z => 2,
        }
    }
    pub(crate) fn unit(self) -> Vec3 {
        match self {
            Axis::X => Vec3::X,
            Axis::Y => Vec3::Y,
            Axis::Z => Vec3::Z,
        }
    }
    pub(crate) fn label(self) -> &'static str {
        match self {
            Axis::X => "X",
            Axis::Y => "Y",
            Axis::Z => "Z",
        }
    }
    /// The slicer's axis letter.
    pub(crate) fn scad(self) -> char {
        match self {
            Axis::X => 'x',
            Axis::Y => 'y',
            Axis::Z => 'z',
        }
    }
}

/// One planar cut: which axis it's normal to, its position along that axis, and whether it's in
/// the slice.
#[derive(Clone)]
pub(crate) struct CutDef {
    pub(crate) axis: Axis,
    pub(crate) at: f32,
    pub(crate) enabled: bool,
}

/// The ordered cut stack + which cut the drag edits. A slice is a pure function of
/// (source, enabled cuts) — the node a DAG cache will key on.
#[derive(Default)]
pub(crate) struct Cuts {
    pub(crate) list: Vec<CutDef>,
    pub(crate) active: usize,
}

impl Cuts {
    /// Enabled cuts as `(axis letter, position)`, the input to `fab::reslice`.
    pub(crate) fn enabled_cuts(&self) -> Vec<(char, f64)> {
        self.list
            .iter()
            .filter(|c| c.enabled)
            .map(|c| (c.axis.scad(), c.at as f64))
            .collect()
    }

    /// Stack indices of the enabled cuts, in order — a connector's stack-index maps to its
    /// position here to reference the right cut in the sliced spec.
    pub(crate) fn enabled_indices(&self) -> Vec<usize> {
        self.list
            .iter()
            .enumerate()
            .filter(|(_, c)| c.enabled)
            .map(|(i, _)| i)
            .collect()
    }

    pub(crate) fn active_axis(&self) -> Axis {
        self.list
            .get(self.active)
            .map(|c| c.axis)
            .unwrap_or(Axis::X)
    }
}

/// Machine-screw size for bolt connectors; `label` is the manifest / BOSL2 string.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Screw {
    M3,
    M4,
    M5,
}

impl Screw {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Screw::M3 => "M3",
            Screw::M4 => "M4",
            Screw::M5 => "M5",
        }
    }
    /// Approx socket-head / counterbore radius (mm) — the bolt's footprint in the editor profile.
    pub(crate) fn head_r(self) -> f32 {
        match self {
            Screw::M3 => 2.75,
            Screw::M4 => 3.5,
            Screw::M5 => 4.25,
        }
    }
}

/// A placed connector: which cut (stack index) it sits on, its position in that cut plane's two
/// non-axis dims, its onion diameter (auto-sized at placement; ignored for a bolt), and its `kind`
/// + bolt `screw` — set from the active type when placed, so onion and bolt can mix on one cut.
#[derive(Clone, Copy)]
pub(crate) struct PlacedConn {
    pub(crate) cut: usize,
    pub(crate) pos: [f32; 2],
    pub(crate) size: f32,
    pub(crate) kind: fab::ConnKind,
    pub(crate) screw: Screw,
}

/// The placed connectors (manual face-pick). Like the cut stack, a pure input to the slice.
#[derive(Default)]
pub(crate) struct Conns {
    pub(crate) list: Vec<PlacedConn>,
}

/// The kind + screw NEW placements take (manual click + Auto-place). Existing connectors keep their
/// own — you can mix onion and bolt on a cut. Set by the connector editor's type selector.
#[derive(Resource, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ActiveConn {
    pub(crate) kind: fab::ConnKind,
    pub(crate) screw: Screw,
}

impl Default for ActiveConn {
    fn default() -> Self {
        Self {
            kind: fab::ConnKind::Onion,
            screw: Screw::M3,
        }
    }
}

/// Which cut's 2D connector editor is open (None = normal 3D view). When set, the model hides and
/// the cut's cross-section profile is shown face-on for precise picking.
#[derive(Resource, Default)]
pub(crate) struct EditCut(pub(crate) Option<usize>);

/// The open cut's cross-section: profile loops in connector-pos coords (the cut's two non-axis
/// dims). `None` until computed / when no editor is open.
#[derive(Resource, Default)]
pub(crate) struct XSection(pub(crate) Option<Vec<Vec<[f32; 2]>>>);

/// Per-piece print orientations, keyed by slab multi-index — the build-up direction (model space)
/// each piece prints in. The preview seeds `map` with the auto-pick (`auto_orient::best_up`);
/// clicking a piece's face sets a MANUAL override (recorded in `manual` so a re-render keeps it).
/// Threaded into `reslice` so the slice gates its onions on how each piece actually prints. Empty =
/// every piece defaults to +Z (the pre-orientation behaviour).
/// A printable piece's identity WITHIN one part: its slab multi-index + its connected-COMPONENT
/// index within that slab (0 when the slab is a single solid; a presliced blob splits into comps
/// 0..N — T.2a). Every per-piece orientation in a part's [`Orient`] map keys off this so each
/// component orients on its own.
pub(crate) type PieceKey = ([usize; 3], usize);

/// A laid-out print piece's identity ACROSS parts (T.2b co-pack): its part index + its per-part
/// [`PieceKey`]. The `(slab, comp)` key collides across parts (every part has a slab `[0,0,0]`), so
/// the part prefix routes each laid-out piece back to `parts.0[part].orient` — the authoritative
/// per-part store stays keyed by [`PieceKey`], the part index is a routing prefix, not a map dimension.
pub(crate) type PrintId = (usize, [usize; 3], usize);

#[derive(Default)]
pub(crate) struct Orient {
    pub(crate) map: HashMap<PieceKey, [f32; 3]>,
    pub(crate) manual: HashSet<PieceKey>,
}

impl Orient {
    /// Record a user-chosen build-up for `key` (model space, normalised by the caller).
    pub(crate) fn set_manual(&mut self, key: PieceKey, up: [f32; 3]) {
        self.map.insert(key, up);
        self.manual.insert(key);
    }
    /// This piece's build-up, falling back to `auto` (the auto-pick) when unset.
    pub(crate) fn up_or(&self, key: PieceKey, auto: [f32; 3]) -> [f32; 3] {
        self.map.get(&key).copied().unwrap_or(auto)
    }
    /// Drop `key`'s override so the piece falls back to its auto-pick (the per-piece "reset to auto",
    /// U.3.4): out of `manual` re-flags it as auto in the list, out of `map` makes [`up_or`](Self::up_or)
    /// return the caller's auto fallback. A re-layout (`parts.set_changed()`) then re-seats it.
    pub(crate) fn reset(&mut self, key: PieceKey) {
        self.map.remove(&key);
        self.manual.remove(&key);
    }
}

/// One independent top-level part of the model (T.2b): its own cut stack, connectors, per-piece
/// orientations, model bbox, and auto-plan-done flag. The whole per-model state that USED to be five
/// global resources now lives here, one bundle per part. Increment A keeps exactly ONE Part so
/// behaviour is unchanged; Increment B builds N (one per `build_geo_parts` top-level item).
#[derive(Default)]
pub(crate) struct Part {
    pub(crate) cuts: Cuts,
    pub(crate) conns: Conns,
    pub(crate) orient: Orient,
    pub(crate) bounds: ModelBounds,
    /// Printable-piece (connected-component) count of this part's WHOLE geometry, stamped by
    /// `poll_auto_plan` (0 = not computed yet). A PRESLICED part is ONE part made of many disjoint
    /// pieces; the accordion header maxes this against the cut estimate so a 6-piece presliced blob
    /// reads "6 pcs", not "1 pc" (T.2a).
    pub(crate) pieces: usize,
    pub(crate) auto_planned: AutoPlanned,
    // Display state — was three global resources (WholeMesh/SlicedMesh/DisplaySpread) when the scene
    // held ONE model; now per-part so N parts each explode/collapse on their own (T.2b).
    pub(crate) whole: Option<Handle<Mesh>>, // the uncut mesh — revert from exploded without re-rendering
    pub(crate) sliced: Option<Handle<Mesh>>, // the last sliced (exploded) mesh — re-show without re-slicing
    pub(crate) spread: f32,                  // 0 = uncut/editing, >0 = exploded (fan distance)
    /// This part's whole base solid, HELD in the geometry service (W.3.3) and addressed by handle —
    /// the reslice/edit/plan/section source. `None` until the render lands. The `!Send` Solid never
    /// leaves the service; this plain id is all the GUI keeps (replacing the old on-disk `base_stl`).
    pub(crate) base: Option<SolidId>,
    pub(crate) sliced_hash: Option<u64>, // `slice_hash` of the inputs last resliced — per-part so editing A never reslices B
    pub(crate) name: Option<String>, // the top-level module/function that produced this part (T.2b provenance); None = anonymous
}

/// The model's parts. INVARIANT: always non-empty — `[ActivePart]` indexes the one the panel edits.
#[derive(Resource, Default)]
pub(crate) struct Parts(pub(crate) Vec<Part>);

/// Which part the panel + slice systems currently act on (index into [`Parts`]). Always valid.
#[derive(Resource, Default)]
pub(crate) struct ActivePart(pub(crate) usize);

/// Per-node pipeline feedback (U.3.7): which workflow STAGES are stale (their output is behind their
/// input), which are actively COMPUTING right now, and an accurate label for what's running. The tab
/// bar shows a spinner on a `loading` stage and an amber dot on a `dirty`-but-idle one; the status bar
/// pulses `activity` while busy (so it never lies "ready" mid-render). The DAG is Model(source) →
/// Parts(geometry) → Orientation(sliced+laid pieces) → Export(packed plates); a stage is dirty when an
/// upstream input changed since it last computed. `geo_of`/`layout_of` are the "last-computed-for"
/// hashes the completion systems (`poll_job`, `poll_print_job`) stamp; `sync_pipeline` derives the rest.
#[derive(Resource, Default)]
pub(crate) struct Pipeline {
    /// Source hash of the geometry currently displayed — stamped by `poll_job` on a render result.
    /// `None` until the first render (a not-yet-computed stage reads CLEAN, not stale).
    pub(crate) geo_of: Option<u64>,
    /// All-parts slice-config hash the current print layout was built from — stamped by `poll_print_job`.
    pub(crate) layout_of: Option<u64>,
    /// Per [`Tab`] (Model, Parts, Orientation, Export): this stage's output is behind its input.
    pub(crate) dirty: [bool; 4],
    /// Per [`Tab`]: this stage's geometry/layout is being COMPUTED right now (a job for it is in
    /// flight). Unlike `dirty` this fires on the FIRST compute too (a fresh model has no stale stage
    /// but is very much loading) — the spinner badge derives from this, not `dirty`.
    pub(crate) loading: [bool; 4],
    /// Any background job (render / reslice / plan / print) in flight → the status-bar pulse.
    pub(crate) busy: bool,
    /// An accurate one-line label for what's running (`"rebuilding geometry…"`, `"auto-planning part
    /// 2…"`, `"orienting pieces…"`), or `None` when idle. The status bar shows THIS while `busy`
    /// instead of the last imperative `Status` string, so the pulse can never read a stale "ready".
    pub(crate) activity: Option<String>,
}

/// Which entry-point environment the GUI runs in (U.3.6). `Desktop` = the full folder picker + the
/// ＋ file tab (open anything); `Web` = a single presupplied file, no picker (wasm has no folder
/// access), landing straight on the editor. Defaults from the build target — a test overrides it to
/// exercise the web path on desktop (the web host in ../hotchkiss-io serves the wasm build).
#[derive(Resource, Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Platform {
    Desktop,
    Web,
}

impl Default for Platform {
    fn default() -> Self {
        if cfg!(target_arch = "wasm32") {
            Platform::Web
        } else {
            Platform::Desktop
        }
    }
}

impl Platform {
    /// Whether to show the folder picker + ＋ (desktop only — web has one presupplied file).
    pub(crate) fn shows_picker(self) -> bool {
        matches!(self, Platform::Desktop)
    }

    /// Whether the Project tab offers file MANAGEMENT — rename / new / delete / set-entry (Z.3.10).
    /// True everywhere: these are pure [`ProjectDoc`](crate::project::ProjectDoc) edits with no
    /// filesystem in them, and the web needs rename most of all — a `.scadproj` published before
    /// Z.3.9 can carry a `media_ref` hash as its entry filename, and the browser was the ONLY place
    /// you could open it and the ONE place you couldn't fix it. Deliberately a separate predicate from
    /// [`Self::shows_picker`], which still gates the genuinely fs-bound Open / Save-As affordances.
    pub(crate) fn manages_files(self) -> bool {
        true
    }
}

/// The co-pack preview summary (U.3.5): the plate/piece count + fill of packing the current print
/// pieces onto the bed, recomputed by `estimate_copack` when pieces or orientations change, read by the
/// Export tab. `bed` is cached alongside so the panel shows `fits WxH` without another system param.
/// `summary` is `None` until pieces exist and a pack lands (or when a piece can't fit the bed).
#[derive(Resource, Default)]
pub(crate) struct CoPack {
    pub(crate) summary: Option<fab_scad::bambu::ExportSummary>,
    pub(crate) bed: [f32; 2],
}

/// Whether the print-orientation preview is showing: the model + cut planes hide, and every piece
/// is laid out on the bed rotated to its print-up. A workflow MODE, like the connector editor.
#[derive(Resource, Default)]
pub(crate) struct PrintView(pub(crate) bool);

/// The source already auto-planned on open, so it fires ONCE per fresh too-big model — not every
/// frame, and not again after you clear the cuts by hand. Per-part ([`Part::auto_planned`]).
#[derive(Default)]
pub(crate) struct AutoPlanned(pub(crate) Option<PathBuf>);

/// The orbit camera (yaw, pitch, radius, target) as it was in NORMAL view, saved while there so a
/// mode that hijacks the camera (the 2D editor's face-on, the print preview's bed-frame) can hand
/// it back when you return. Without this, leaving a mode strands you at the mode's camera.
#[derive(Resource, Default)]
pub(crate) struct PrevCam(pub(crate) Option<(f32, f32, f32, Vec3)>);

/// Per-placed-connector onion feasibility (index-aligned with `Conns::list`): `true` = prints
/// support-free, `false` = downgrades to a bolt under the current orientations. Drives the marker
/// colour + the downgrade count. Recomputed when cuts / connectors / orientations change.
#[derive(Resource, Default)]
pub(crate) struct Feas(pub(crate) Vec<bool>);

/// The X/Y/Z component of `v`.
pub(crate) fn comp(v: Vec3, i: usize) -> f32 {
    match i {
        0 => v.x,
        1 => v.y,
        _ => v.z,
    }
}

/// `v` with component `i` set to `val`.
pub(crate) fn with_comp(mut v: Vec3, i: usize, val: f32) -> Vec3 {
    match i {
        0 => v.x = val,
        1 => v.y = val,
        _ => v.z = val,
    }
    v
}

/// The whole model's AABB (min, max), set once on the first render — maps drag/positions. Per-part
/// ([`Part::bounds`]).
#[derive(Default)]
pub(crate) struct ModelBounds(pub(crate) Option<(Vec3, Vec3)>);

/// True while a cut plane is being dragged, so the camera orbit yields to it.
#[derive(Resource, Default)]
pub(crate) struct DraggingCut(pub(crate) bool);

/// True while the in-flight slice was kicked by `auto_reslice` (a background rebuild), so `poll_job`
/// refreshes the pieces WITHOUT jumping the view to exploded — vs an explicit slice, which shows them.
#[derive(Resource, Default)]
pub(crate) struct SliceInBackground(pub(crate) bool);

/// How long inputs must settle (no change) before a background reslice fires — coalesces a cut drag
/// or a burst of connector edits into ONE rebuild instead of one per frame.
pub(crate) const AUTOSLICE_DEBOUNCE: f32 = 0.35;

/// A panel button command that a heavy action system handles (U.1.2): the egui panel is
/// immediate-mode, so a click that needs params beyond the panel's own resources writes one of
/// these instead of mutating in place. The matching `*_action` system reads it.
#[derive(Message, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PanelCmd {
    AutoSlice,
    ToggleView,
    /// Publish a NEW hotchkiss.io gallery item (preview + mesh + source). Both platforms now: desktop via
    /// [`crate::publish_native`] (kernel render + cover + `hio_` key), web via [`crate::publish_web`]
    /// (fetch + session cookie, no cover yet — W.3.29). Distinct from [`SaveToSite`], which UPDATES the
    /// item you opened rather than minting a new one.
    Publish,
    Export,
    /// Save the open document where it lives (TG.3) — the Save button and Cmd/Ctrl+S both write it;
    /// [`save_doc_action`](crate::save::save_doc_action) routes it by [`plan`](crate::save::plan) and
    /// reports the outcome, including "nothing to save".
    Save,
    /// Save the edited model back to hotchkiss.io (W.5.8) — web only, and only when a save target was
    /// derived from the deep-link (the button that writes this is gated on [`SaveTarget`]).
    SaveToSite,
    /// Open the Settings modal (W.3.27) — the header gear. Desktop only (the publish key it edits is
    /// desktop-only), so the gear that writes it is cfg'd off wasm.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    OpenSettings,
    /// Project-tab file management (Phase Z, Z.3.3): make file `i` the render ENTRY (primary target).
    SetEntry(usize),
    /// Remove file `i` from the project (container: dropped from the re-zip; loose: out of the session view).
    DeleteFile(usize),
    /// Add a fresh empty `.scad` to the project + switch to it.
    NewFile,
    /// Open the multi-file picker to import existing files into the project — rfd on desktop
    /// ([`AddFileDialog`]), the browser's own `<input type=file>` on the web (Z.3.10).
    AddFiles,
    /// Rename the hotchkiss.io media ITEM this session opened (Z.3.10) — `PUT /media/<ref>` with a JSON
    /// title, the metadata sibling of [`SaveToSite`]'s byte write. Web only, and only with a derived
    /// [`MediaItem`]. The new title rides [`ItemRenameUi::commit`], since `PanelCmd` is `Copy`.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    RenameOnSite,
    /// Save the document under a new name (TG.5) — the Project tab's Save As..., Cmd/Ctrl+Shift+S, and
    /// Save on a desktop document with no file. A `.scad` for one text file, a `.scadproj` otherwise;
    /// [`save_as_action`](crate::save::save_as_action) runs the dialog and the document moves to the
    /// new file. Desktop only: the web's Save downloads and never routes here.
    SaveAs,
    /// Manual update check (TB) — the Settings modal's "Check for updates" button. macOS only: the
    /// sole platform with signed updater artifacts ([`crate::update`]).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    CheckUpdates,
    /// Open the self-update dialog (TB) — the header's gold "UPDATE x.y.z" badge. macOS only.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    OpenUpdate,
}

/// The in-flight "Add files to the project" pick (Z.3.3) — a MULTI-file picker off the main thread, twin
/// of [`OpenDialog`]. `Some(paths)` on pick (empty vec if the user picked nothing), `None` if cancelled;
/// `poll_add_dialog` drains it, importing each file (text → editable, binary → asset) into the project.
#[derive(Resource, Default)]
// Native-only: the drainer (`poll_add_dialog`) + the panel's Add button are both desktop-gated, so on
// wasm this resource is unused entirely: the browser picker (Z.3.10) bridges through
// `jobs::WebFilePick` instead, since a DOM event can't be polled as a Task.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct AddFileDialog(pub(crate) Option<Task<Option<Vec<PathBuf>>>>);

/// Inline file-rename state for the Project tab (Z.3.3): `editing` is the row currently showing a text
/// field (double-click a filename to start), `buf` its live text, `commit` the `(row, new-name)` set on
/// Enter for `project_files_action` to apply. Folded into `PanelWriters` (panel_ui is at its param cap).
#[derive(Resource, Default)]
pub(crate) struct RenameUi {
    pub(crate) editing: Option<usize>,
    pub(crate) buf: String,
    pub(crate) commit: Option<(usize, String)>,
    /// Request keyboard focus on the next frame the rename field renders (set when editing starts).
    pub(crate) focus: bool,
    /// The `(old, new)` name of the last APPLIED rename, for `panel_ui` to re-key its per-file
    /// customizer-defaults map (Z.3.10). That map is a `Local` keyed by `editor.path`, so a rename
    /// used to miss its own entry and re-capture "as-loaded" defaults from the already-customized
    /// buffer — permanently poisoning Reset-to-default for that file. The handler that renames is a
    /// different system and can't reach a `Local`, so it reports the move here instead. Carries the
    /// POST-dedup name: `rename_file` may hand back `foo-1.scad` when the user typed `foo.scad`.
    /// TG.5: a queue, because a Save As re-home moves every file of the document in one landing.
    pub(crate) renamed: Vec<(PathBuf, PathBuf)>,
}

/// The round-trip SAVE target for the hotchkiss.io media item this session edits (W.5.7): the
/// `PUT /media/<ref>/variants` URL, derived from the editor deep-link's `?model=` path (the stable
/// `media_ref` rides it — [`save_target::derive`](crate::save_target::derive)). `Some` only on the web
/// when `?model=` names a single media item — it gates the "Save to hotchkiss.io" affordance (a generic
/// external `.scad`, or no param, ⇒ `None` ⇒ no button, so the app never dangles a write against a URL
/// that isn't an item). Always `None` on desktop (no URL params).
#[derive(Resource, Default)]
pub(crate) struct SaveTarget(pub(crate) Option<String>);

/// The media ITEM this session edits (Z.3.10): the `/media/<ref>` URL, one level up from [`SaveTarget`]
/// and derived from the same `?model=` by the same gate ([`save_target::item`](crate::save_target::item)).
/// The item owns the WRITABLE METADATA — `PUT` it a JSON title to rename — while its `/variants` child
/// owns the bytes. `Some` under exactly the same conditions as [`SaveTarget`]; it gates the rename
/// affordance so the app never dangles a write against a URL that isn't an item.
#[derive(Resource, Default)]
pub(crate) struct MediaItem(pub(crate) Option<String>);

/// Where the app's wordmark navigates HOME to, from the page URL's `?back=` parameter (W.3.7.4).
///
/// A host page that gives the tool the whole viewport also takes away its own nav, so the app has to
/// carry the way back. It stays HOST-AGNOSTIC about where that is (fab-gui is embeddable — see
/// `docs/web-embed.md`): no `?back=`, no link, and the wordmark renders exactly as it does on desktop.
///
/// The value is attacker-reachable — anyone can hand someone a `/3d/editor?back=…` URL — and it ends up
/// in `location.href`, so [`Self::from_param`] admits ONLY a relative same-origin path. Otherwise the
/// editor becomes an open redirect wearing the site's chrome, which is a credible phishing step.
#[derive(Resource, Default)]
pub(crate) struct BackLink(pub(crate) Option<String>);

impl BackLink {
    /// Accept `raw` only as a SAME-ORIGIN RELATIVE path: it must start with `/` and must not start
    /// with `//` (protocol-relative — `//evil.com` is a different ORIGIN despite looking like a path)
    /// or `/\` (which several engines normalize to `//`). Absolute URLs are refused outright rather
    /// than origin-checked: the app can't know the host's canonical origin, and "looks like our
    /// domain" is exactly the check phishing beats.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))] // only the wasm boot reads a page URL
    pub(crate) fn from_param(raw: Option<&str>) -> Self {
        let ok = raw.map(str::trim).filter(|v| {
            v.starts_with('/') && !v.starts_with("//") && !v.starts_with("/\\") && !v.contains('\\')
        });
        BackLink(ok.map(str::to_string))
    }
}

/// Inline rename state for the media ITEM's title (Z.3.10) — the document-level twin of [`RenameUi`],
/// which renames files INSIDE the project. `commit` is the typed title, taken by the handler that PUTs
/// it. Folded into `PanelWriters` for the same param-cap reason.
#[derive(Resource, Default)]
pub(crate) struct ItemRenameUi {
    pub(crate) editing: bool,
    pub(crate) buf: String,
    /// Request keyboard focus on the next frame the field renders (set when editing starts).
    pub(crate) focus: bool,
    pub(crate) commit: Option<String>,
}

/// Panel → seam outputs, written by `panel_ui` each frame and read by the 3D systems: `over_ui`
/// yields the camera orbit when the pointer is on a panel; `width_px`/`top_px`/`bottom_px` inset the
/// 3D viewport inside the left panel + top tab bar + bottom status bar (U.3). Bundled into one
/// resource so `panel_ui` stays under Bevy's 16-param cap.
#[derive(Resource, Default)]
pub(crate) struct PanelSeam {
    pub(crate) over_ui: bool,
    pub(crate) width_px: f32,
    pub(crate) top_px: f32,
    pub(crate) bottom_px: f32,
}

/// Which top-level workflow tab is active (U.3). App-wide source of truth: the top tab bar sets it,
/// the left panel routes its content on it, and `sync_tab_modes` maps it onto the print/editor flags
/// the camera + visibility systems already react to. Model → Parts → Orientation → Export mirrors the
/// slice pipeline (source → cut → seat → pack); see docs/workflow-tabs-mockup.html.
#[derive(Resource, Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(crate) enum Tab {
    /// The project's files (Phase Z, always first): the file list + entry marker + open/add/rename. Not a
    /// pipeline STAGE — document management, orthogonal to Model→Export — so it shares Model's index.
    Project,
    #[default]
    Model,
    /// The OpenSCAD-style Customizer (X.2) — shown between Model and Parts only when the model exposes
    /// parameters. Not a pipeline STAGE: a param edit is a Model re-render, so it shares Model's index.
    Customize,
    Parts,
    Orientation,
    Export,
}

impl Tab {
    /// The pipeline tabs in order with their bar labels — Project + Customize slot in around them (both
    /// conditional-or-first, inserted by the bar builder), so they're NOT in this fixed array.
    pub(crate) const ALL: [(Tab, &'static str); 4] = [
        (Tab::Model, "Model"),
        (Tab::Parts, "Parts"),
        (Tab::Orientation, "Orientation"),
        (Tab::Export, "Export"),
    ];
    /// Pipeline-order index — indexes [`Pipeline::dirty`] (Model 0 → Export 3).
    pub(crate) fn index(self) -> usize {
        match self {
            // Project + Customize share Model's pipeline slot — neither is a distinct stage.
            Tab::Project | Tab::Model | Tab::Customize => 0,
            Tab::Parts => 1,
            Tab::Orientation => 2,
            Tab::Export => 3,
        }
    }
}

/// The auto-picked (eventually manual) orientations as `fab::Orient3` for `reslice`. Empty until the
/// print-orientation preview runs and seeds the map — then every slice honours them. The slice
/// codegen gates onions / teardrops per SLAB, so this projects the per-component map to slab-level
/// via component 0 (a multi-component slab is presliced ⇒ no connectors ⇒ this gates nothing).
pub(crate) fn orient_inputs(orient: &Orient) -> Vec<fab::Orient3> {
    orient
        .map
        .iter()
        .filter(|((_, comp), _)| *comp == 0)
        .map(|((piece, _), up)| fab::Orient3 {
            piece: *piece,
            up: [up[0] as f64, up[1] as f64, up[2] as f64],
        })
        .collect()
}

/// Map placed connectors to the sliced spec: a connector's stack-cut index → its position in the
/// enabled-cut list (which is what `fab::reslice` indexes). Connectors on a disabled cut drop out.
pub(crate) fn resolve_conns(cuts: &Cuts, conns: &Conns) -> Vec<fab::Conn> {
    let enabled = cuts.enabled_indices();
    conns
        .list
        .iter()
        .filter_map(|pc| {
            enabled
                .iter()
                .position(|&si| si == pc.cut)
                .map(|ei| fab::Conn {
                    cut: ei,
                    pos: [pc.pos[0] as f64, pc.pos[1] as f64],
                    size: pc.size as f64,
                    kind: pc.kind,
                    screw: pc.screw.label(),
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::project::{ProjectDoc, ProjectHome};

    const BED: [f32; 3] = [256.0; 3];

    fn cut_part(at: &[f32]) -> Part {
        let mut p = Part::default();
        for &a in at {
            p.cuts.list.push(CutDef {
                axis: Axis::Z,
                at: a,
                enabled: true,
            });
        }
        p
    }

    /// A saved two-file `.scadproj`-homed document, the editor viewing (and holding) file 0.
    fn saved_project() -> (ProjectDoc, EditorBuf) {
        let mut p = ProjectDoc::single(
            "main.scad",
            "cube(1);",
            ProjectHome::ScadProj(PathBuf::from("/m/brace.scadproj")),
        );
        p.add_file("lib.scad", "module m(){}".into());
        p.mark_saved(p.rev());
        let mut e = EditorBuf::default();
        doc_into_editor(&mut e, &p, 0);
        (p, e)
    }

    /// TG.1: the bug chotchki hit. Viewing another file reloads `editor.dirty` from THAT file, so a
    /// gate on it went grey; the document's state survives the switch.
    #[test]
    fn unsaved_survives_a_switch_that_reloads_the_editor() {
        let (mut p, mut e) = saved_project();
        let doc = DocState::default();
        let live = config::config_fp(&[Part::default()], BED);
        assert!(!doc.derive(&p, e.dirty, &live));

        e.text = "cube(2);".into(); // type in main.scad
        e.dirty = true;
        assert!(
            doc.derive(&p, e.dirty, &live),
            "a live edit is unsaved before any flush"
        );

        // Click lib.scad: flush, switch, rehydrate — the apply_switch_file / file_ops sequence.
        p.flush_active(&e.text);
        p.set_active(1);
        doc_into_editor(&mut e, &p, 1);
        assert!(
            !e.dirty,
            "the view flag reloads clean — this is what the old gate read"
        );
        assert!(
            doc.derive(&p, e.dirty, &live),
            "the document is still unsaved"
        );

        // A structural change on a clean view (the reported case: add a file, nothing typed).
        let (mut p, e) = saved_project();
        p.import("logo.png", vec![0x89, b'P']);
        assert!(doc.derive(&p, e.dirty, &live));
    }

    /// TG.1's config baselines: an auto-plan over NO saved plan reads clean (a reopen re-derives it),
    /// Reset-to-auto over a SAVED plan reads unsaved, and so does a bed change.
    #[test]
    fn config_baselines_auto_plan_reset_and_bed() {
        let (p, e) = saved_project();
        let mut doc = DocState::default();

        // Opened with no saved plan: poll_job re-takes the baseline from the freshly built parts.
        let mut parts = vec![Part::default(), cut_part(&[10.0])];
        doc.rebaseline(config::config_fp(&parts, BED));
        assert!(!doc.derive(&p, e.dirty, &config::config_fp(&parts, BED)));

        // The auto-plan lands on part 0 (empty baseline): a change until adopted, clean after.
        parts[0] = cut_part(&[100.0, 200.0]);
        assert!(doc.config_dirty(&config::config_fp(&parts, BED)));
        doc.auto_planned(0, config::part_fp(&parts, 0));
        assert!(!doc.derive(&p, e.dirty, &config::config_fp(&parts, BED)));

        // Reset-to-auto on part 1, which HAD a saved plan: its cuts wipe, a new plan lands — unsaved.
        parts[1] = Part::default();
        assert!(doc.config_dirty(&config::config_fp(&parts, BED)));
        parts[1] = cut_part(&[55.0]);
        doc.auto_planned(1, config::part_fp(&parts, 1));
        assert!(
            doc.derive(&p, e.dirty, &config::config_fp(&parts, BED)),
            "the saved plan is not what Save would write any more"
        );
        // ...until it's saved: the save re-takes the baseline with what it wrote.
        doc.rebaseline(config::config_fp(&parts, BED));
        assert!(!doc.derive(&p, e.dirty, &config::config_fp(&parts, BED)));

        // The bed is part of the config Save bakes.
        assert!(doc.derive(
            &p,
            e.dirty,
            &config::config_fp(&parts, [256.0, 256.0, 300.0])
        ));
    }

    /// TG.1: `ModelState::reset` forgets the baseline, so the open window before the new render lands
    /// reads clean instead of comparing a reset plan to the OLD model's.
    #[test]
    fn a_forgotten_baseline_reads_clean_until_retaken() {
        let mut doc = DocState::default();
        doc.rebaseline(config::config_fp(&[cut_part(&[10.0])], BED));
        let reset = config::config_fp(&[Part::default()], BED);
        assert!(doc.config_dirty(&reset));
        doc.forget_baseline();
        assert!(!doc.config_dirty(&reset));
        doc.baseline_or(&reset); // sync_doc_state's first step
        assert!(!doc.config_dirty(&reset));
        // The new model's auto-plan then lands on that empty slot and is adopted.
        let planned = [cut_part(&[50.0])];
        doc.auto_planned(0, config::part_fp(&planned, 0));
        assert!(!doc.config_dirty(&config::config_fp(&planned, BED)));
    }

    /// The system itself, headless: it publishes the predicate into `DocState.dirty`, takes the
    /// baseline on its first run, and tracks a cut moved afterwards.
    #[test]
    fn sync_doc_state_publishes_the_document_state() {
        let (p, e) = saved_project();
        let mut app = App::new();
        app.insert_resource(p)
            .insert_resource(e)
            .insert_resource(Parts(vec![cut_part(&[10.0])]))
            .insert_resource(SceneCfg {
                source: None,
                stl: None,
                bed: BED,
                printer: crate::scene::builtin_printer(),
                root: None,
                tmp: std::env::temp_dir(),
                reslice_on_start: false,
                cut_pct: 50.0,
            })
            .init_resource::<DocState>()
            .add_systems(Update, crate::sync_doc_state);
        app.update();
        assert!(
            !app.world().resource::<DocState>().dirty,
            "first run baselines"
        );

        app.world_mut().resource_mut::<Parts>().0[0].cuts.list[0].at = 12.0; // drag the cut
        app.update();
        assert!(app.world().resource::<DocState>().dirty);

        app.world_mut().resource_mut::<Parts>().0[0].cuts.list[0].at = 10.0; // and back
        app.update();
        assert!(
            !app.world().resource::<DocState>().dirty,
            "config is a comparison, not a latch"
        );

        app.world_mut()
            .resource_mut::<crate::project::ProjectDoc>()
            .set_entry(1);
        app.update();
        assert!(app.world().resource::<DocState>().dirty);
    }

    /// `?back=` reaches `location.href`, so the gate is "relative same-origin path or nothing".
    #[test]
    fn back_link_takes_relative_paths_only() {
        assert_eq!(BackLink::from_param(Some("/3d")).0.as_deref(), Some("/3d"));
        assert_eq!(
            BackLink::from_param(Some("/3d/gallery?page=2"))
                .0
                .as_deref(),
            Some("/3d/gallery?page=2"),
        );
        // Absent → no link at all; the wordmark stays the plain label it is on desktop.
        assert_eq!(BackLink::from_param(None).0, None);

        // Every off-origin shape is refused. `//evil.com` is protocol-relative — a DIFFERENT origin
        // that merely looks like a path, and the reason a bare `starts_with('/')` is not enough.
        for bad in [
            "//evil.com",
            "//evil.com/3d",
            "/\\evil.com",
            "/\\/evil.com",
            "https://evil.com",
            "http://evil.com",
            "javascript:alert(1)",
            "3d",
            "",
            "   ",
        ] {
            assert_eq!(BackLink::from_param(Some(bad)).0, None, "admitted {bad:?}");
        }
    }
}
