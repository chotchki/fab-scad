# Spec Delta

## Purpose

What the multi-plate Bambu `.3mf` written by `fab make`, `fab slice --3mf` and the app's Export (desktop and web) must be: a project Bambu Studio opens with every plate and every piece where fab packed it, aimed at a named Bambu printer even when no `printers.toml` is around.

## ADDED Requirements

### Requirement: Bambu Studio opens the plates file as a project
A plates `.3mf` SHALL open in Bambu Studio 2.8.2 as a project: no "The 3mf file has invalid config, load geometry data only" message, one Bambu plate per packed plate, and every piece on the plate it was packed onto. The same file SHALL load through Bambu Studio's command line (`--export-3mf`) without crashing, and its re-exported project SHALL keep the plate count and each piece's plate.

#### Scenario: Multi-plate export opened in the app
- **WHEN** a model whose pieces pack onto 8 plates is exported and opened in Bambu Studio 2.8.2 with File > Open Project
- **THEN** no invalid-config message appears, Bambu shows 8 plates, and each piece sits on the plate it was packed onto

#### Scenario: Headless round trip
- **WHEN** Bambu Studio 2.8.2's command line loads a plates file with `--export-3mf` into an output directory
- **THEN** it exits 0, and the exported project has the same number of plates with each piece on the same plate

### Requirement: The plates file always names a Bambu printer
Every plates file SHALL carry a complete Bambu project configuration for one Bambu printer: the printer model, the printer, process and filament preset names, a nozzle diameter per nozzle, and an extruder type per nozzle. There SHALL be no export path that writes a plates file without them, and every path SHALL write the same configuration for the same printer: `fab make`, `fab slice --3mf`, desktop Export, web Export, and the plates file a publish attaches.

#### Scenario: Installed app with no printers.toml
- **WHEN** the desktop app is launched from Finder (no `printers.toml` above its working directory) and exports plates
- **THEN** the file names the default printer's model and presets, and Bambu Studio opens it as a project

#### Scenario: Web export
- **WHEN** the web build exports plates
- **THEN** the file carries the same configuration the desktop app writes for the same printer

#### Scenario: fab slice
- **WHEN** `fab slice --3mf` writes a plates file with no `--printer`
- **THEN** it targets the same default printer `fab make` does, not a bare bed size

### Requirement: Default printer
When a `printers.toml` is found, its default printer (or the one named by `--printer`) SHALL be the target. When none is found, the target SHALL be the Bambu Lab H2C with a 0.4 mm nozzle, `0.20mm Standard @BBL H2C` process and `Bambu PLA Matte @BBL H2C` filament, as saved by Bambu Studio 2.8.2. The app's starting bed SHALL be that printer's usable area, not a generic 256 mm cube.

#### Scenario: No printers.toml
- **WHEN** an export runs where no `printers.toml` is found
- **THEN** the plates file targets "Bambu Lab H2C" / "Bambu Lab H2C 0.4 nozzle", and the app's bed starts at 300 x 320 x 325 mm

#### Scenario: printers.toml picks a printer
- **WHEN** a `printers.toml` is found and `--printer H2C` (or its default) selects a printer
- **THEN** that printer is the target

#### Scenario: The other built-in printer
- **WHEN** no `printers.toml` is found and `--printer H2D` is given
- **THEN** the plates file targets "Bambu Lab H2D" / "Bambu Lab H2D 0.4 nozzle", as saved by Bambu Studio 2.8.2, on a 350 x 320 plate packed within x 25 to 325

### Requirement: Plate grid and usable area come from the printer
The plate size SHALL be the target printer's printable area as Bambu defines it (H2C: 330 x 320 mm), and plates SHALL tile Bambu's plate grid for that size, so each piece falls inside its own plate. Pieces SHALL be packed only where every nozzle of the printer can print (H2C: x 25 to 325 mm, y 0 to 320 mm within each plate), so Bambu's automatic filament-to-nozzle mapping can't leave a piece outside its nozzle's reach. A bed configured in the app or a model's saved config SHALL only narrow that area, never widen it or move a piece outside it.

#### Scenario: H2C export
- **WHEN** pieces are exported for the H2C
- **THEN** the file's printable area is 330 x 320, and every piece's footprint lies within x 25 to 325, y 0 to 320 of its plate

#### Scenario: Each piece intersects only its own plate
- **WHEN** an export spans 8 plates (3 columns, rows running into -Y)
- **THEN** every piece's world-space footprint intersects exactly one plate cell of Bambu's grid for that printer's printable area (1.2x stride), and it is the cell of the plate the piece was packed onto

#### Scenario: Configured bed larger than the shared reach
- **WHEN** the app's bed is set to 330 x 320 and pieces are exported for the H2C
- **THEN** pieces are still packed within x 25 to 325 of each plate

#### Scenario: Configured bed smaller than the shared reach
- **WHEN** the app's bed is set to 256 x 256 and pieces are exported for the H2C
- **THEN** pieces are packed within a 256 x 256 area that lies inside x 25 to 325, y 0 to 320 of each plate

### Requirement: The file carries the Bambu version its configuration came from
The plates file's application stamp and its configuration's version SHALL both be the Bambu Studio version that wrote the configuration it carries (2.8.2.61 for the shipped H2C), so Bambu Studio doesn't treat it as an older file and rewrite its settings for compatibility.

#### Scenario: No old-version rewrite
- **WHEN** Bambu Studio 2.8.2's command line loads an H2C plates file
- **THEN** its log reports the file as version 2.8.2.61 and none of its "old 3mf version" compatibility rewrites

### Requirement: A failed export writes nothing
When an export fails (a piece doesn't fit the packing area, or the model has no pieces), no plates file SHALL be created, and a plates file already at the target path SHALL be left as it was. The command SHALL exit non-zero, or the app SHALL show the failure in its status, naming the reason.

#### Scenario: Piece too big for the bed
- **WHEN** `fab make` runs on a model with a piece that doesn't fit the packing area, and no plates file exists yet
- **THEN** it exits non-zero naming the piece and the area, and no `<model>-plates.3mf` exists afterwards

#### Scenario: Earlier plates file survives a failed re-export
- **WHEN** a plates file from an earlier successful export sits at the target path and a new export of the same model fails
- **THEN** the earlier file is byte-for-byte unchanged

### Requirement: A printer without a shipped configuration still opens as a project
A printer selected through `printers.toml` that has Bambu preset names but no shipped configuration SHALL get a plates file naming its printer model, presets and a nozzle diameter per nozzle, which Bambu Studio opens as a project with its plates.

#### Scenario: A printer configured by preset names
- **WHEN** `printers.toml` selects a Bambu printer configured only by its model, printer, process and filament preset names and nozzle diameters, and plates are exported
- **THEN** the file names that printer model and those presets, Bambu Studio 2.8.2 opens it with every plate and no invalid-config message, and its command line loads it and keeps every piece on its plate
