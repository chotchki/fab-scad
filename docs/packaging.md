# Native packaging (Phase 18 spike results)

**Verdict: cargo-packager works for this workspace, first try.** One `Packager.toml` at the
root bundles BOTH binaries (fab-gui as the .app, `fab` riding along in Contents/MacOS) plus the
Bevy assets, and emits a mountable DMG. The two-package workspace shape (root + gui member)
caused zero friction.

## Local build

One command for local dogfooding — builds the release bins, packages just the `.app` (skips the DMG),
and ad-hoc signs it so it launches on this machine:

```
bash packaging/macos/build-app.sh          # → target/packager/fab-scad.app, ad-hoc signed
```

Ad-hoc (`codesign -s -`) is enough to RUN it here; it is NOT Developer-ID / notarized, so `spctl` still
rejects it for Gatekeeper distribution — that paid path lives in CI (see "signing" below).

The raw steps the script wraps (e.g. to also emit the DMG):

```
cargo build --release --workspace --bins   # packager does NOT build — binaries must exist
cargo packager --release                   # reads Packager.toml → target/packager/ (app + dmg)
```

Artifacts: `target/packager/fab-scad.app` (~115 MB) and `fab-scad_0.1.0_aarch64.dmg` (~40 MB
compressed). Verified: the bundled `fab --help`/`--version` run; the bundled fab-gui drove the
FULL pipeline (scripted screenshot harness — load .scad, cut, reslice, shot) from the .app AND
from the mounted read-only DMG, with the icon font loading from `Contents/Resources/assets`.

The one code change this needed: `assets_dir()` in gui/src/main.rs bakes the dev crate path;
packaged bundles fall back to exe-relative `../Resources/assets` (mac bundle), then
`assets/` beside the exe (the Windows/Linux shape). Bevy resolves assets relative to the
EXECUTABLE, not Resources — the fallback bridges that (bevy#15618, closed-as-workaround).

## CI (`release-native.yml`, signing wired W.2.2)

A product `vX.Y.Z` tag builds macos-latest → signed app+dmg and windows-latest → NSIS, and attaches
both installers to the tag's GitHub Release; `release-web.yml` fires on the same tag and adds the
wasm bundle — ONE release, three artifacts, created by the macOS job and attached to by the other
two (see "Auto-update (TB)" for why the order is forced). A legacy `web-v*` tag still gets its own
web-only release, never marked Latest. The tag must equal Packager.toml's version (checked in CI, as is the CFBundleVersion
pin). Manual dispatch still works → CI artifacts only, no release. `packaging/winget/` holds the
draft winget-pkgs manifests (placeholders for the release URL + SHA256; unsigned NSIS is
accepted — only MSIX requires Authenticode).

## The release gate: no green CI, no release (AM, post-v1.1.0)

v1.1.0 shipped from a commit whose CI was red — nobody noticed because the release workflows
never look at CI. Two layers now make that impossible:

1. **Tag ruleset** ("release tags require green CI", repo ruleset 19646314, bypass: nobody):
   pushing a `v*` or `web-v*` tag requires the tagged commit's five CI checks
   (`build`/`kani`/`miri`/`asan`/`boot-gate`) to be COMPLETED + SUCCESS — a red or still-running
   commit REJECTS the tag push itself, so no release workflow ever fires. Created via
   `gh api repos/chotchki/fab-scad/rulesets` (it's repo config, not a file — re-create from this
   section if the repo is ever rebuilt). Practical effect: after landing on main, WAIT for CI
   before tagging; a too-early tag just bounces, retag when green.
2. **`gate` job** in release-native + release-web (defense-in-depth for a deleted/bypassed
   ruleset or API-created tags): every packaging job `needs: gate`, which queries the tagged
   SHA's check-runs and fails unless all five are green. Non-tag dispatches (CI artifacts only,
   no publish) pass through ungated.

Proof: pushing a test tag on the red v1.1.0 commit is rejected at the ruleset (AM.3).

