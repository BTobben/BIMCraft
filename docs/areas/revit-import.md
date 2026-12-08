# Revit files and the Revit import

Revit 2012, 2013 and 2014 projects can be opened through the desktop or with `bimcraft-cli run model.rvt`.
Use `bimcraft-cli info model.rvt` to see the detected release, the inventory and any decoding error. The import report
lists elements left out and geometry approximations. The checks for these releases used local projects and the
[Autodesk Revit 2014 samples](https://help.autodesk.com/cloudhelp/2014/ENU/Revit/files/GUID-61EF2F22-3A1F-4317-B925-1E85F138BE88.htm).

The basic inventory can scan partitions above the regular stored-stream cap in bounded windows. It decompresses the
partition into a temporary file and indexes the leading record chain to retain ownership and absolute record offsets
across window boundaries. The temporary file is discarded after the scan. Use `bimcraft-cli info model.rvt --partition
Partitions/0` to check the gzip members directly without a temporary file. The full geometry and detailed inventory
passes still need the contiguous partition bytes.

Use **bimcraft-cli source FILE** to inspect the Revit source records of an RVT or of the BIMCraft project saved from it.
Each imported element is joined to its original record by its BIMCraft GUID. Instance parameter values stay with the
element, and decoded type values are stored once per source type. The document GUID is kept where present and the SHA-256
identifies the exact imported revision. A source field is absent if it could not be established.

Run `bimcraft-cli import-revit host.rvt references.json host.bimc` to apply the available exports in one import.
List the exports in a JSON manifest. Each entry is optional and its path can be relative to the manifest.

```json
{
  "reference": "properties.json",
  "details": "details.json",
  "legend_layouts": ["legend-layout.json"],
  "sheets": "sheets-vectors.json",
  "project_semantics": "project-semantics.json",
  "links": "bound-links.json"
}
```

The command recovers editable details and verified legend vectors before it places them on sheets. It then imports live
schedules and model links. Relative BIMCraft companion paths inside the link bindings are resolved beside the output
project. The JSON result includes the initial RVT import report and each export's result. The command saves the project
after the selected exports succeed. A reference from another host revision or a failed companion binding stops the save.
Unbound link instances are listed in the result.

A Revit API JSON export can enrich that source catalogue with
`bimcraft-cli run model.bimc --revit-reference reference.json --save enriched.bimc`.
The reference must identify the exact original RVT by SHA-256 and name its release. Records are joined by ElementId and their
UniqueIds checked for consistency. The source catalogue retains the API's instance and type parameter records, including raw
values, storage types, specification IDs and units where the API supplies them. A missing line style is filled when the API
confirms the source plane, owner view and line endpoints.

Use `bimcraft-cli run enriched.bimc --revit-drawings --save drawings.bimc` to turn verified legend vectors into
editable sheet annotations at 1:1. The source catalogue links the sheet to the Revit view and records the sheet origin in
the sketch plane. The drawing step preserves solid line colours and pen numbers from the API and applies them to imported
model lines that still use the default style. A repeated run keeps sheets and editable annotation that already exist.
If the source curves of a legend cannot be verified together, the command reports their IDs and leaves that legend for a later run.
For raster images, run [legend_layout.py](../../tools/revit-crosscheck/legend_layout.py) in a Dynamo CPython 3 node
in Revit 2024. Supply the Revit legend's ElementId, the original RVT's release and the JSON export path, in that order.
Keep the RVT on disk at its original revision while exporting. Then run
`bimcraft-cli run drawings.bimc --revit-legend-layout layout.json --save with-images.bimc`.
The layout step checks the RVT hash and release, and places axis-aligned pictures on the verified 1:1 legend using the
positions and drawing layers supplied by Revit. It may extend the paper to hold the pictures. Vectors stay in their
original source positions. The export records any matching Revit sheet viewports for inspection; the layout step attaches
the images to the standalone BIMCraft legend sheet. Keep layout JSON and project files with the user's own data.

For detail curves whose geometry could not be decoded from the RVT, first save a BIMCraft import and export its scope with
`bimcraft-cli source model.bimc > scope.json`. Run [detail_reference.py](../../tools/revit-crosscheck/detail_reference.py)
in a Dynamo CPython 3 node in Revit. Supply the original RVT path, the scope JSON path and the output JSON path, in that order.
The export uses the active original document or a detached working copy of the exact source revision.
Apply it with `bimcraft-cli run model.bimc --revit-detail-reference detail.json --save recovered.bimc`.
The command recovers straight details and full circles with solid styles on 1:1 XY legends and sheets. Each source view gets
a standalone BIMCraft sheet with editable details. The project's Revit source data retains the original coordinates and IDs.

For the drawings issued on paper, run [sheet_reference.py](../../tools/revit-crosscheck/sheet_reference.py) in a Dynamo
CPython 3 node in Revit. Supply the original RVT path, an empty export directory and `True` as the third input for native paper
graphics. The export includes sheet and viewport identity, title block values, legend notes and vector PDFs for the printable
sheets. Run `python tools/revit-crosscheck/paper_vectors.py export/sheets.json` with pdfplumber and Pillow available.
Apply it with `bimcraft-cli run model.bimc --revit-sheet-reference export/sheets-vectors.json --save with-sheets.bimc`.
Apply detail recovery first for editable legend lines. The import can also enrich a project previously imported with
`sheets.json`.

The importer converts supported plans and sections to live model viewports, and places paper-space legends as reusable
1:1 viewports. The browser lists legends independently and under the relevant sheets. Legend notes and detail group
instances remain editable at the source legend. The detail group library offers reusable copies of the symbol shapes.
Sheet frames and title graphics are native title block templates. Exact matches to source parameter values become editable
title block fields, and source logo images are kept as separate images. Rounded PDF curves are approximated with short
segments. A title drawing can contain graphical copies of paper content such as schedules. Sheets that cannot be registered
to their exported paper and symbol graphics that are absent from the source can retain the legacy reference.

Export project semantics with [project_semantics.py](../../tools/revit-crosscheck/project_semantics.py) in a Dynamo CPython 3
node in Revit. Supply the original RVT path and the output JSON path. The optional third input selects export of formulas
from editable furniture, detail component and generic annotation families and defaults to `True`. Apply the export after
importing the sheets with `bimcraft-cli run with-sheets.bimc --revit-project-semantics semantics.json --save live-sheets.bimc`.
The import checks the original RVT hash and joins objects by source ElementId.

Supported Revit sheet lists become native BIMCraft schedules with source columns, filters and sorting. Their rows are
evaluated from the current BIMCraft sheets and sheet properties. On the paper, each schedule is a viewport. From the sheet
or project browser, open its table to inspect the live rows. Unsupported schedule fields, decorated groups and split or
repeated placements are reported. Named orthographic 3D views with inactive section boxes carry over their viewing direction and
frame the BIMCraft model. Original family formula expressions are available in the source catalogue and in the Inspector
where an object's Revit type is known. Revit constraints and formula-driven geometry require a separate translation.

For a calculation with known inputs, run
`bimcraft-cli source model.bimc --formulas 1906003 '{"Annotation Offset":25,"Annotation Offset RL":-150}'`.
The command evaluates retained numeric formulas for the given Revit type using BIMCraft's family expression engine, and
returns each value or its error. Inputs are explicit numbers in BIMCraft units, such as millimetres for length or degrees
for angles. The calculation does not write parameters or drive imported geometry.

For model links, run [link_reference.py](../../tools/revit-crosscheck/link_reference.py) in a Dynamo CPython 3 node in Revit.
Supply the original host RVT path, the directory of candidate RVT files and the output JSON path. The export records the
host revision hash, cloud or local reference paths and each instance's transform in the host's internal coordinates.
Convert the selected companion RVTs into `.bimc` models. In the export, add a `targetModels` object keyed by Revit link type
ElementId. Each entry has `path` (relative to the host BIMCraft project, or absolute) and `sourceSha256` (the companion RVT
revision retained by the BIMCraft import). Run `bimcraft-cli run host.bimc --revit-link-reference links.json --save linked.bimc`.
Keep the companion files alongside the host when using relative paths.

The host and companion revisions are checked before accepting placements. Explicit bindings are required for cloud paths,
local references and renamed files alike. The report lists unbound types and their instance ElementIds. Each imported link
remains an external model reference with the Revit instance ElementId and UniqueId. The file is reused for additional placements.
Rerunning the import keeps existing placements. Top-level horizontal rotations and three-axis translations are supported.
Coincident placements of the same Revit type and file share the drawn geometry. Moving an instance separates its geometry.
The linked model displays with BIMCraft's visibility rules. Per-view Revit visibility and overrides require a separate import.

Model curves whose horizontal plane coincides with a single level are also editable lines in its plan. The exact XYZ curve
and the known source plane, style and view references are independent of this projection. An annotation in a Revit legend
keeps its curve and owner view in the source catalogue. Legacy group instances keep a verified member list there and become
editable model groups when every member can be grouped, keeping their members in place. The Revit 2013 graphics reader uses
the saved display geometry of family types with the instance transforms and the materials the graphics name. Import notes
remain available in full per source element, alongside the shorter grouped import report.

Moved from the root `CLAUDE.md`, word for word: the root keeps the rules and the map, and this file is read when the area is touched.

- Revit files: Autodesk's files are never committed. Download sample projects into folders of their own outside the repo (the
  URLs, sizes and hashes are in [docs/rvt-provenance.md](../rvt-provenance.md)), then `BIMCRAFT_RVT_SAMPLES=<folder> cargo test -p
  bimcraft-rvt` runs the real-file tests (they skip when it is unset; the variable takes several folders, parted like a PATH) and
  `bimcraft-cli info x.rvt` shows what a file holds. `bimcraft-cli run x.rvt --save /tmp/plan.png` imports one (`--cmd 'render
  {"view": "{3D}", "path": "/tmp/3d.png"}'` for the 3D view; look at both) and `--save out.ifc` writes it as IFC, which IfcOpenShell
  validates (`express_rules=True`) and builds shapes of, to compare with rvt-rs's own export. After touching the reader, compare it
  with rvt-rs built from its own clone and target directory on the same files (a measuring stick, never a dependency), pin what
  matched in `crates/rvt/src/tests/rvt_rs.rs` as numbers (never Autodesk's strings), extend the mutation sweeps (`tests::sweep` for a
  new kind of element), and add a row to the provenance document for every module and every format finding. Mutation checks of the
  reader go on a scratch copy of the workspace with its own target, as the other crates' do.

  The import (`crates/rvt/src/import.rs`) reads a Revit file into a `bimcraft_core` model and says what it left out. `build` runs one
  survey of the file (`inventory::Survey`: the records of the categories it maps, the type records, the levels), then one reader per
  kind in this order, because each reads what the one before made: levels, walls, floors and ceilings, roofs, doors and windows
  (hosted in the walls made), columns, rooms (their point found among the walls made). A reader takes the newest copy of a record
  across the file's partitions, converts feet to millimetres (`mm`, `micron`), and builds elements the way a command would; it makes
  no rule of its own. `finish` runs `Model::check` and drops, with the rule's message, whatever fails it (a wall takes its doors along)
  until the model passes, so what comes back always checks. A reader never invents: what a record does not say, or the reader cannot
  decode, becomes a line of `Imported::skipped` through `Import::left_out` or `note`, grouped by reason with the ids. Every length it
  takes is within `records::MAX_FEET` of zero, since the importer asks the model for geometry (a room's region) before the check.
  Wall sides follow the file's flip (set: the exterior is on the right, so start and end swap and an arc's sign changes); an opening's
  host is the nearest wall below its own id in its reference list, else above, and its hole is its box along an axis-parallel wall;
  a column is its box's rectangle (a turned one: its symbol's size and the placement's angle); a floor, ceiling or roof is the loops
  of its `OST_SketchLines` (the owner of a curve is the one id among its second reference list's that is a floor, a ceiling or a
  roof, first, middle or last; a curve's record reads as both a line and an arc, and the box it carries says which it is);
  a floor edited with Revit's shape tools comes in shaped by its top's vertices, which its data holds, its top at the height most
  of them have (the creases between them are BIMCraft's own, and a variable layer's level underside is not read); a sketch that
  does not close is tried again without the lines that cannot bound it (another sketch's, past the element's box, and a line
  drawn twice); a shaft opening (`OST_ShaftOpening`) is a shaft of the outline its graphics draw, which draw it as a solid, a prism
  standing upright from its bottom to its top (`floors::outline_of`: its bottom's outline, on the level at or below it, as tall
  as the prism), or else of its box's rectangle, saying so: it cuts the floors, ceilings and roofs it passes through in plans,
  sections and 3D, and an edited floor keeps the cut (across the twelve 2025 samples, 13 of 14 come in with their outline, one of
  the Japanese structural sample's as its box); a roof by footprint comes in level (one that rises is a stand-in, its slopes unread), one by extrusion only where its box
  confirms it, and a wall that names a flat roof or one by extrusion has its top cut by it. A room tries the
  middle of its box and then a grid of points over it, and making the arrangement of a level's walls is what costs (`geom::faces`
  splits and matches every segment), so the faces of a level are made once and every point of every room of that level is asked of
  them (`geom::region_in`): the Snowdon sample's import went from 133 s to 2.4 s in a release build when the rooms stopped remaking
  their level's plan for each point. The notes are part of the product: a change that leaves something out says so.

  A workshared (central) file up to 2023 differs in two ways the survey allows for. A record's header tag is followed by a counted
  list of 14-byte items, empty in a file that is not workshared, so `records::id_before` finds a record's id back from its category
  (14 bytes, and 14 more for each item) instead of at a fixed distance from the marker; and the element table's two id columns differ in
  many records, an element's record carrying either, so `elem_table::parse` lists both. A real 128 MB central model inflates its one
  partition to 664 MiB, which is why `Limits::max_inflated` is 2 GiB. Such a file imports what the importer has a reader for (its
  levels, walls, floors, pipes, ducts and cable trays as runs, and its fittings, fixtures, equipment and terminals as boxes of a family of their category, `generic.rs`). A category the name table has no name for (`inventory::category_name`) is not
  guessed at: its placed elements come in as boxes too, of a family named by the category's id (`Category -2008123`), and the note
  says its category has no name here; one whose box is the box of an element of a named category is that element's companion (every
  pipe, fitting and duct has one in such a file), so it is left out and listed. The categories that have a name and no reader (rebar, areas, assemblies, wall reveals) are listed in the notes with how many there are.

  The categories the name table knows that had no reader come in from the survey's own records, their category and box, with no
  new finding in an element's data (`framing.rs`, `generic.rs`'s `KINDS`). A structural framing member is a beam along the line its
  graphics draw where they read (`framing::line_of`): a member is a straight solid of one section, so the faces along it are square
  to its line, which is the direction their areas weigh least in, found once from all its faces and again from those nearly along
  that, which its ends (cut plumb, level, mitred or rounded) no longer pull. It is a member where its faces along that line are 90 %
  of all it draws, or half of it with the rest at its ends (within twice its section's greater side) or within its section's
  outline (a web's openings, bolts' holes); a solid that tapers or turns is none. The beam runs through the middle of its top from end
  to end, at any angle in plan and sloped (`end_offset`), on the level at or below its lower end, its section what its faces along it
  take in. A member's record box holds its location line as well as its solids, which its joins cut back, so its graphics are taken
  as the member's where its record's box lies between the box round its solids and the box round all they draw
  (`generic::member_drawn`). Any other member is a beam along its box's longer side, through the middle of the box across it, its top
  the box's top on the level at or below it, its section the box across it; one whose box runs across the axes in plan (wider than a
  third of its length) or stands (as deep as it is long) is left out, since its box would make a beam of another width and
  direction. A face is along the line within a third of a degree (a small round run's two end circles are drawn each on its own,
  a little turned, so its sides twist), and a short run is one where all else it draws is its two caps, flat or a shallow cone,
  at its ends. A round run shorter than it is wide (a pipe's or a duct's stub between two fittings, whose caps outweigh its sides,
  so the way its faces weigh least lies across it) runs the way its flat caps face (the way most of its area faces; where it is
  about as long as it is wide its faces weigh about the same every way, and uneven sides pull the ways they weigh in off its line),
  where its sides are round about that and all else it draws is those caps (`framing::stub`); its sides are then all but its caps, since its two end circles, turned a little
  from each other, lean them well off its line over so short a length. A square stub as short has no line: its shape does not say
  which way it runs. Across the twelve 2025 samples, 2,206 of the 2,358 members come in along their graphics' line (939 of
  Snowdon's structural sample's 942, 1,003 of the Japanese structural sample's 1,079, 264 of Golden Nugget's architecture's 336), 70
  along their box, and 82 are left out: most where their graphics do not read or are not the box they give, and one that stands, which
  a beam may not. A pipe, a duct or a cable tray whose data holds no line (every one in the 2025 samples: the findings on their
  data are 2018's) runs along the middle of what its graphics draw (`framing::centre_line`, the same reading): a pipe of the
  outside diameter of the cylinder it draws (one that draws none is left out), a duct round where it draws a cylinder and else as
  wide and as deep as it draws, a cable tray as wide and as deep. Across the samples, 6,580 of the 6,593 pipes and all 2,303 ducts
  and 59 cable trays come in so; the 13 pipes left out draw no cylinder. Pipe and duct accessories (valves, dampers: `OST_PipeAccessory`, `OST_DuctAccessory`) come in as
  components of a family of their category, as fittings do. Each duct, pipe, flexible run, fitting and accessory is drawn in its
  system's colour (`systems.rs`): the systems its own object names (its analytical cell, its connectors) give their type, and the
  type its material or, where it names none (no sample's does), the colour its graphic overrides give lines, Revit's colour for the
  system: a material named for the type in that colour (Supply Air blue, Return Air magenta, Exhaust Air green, Domestic Hot Water
  red in Snowdon's samples; Golden Nugget's services and the Japanese services sample have schemes of their own). A run's shape
  takes it, and a fitting's or an accessory's forms that have no material of their own, through its family's `System Material`
  parameter, set on each component; a run takes its system's name. One that joins systems of two types takes neither's colour,
  and one whose type gives none (Hydronic Supply) keeps its family's; each says so. Across the samples 17,047 of the elements that
  come in are drawn so: all of Snowdon's HVAC (2,081) and of Golden Nugget's services (5,091), 6,156 of Snowdon's Plumbing and
  3,719 of the Japanese services'; 24 are in systems whose type gives no colour and 9 name no system. A space (`OST_MEPSpaces`) is left out and listed: it is the air of the
  room it is in, which Revit draws in no 3D view, and as its box or the solid its graphics draw (floor to floor) it would hide the
  pipes, ducts and fittings that run through it, as all 410 of the samples' spaces hid their models' services. Structural foundations are isolated footings of their
  box (a wall foundation or a mat too). Stairs' runs, landings and supports, ramps, railings, curtain panels and mullions, wall sweeps, slab
  edges, conduits, furniture systems (of the furniture category), site pads, masses, trusses, beam systems, stiffeners and
  connections come in as boxes of a family of their category, as fittings do, each saying so. Terrain, class Toposolid or
  SiteSurface, is left out because its box is a solid block over the site. The group reader handles ElementGroup after its members. Each component is of the Revit type its reference list names, as a door's
  is (`openings::symbol_of`; `Imported` where none is named), in a family of the Revit family's name (`openings::family_of`, the
  second list; else the family the type's other instances name; else the category's family). From 2025 a type has no record of its
  own, only a name entry, which is why both lists are read, from 2025 only (the provenance row says what was measured). Where the type's box, in the
  family's own axes, placed by the instance's placement (`placement.rs`, read from at most 4 KiB of its data, never copied:
  `Wants::placements`) gives the record's box to a millimetre, it comes in as that box, turned as placed, its middle set off from
  the family's origin by `Offset X` and `Offset Y`. The type's box is its symbol's (before 2025), else the instance's own record box
  taken back through a placement whose axes lie along the project's (exact), else the box its type's such instances agree on; a
  placement upside down (a light hung from a ceiling) or on its side (one on a wall) is re-expressed upright where one of its axes
  stands upright. Otherwise (no placement, one on a slope, no type, or a box that disagrees) it comes in as the record's box,
  unturned, and the note says which. A component comes in with **its shape** where the file holds it: its own graphics
  (`graphics.rs`, a tree read breadth first by the fields the file's own schema gives, found by its id) name the symbol it
  draws and the transform it is drawn by, and that symbol's solids (`shapes.rs`: faces on planes, cylinders and surfaces of
  revolution, and meshes) read whole, meet along every edge and, with the points and lines drawn beside them, fill the box the
  graphics give round them; the symbol's whole box, placed, must be the record's box to a millimetre. Its family then shows that shape for its type, a mesh form only that type shows (the
  type parameter `Shape`, 0 for the box), and each symbol a Revit type's instances draw is a type of its own (`Desk`, `Desk (2)`
  for one Revit made for an instance's own parameters; those that come in as boxes beside them a type of their own too), placed at
  the transform's origin and turned by it: in plan where its z is up, else tilted (`Component::tilt`, its family's x and z), and
  mirrored (`Component::mirrored`) where the transform's axes are a mirror's. An element whose graphics draw solids of their own
  where it stands (a stair's run, landing or support, a wall sweep, a slab edge) or several symbols (a railing's rails, a mullion)
  comes in with **a shape of its own**: those solids and each symbol placed by its transform, checked the same way, as a type of
  its own (elements drawn alike share one), and the note says "where it stands". So does one that places a single symbol whose
  box, placed, is not its record's, where all it draws is (a stair's run: its steps, and its walk line above them); a symbol placed
  that draws no solid adds nothing. A shape comes in **in its materials**: each face
  names the material it is drawn in (a mesh its own), and the family holds a mesh for each material its type's shape uses, one that
  names none in the family's own; and each material comes in with **its look**, its shading colour and transparency, read from its
  object by the schema's fields (`data::Look`, given to the model's material of its name once the import has made them), so walls'
  and floors' layers show their colours too. A symbol whose family **nests** others draws them in, each nested symbol's shape
  placed by its transform (`shapes::nest`, up to `MAX_NESTING` deep; one nesting itself, or one not read, leaves it a box), and a
  profile turned may be an ellipse. A shape that would take its family past the triangles one family may build
  (`family::MAX_BUILT`) or past `MAX_FORMS` goes in a family of the same name numbered on (`Railings (2)`, a name no other family
  has; `generic::room`, up to `MAX_OVERFLOW` of them), and a type keeps a box only where none has room. The graphics are found in the second pass and the
  symbols drawn read after it, each partition that holds one inflated again, and the symbols those nest in a round for each depth
  (`Gathered::drawn`, a `shapes::Drawing` for each element, and `Gathered::shapes`); the provenance rows say what was measured, and
  what is not read (solids standing outside both boxes Revit gives round a symbol, which its view conditions would explain, which
  come in as boxes saying why; solids outside the box round its solids alone are read where they fill the box round all it
  draws, `shapes::fills_either`; a component whose family would pass the types a family may hold is left out). Faces lie on
  planes, cylinders, cones, surfaces of revolution, ruled surfaces and bicubic Hermite surfaces, and profiles are lines, arcs,
  ellipses and cubic Hermite splines (`shapes.rs`). An edge's points are only a sampling of it: a face that is not cut into
  triangles as they give it (a thin rim between two arcs, whose chords cross) is cut again with its edges following the curves its
  curved neighbours put them on (`shapes::along`), and edges that meet only in space (at a pole) are joined there
  (`shapes::chain`). Snowdon 2025's architectural model brings in
  5,654 components, 4,614 with their type's shape and 795 with a shape of their own (every stair run among them), in 137 families
  (one of them the railings' numbered on) of 1,424 types.
  A box is a fair stand-in only for some (`generic::Shape`): a path's (a railing, a mullion, a sweep, a slab edge, a conduit),
  where its graphics draw no shape that reads, only where it runs along an axis, so one that turns a corner or runs across the
  axes, whose box is a block where there is none, is left out with that, as is one whose shape reads where no family of its name has
  room left for it (the note says which); and a whole (a stair,
  a truss, a beam system) is left out where its box holds a box of its parts' categories, which come in on their own. Conduits come
  in as boxes and not as runs: the finding that a duct's or a cable tray's data holds its line (below) was made on those two
  categories, and no conduit was looked at. A curtain wall (a wall of a type with no layers that a panel, a mullion or a grid line
  names as its host) comes in as a BIMCraft curtain wall of a pattern of neither panels nor mullions, 0 mm thick and set out by its
  exterior face, which draws nothing of its own: its panels and mullions come in as components with their shapes, so its facade is
  Revit's. A curved one, which a BIMCraft curtain wall cannot be, is left out, and a wall of a type with no layers that nothing
  names comes in as the plane of its box. A door or a window set in a wall comes in with **its shape** where its
  graphics draw one that reads (`generic::drawn_where_it_stands`, the components' reading): a family of the door or window
  category of its Revit family's name, its types Revit's (each shape and size a type, numbered on), each with `Width` and
  `Height` (the hole in the wall, from its box) and the shape in the opening's own axes as a mesh (`openings::OpeningFamilies`);
  one whose graphics draw nothing (a schematic opening cut) or do not read keeps a type of the project's own, the size of its
  box, and the note says why. The hole is the rectangle of its box: an arched one's arch is not read. A door or a window whose nearest wall is a curtain wall (a door panel of the grid) is set
  in no other wall: a BIMCraft curtain wall holds one only in a wall in its cell, so it comes in as a component of a generic family
  of its Revit family's name, with its shape (`openings::in_curtain`, `Import::in_curtain`, `generic::Scope::Only`). A curtain grid
  line (class `CurtainGridLine`) is left out, its box being no body. A wall, a floor, a roof, a ceiling, a column, a beam, a pipe, a duct or a cable tray made (all but a curtain wall) is **drawn in 3D as
  its own graphics draw it** (`imported.rs`, once the walls, floors, roofs, openings, columns and framing are made):
  `generic::drawn_where_it_stands`, the components' reading and checks, gives its triangles in the project's axes, kept as the
  element's `imported` shape by material (Revit's corners as its joins cut them, a wall's lean and edited outline and the holes of
  its doors and windows, a roof's and a floor's slopes where they come in level, a column's section where it comes in as the
  rectangle of its box, a beam's section and the ends its joins cut). It stays a BIMCraft element, which plans, schedules and IFC read; the shape is drawn only while the
  element is as it came in (`finish` gives it the key of the model as checked), and its own geometry once it is edited. One whose
  graphics do not read, or are not the box they give round their solids, keeps its own geometry, with a note why; one the file
  holds no graphics of, with none; a floor or a ceiling whose sketch came in as one element for each loop keeps them, each drawn
  from its own geometry. Across the twelve 2025 samples, so drawn: 2,648 of 2,882 walls, 966 of 1,030 floors, 151 of 156
  ceilings, 43 of 46 roofs, 124 of 137 columns, 386 of 435 structural columns, 2,261 of 2,275 beams, and every pipe, duct and
  cable tray read from its graphics.

  Phases (`phases.rs`, 2024 and later): the project's phases come in, in their order and with their names, as the model's
  phases, from the phases' name entries and the ordered list of their ids. An element's first reference list holds the id of
  the phase it was created in and, if it is demolished, of the phase it is demolished in; the earlier in the order is the one it
  was created in. Each element made from the file then holds `Phase Created` where it is not the first phase and
  `Phase Demolished` where it is demolished; a door or a window always holds its `Phase Created`, so it never only follows
  its wall. A file whose order is not found, or whose phases share a name, keeps every element in the first phase, as before.

  Infills: where a door or a window is newer than its wall, Revit fills its hole for the earlier phases with a wall of its own,
  whose location line is the host's whole line and whose box is the hole. Its first reference list names the host wall and the
  opening before its own id (`walls::infill`), so it comes in as the stretch of the host's line its box covers
  (`openings::along`), demolished in the opening's phase where the file's phases are read; on a curved host it keeps the whole line.

  Flipped doors: Revit draws a flipped door's symbol mirrored by a transform that keeps a turn, and two flags in the door's data
  (`placement::mirrored`) say whether it is mirrored. With them, the placement's axes against the wall's give the door's
  `flip_hand` and `flip_facing` (`openings::flips`), and the shape its family keeps is the symbol's unflipped, so doors flipped
  differently share one type. A door that comes in as an opening of its box, and a window, keep no flip.

  Every note of an element left out reads `N kinds left out, why (ids …)` (`Import::left_out`; an element the model's rules drop
  after it was made goes through `Import::dropped`), because the desktop adds those numbers up for its status line
  (`revit::count_left_out`); a note about something that came in reads `N kinds: why (ids …)`. A roof by extrusion (class `Roof`) is its
  sketch lines' chain as the profile of its top, with its type's thickness square to each slope, cut plumb, and it comes in only where
  the box that makes is the record's box to a millimetre (`roofs::extruded`): rvt-rs does not read it, so the provenance row says it is
  read from the sample's bytes. The desktop (`crates/ui-egui/src/revit.rs`) never depends on this crate: the window has a hook,
  `BimApp::revit: Option<Importer>`, which `apps/bimcraft`'s `main` fills when built with the `rvt` feature, so a test never reads a real
  file and a build without it has no `.rvt` option (`open_extensions`) and says why when given one. `open_revit` reads the file on a thread
  of its own behind `catch_unwind`; `poll_revit` takes the answer each frame (a refusal, a panic or a lost thread is a status message),
  `importing_box` holds the window still (keys stand down, `os_requests` queues the files that come meanwhile, the last wins, and Quit is
  still heard) and `install_revit` makes it a new unsaved project (`Session::reset(model, None)`, `reopened`; never in File > Open Recent)
  with a `Report` that File > Revit import report shows until another project replaces it (`reopened` drops it); its Copy Report button
  puts `Report::text`, the whole report in plain text with every note and its ids, on the clipboard, since the window's labels select
  one at a time (issue 45). A file named on the
  command line is `BimApp::open_later`: the window comes up first. Tests give the window a closure for a reader and block it at a gate
  (`tests/revit.rs`, with `step`, never `run`).