macOS signing is SECRETS-GATED: with all six secrets set the run produces a Developer-ID-signed,
notarized, STAPLED .app and DMG and `spctl`-asserts both in CI; with any missing it builds
unsigned (warnings, same artifacts). The pipeline is cargo-packager's own — it imports the .p12
from `APPLE_CERTIFICATE` into a temp keychain, codesigns with hardened runtime + timestamp,
submits to `notarytool`, staples the .app, signs the DMG — plus two workflow post-steps it
doesn't do itself: notarize+staple the DMG, and the `spctl` assessment. The identity is injected
by APPENDING `signing-identity` to Packager.toml at run time (that's why `[macos]` must stay the
LAST table there); it's never committed, so local builds and secretless dispatches keep working.

## The signing ceremony (chotchki, one-time, ~$99/yr)

Status 2026-07-22: steps 1–2 were ALREADY DONE (existing enrollment, team G53N9PU948; the
Developer ID Application cert in the login keychain is valid to **2027-02-01** — builds after
that need a renewed cert and refreshed `APPLE_CERTIFICATE`/`_PASSWORD` secrets; already-shipped
notarized builds stay valid, timestamped signatures outlive the cert). The bundle identifier
`io.hotchkiss.fab-scad` is just reverse-DNS `fab-scad.hotchkiss.io` — and Developer ID
distribution needs NO App ID registered in the portal (that's App Store / provisioning turf).

1. **Enroll** in the Apple Developer Program (developer.apple.com, personal account, $99/yr).
   Approval can take 24–48h.
2. **Certificate**: portal → Certificates → create **Developer ID Application** (needs a CSR:
   Keychain Access → Certificate Assistant → Request a Certificate From a Certificate Authority,
   saved to disk). Download, double-click into the login keychain, then export the cert+key pair
   as a password-protected `.p12` (Keychain Access → export).
3. **Notarization key**: App Store Connect → Users and Access → Integrations → App Store Connect
   API → Team key, role **Developer**. Download the `.p8` (ONE shot — it can't be re-downloaded),
   note the Key ID and the Issuer ID shown on that page.
4. **GitHub secrets** (repo → Settings → Secrets → Actions), all six:
   - `APPLE_SIGNING_IDENTITY` — the cert's common name, `Developer ID Application: <name> (<team id>)`
     (copy it from Keychain Access, or `security find-identity -v -p codesigning`)
   - `APPLE_CERTIFICATE` — the .p12, base64: `base64 -i cert.p12 | pbcopy`
   - `APPLE_CERTIFICATE_PASSWORD` — the export password
   - `APPLE_API_KEY` — the Key ID (e.g. `2X9R4HXF34`)
   - `APPLE_API_ISSUER` — the Issuer ID (a UUID)
   - `APPLE_API_KEY_P8` — the raw contents of the `.p8` file
5. Dispatch `release-native`, download the DMG artifact, and check Gatekeeper for real:
   mount + copy the .app with quarantine intact, `spctl -a -t exec -vv` says
   `source=Notarized Developer ID`, first open shows no warning.

DONE + PROVEN 2026-07-22 by the v1.0.0 release: fresh quarantined download of the released
DMG → `spctl` accepted BOTH the dmg (`-t open --context context:primary-signature`) and the
.app copied out of it (`-t exec`) as `Notarized Developer ID`, staples valid on each.

Once the cert is in the login keychain, local `cargo packager` builds can sign too (add the
identity via `-c` or a temp append) — but ad-hoc `build-app.sh` stays the dogfood default.

## The signing bill (decided 2026-07-22: macOS bought, Windows deferred)

- **macOS: unavoidable for real distribution, so it's happening.** Sequoia killed
  right-click-open; unsigned DMGs mean a Settings→Open-Anyway dance per user. Apple Developer
  Program $99/yr. Tooling REVISED from the original rcodesign plan: cargo-packager's built-in
  codesign→notarytool→staple path (verified in its 0.11.8 source) does the whole job, and since
  the mac binaries must be BUILT on a macOS runner anyway, `notarytool` is free — rcodesign's
  Linux-CI-friendliness was solving a problem this pipeline doesn't have.
- **Windows: optional to START.** winget pins SHA256, needs no Authenticode for NSIS — ship
  unsigned, eat SmartScreen warnings (winget installs mostly bypass the browser SmartScreen
  prompt anyway). When warnings matter: Azure Artifact Signing, $9.99/mo, US individuals OK,
  needs a PAID Azure subscription; EV lost its SmartScreen bypass in 2024 — never pay EV
  premium for reputation.
- **OpenSCAD is NOT bundled** (GPL distributor obligations + size; nightlies are signed/
  notarized upstream since ~2025). Detect-and-guide stays: `Openscad::discover` probes, the
  doctor explains. Pin a minimum snapshot when the GUI grows an install prompt.
- **Hardened-runtime caveat for the dormant JIT**: notarization requires hardened runtime
  (cargo-packager passes `--options runtime`), which blocks writable+executable pages. FAB_JIT
  is OFF and stays a correctness asset, so nothing breaks today — but if the Cranelift JIT ever
  ships enabled, the signed app needs a `com.apple.security.cs.allow-jit` entitlements plist
  wired via `[macos] entitlements`.

## Re-verified 2026-07-14 (W.2, post-fab-gui)

Still works after the whole fab-gui rebuild (bevy diet, egui flip, the theme + `include_bytes!` fonts,
the static Manifold/TBB kernel). `otool -L target/release/fab-gui` lists **zero non-system dylibs** — the
kernel is statically linked — and the fonts are baked in, so the `.app` has NO runtime dylib or asset
dependency: fully self-contained. Verified: the bundled `fab-gui cube.scad --screenshot` rendered the
full themed UI + the model from inside the `.app` (Oswald/Quattrocento + the navy/gold theme + the kernel
all resolve from the bundle). **App icon added** — a navy/gold isometric box, source `packaging/macos/
icon.svg` → `make-icon.sh` renders a 1024 master (headless Chrome) then packs BOTH `fab-scad.icns`
(macOS, `sips`+`iconutil`) and `fab-scad.ico` (Windows, ImageMagick multi-size), wired in `Packager.toml`'s
`icons` (cargo-packager picks per platform).

## Auto-update (TB)

The macOS app updates ITSELF: on launch (packaged builds only — a bare `cargo run` has nothing to
swap) a background task fetches `latest.json` off the newest GitHub release; a newer version raises
a gold UPDATE badge in the header, the badge opens a dialog, and "Install and relaunch" downloads
the signed `.app.tar.gz`, minisign-verifies it, swaps the bundle in place and restarts into the same
model. PROMPTED, never silent — the badge can sit there all week. Manual check: Settings → "Check
for updates" (that path also reports "up to date" and errors; the launch check never nags, because a
release mid-upload 404s exactly like "no update"). Opt out with `FAB_UPDATE_CHECK=off`.

Mechanism: `cargo-packager-updater` 0.2.3 in fab-gui (macOS-gated dep) + artifacts from the
`cargo-packager` 0.11.8 we already run — with `CARGO_PACKAGER_SIGN_PRIVATE_KEY` set, its
`sign_outputs` tars the ALREADY-stapled `.app` into `fab-scad.app.tar.gz` and writes a minisign
`.sig` beside it (ordering verified in its source: staple happens inside `package()`, the tar after).
CI is pinned to 0.11.8 now — the tar layout + signature format are a shipped contract with every
installed app, so packager upgrades happen in the repo, not silently in a runner.

What CI adds per `v*` tag (macOS job only): the tarball, plus `latest.json` written by
`packaging/macos/make-update-manifest.sh` — the SAME script the e2e test runs, so the published
shape and the parsed shape cannot drift. Two landmines that script exists to encode:

- The platform key is **`macos-aarch64`**. The updater's own 0.2.3 docs say `darwin-aarch64`; its
  CODE says otherwise (`get_updater_target()` returns "macos"). Copy the docs and updates silently
  never fire.
- `format: "app"` is REQUIRED per platform entry, and `pub_date` must be strict RFC 3339 — either
  wrong fails deserialization of the ENTIRE manifest.

The app polls `releases/latest/download/latest.json` — a plain web redirect, NOT the GitHub API, so
no rate limits and no auth (public repo is load-bearing: the cross-host redirect strips auth
headers). There WAS a self-inflicted 404 window: the release went public when the FIRST of its
three publishers landed, and `latest.json` 404ed until the macOS job uploaded it (3.5 minutes on
v1.4.4, forever if that job died). Since TE.4.5 only the macOS job creates the release or marks it
latest. The Windows job and `release-web` run `packaging/wait-for-macos-release.sh` first, which
holds them until the tag's release is published with the dmg on it, and fails them after an hour
if it never is. A dead macOS job now means NO release, and the other two get re-run once it is
fixed. NOT yet proven on a real tag: publish steps only run on one, so v1.5.0 is the first test.

### The update-signing key ceremony (SECOND ceremony, independent of Apple's)

Minted 2026-08-11, passwordless (`cargo packager signer generate --password ""` — the key lives
inside a secret store either way; a password stored beside it protects nothing), private key at
`~/.config/fab-scad/update-signing.key` (0600), public key baked into `gui/src/update.rs::PUBKEY`.

1. Repo secret (the one step a human must run):
   `gh secret set CARGO_PACKAGER_SIGN_PRIVATE_KEY --repo chotchki/fab-scad < ~/.config/fab-scad/update-signing.key`
2. **Back the key file up to the password manager NOW.** GitHub secrets are write-only, and losing
   this key ORPHANS every installed app: the baked pubkey rejects anything a new key signs, so
   recovery is "everyone re-downloads a DMG by hand" — the exact chore this phase deletes.
   Rotating deliberately has the same cost; if it must happen, ship one release signed with the OLD
   key whose app embeds the NEW pubkey, then switch.
3. No password secret needed — the workflow hardcodes `CARGO_PACKAGER_SIGN_PRIVATE_KEY_PASSWORD=""`
   (the var must be SET or cargo-packager prompts interactively and hangs the job).

Secrets-gated like Apple signing: no key → no tarball, no manifest, a warning, and that release
simply isn't self-updatable — same artifacts as before TB.

### Limits (inherited from the updater crate, accepted + documented)

- The swap is NOT atomic and has NO rollback: old bundle → temp backup, new bundle → renamed in; a
  failure between leaves no app. The DMG on the release page is the recovery path. (Sparkle does
  this better; it also isn't Rust and isn't 30 lines of glue.)
- A translocated / run-from-DMG / external-volume app CANNOT self-update: the updater's first move
  is a plain `fs::rename` into `$TMPDIR`, which fails across devices (and translocation mounts are
  read-only besides). The dialog detects both up front — the `AppTranslocation` path marker AND a
  bundle-vs-tempdir device mismatch — and says "copy to /Applications" instead of failing after a
  40 MB download.
- If `/Applications` isn't writable, the updater falls back to an osascript admin-password prompt —
  that dialog is macOS asking, not us.
- **Never add App Sandbox** to the entitlements: sandboxed apps cannot self-update (updater #397).
  Hardened runtime + notarization WITHOUT sandbox — today's exact signing config — is the proven
  combination. The update payload itself needs no notarization (the app's own downloads carry no
  quarantine xattr), but the tarred `.app` ships signed + stapled anyway because it IS the release
  bundle.
- Updates flow only FORWARD (strict semver `>`), and only for versions that shipped WITH the
  updater: the first TB release can update nothing retroactively — v1.3.2-and-earlier installs get
  one last manual DMG download.

Proof: `gui/tests/update_e2e.rs` (macOS) drives manifest → signature → localhost download →
verify → REAL bundle swap on disk, plus a tampered-payload must-fail check. What it can't reach —
the GitHub redirect chain and Gatekeeper on the swapped bundle — got its manual through-the-app
check on a real install: an installed app updated itself to v1.4.0 (TB.5, closed 2026-10-04).

## Known gaps before a real release

- ~~CFBundleVersion is a build timestamp~~ — PINNED (W.2.2.1): `packaging/macos/Info.plist`
  merges over the generated plist via `[macos] info-plist-path`; build-app.sh + CI fail on
  drift from Packager.toml's version. Bump both together on release.
- ~3k absolute source paths embedded in the binary (standard Rust debug metadata) —
  `--remap-path-prefix` if we care.
- Decide winget shape BEFORE first submission (renames are painful): one NSIS installer with
  PATH registration for `fab`, or `fab` as a separate portable package.
