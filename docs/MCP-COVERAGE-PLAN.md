# MCP coverage plan

Plan for exposing Kinetic PDF's features to MCP clients with few calls and small
payloads. Written 8 December 2026 from a source survey of the `mcp-support`
branch and from a real takeoff session (five pavement types on one sheet).
Status lines are updated as work lands; verify against source before relying on them.

## 1. What the takeoff session cost

Marking up ~130 areas on one sheet took roughly 300 tool calls and several
workarounds outside Kinetic. Each one is a gap:

| Friction | Cause | Fix (section) |
| --- | --- | --- |
| Outlines were extracted with `pdftocairo` and clipped with an external geometry library | No way to read a page's vector fills | Vectors (3.2) |
| Two calls per shape, one target round trip each; one batch broke on `stale_document` | Preview and commit handle one shape | Bulk placement (3.1) |
| Areas were computed in a script, not read back | `list_annotations` returns only id, kind, comment, bounds | Markup details (3.1) |
| Nine undos to replace three bad shapes | No delete or edit | Markup edits (3.1) |
| Self-crossing outlines were accepted, then flagged on screen | Preview did not run the area validity check | Done: preview now rejects them |
| Results were checked with a window screenshot | `render_page` omits unsaved markups | Verification render (3.2) |

## 2. Coverage today

Sources: `control::Command`, app `Action::catalog()`, `session::Command`,
`arrange::Arrangement`, and the feature modules in `src/app/`.

| Area | Exposed now | Missing |
| --- | --- | --- |
| Reading | Text (paged, positioned), search with quads, render, region inspect | Vector fills and strokes; render including unsaved markups |
| Markups and measurements | List (id, kind, comment, bounds); place one via preview and commit; highlights in bulk; edit note | Geometry, quantities, layer, style and preset per markup; bulk place; edit, restyle, move, reshape, delete; cutouts; add to a count; select and reveal |
| Quantities | None | Totals by preset, layer, page; CSV export to a path |
| Scale | Read, verify, set, set unverified | Nothing known |
| Layers | List, create, rename, select | Show/hide, lock, colour, delete, reorder, move markups between layers |
| Sheets | List, label, insert blank | Rotate, reorder, duplicate, delete, append from another PDF, sheet undo |
| Pins | Place; findings notes | List, rename, move, remove |
| Presets | List, schema, save, configure, select | Delete, rename, regroup |
| Files | Open, save, save as | New PDF, export, compare, recent files |
| View | Zoom, pan, centre, zoom to region, go to page, panels, palette | Side-by-side and shrink-wide modes; reveal a markup |
| Preferences | None | Units and precision, author name |
| History | Undo and redo, one step | Undo several steps with a check; depth in state |
| Clip, copy, erase | None | Copy a region as an image; copy and paste markups; erase content |
| Print, signatures, quit | None | Deliberately not planned (section 5) |

## 3. Design

Principles, from `Desktop/MCP/MCP-BEST-PRACTICES.md` and the session above:

- **One call per task.** Bulk operations take lists and apply as one undo step.
- **Geometry stays in Kinetic.** The assistant names shapes (vector fill ids,
  markup ids, text quotes); Kinetic resolves them to points. Coordinates are a
  fallback, not the main path.
- **Reads return what the next write needs:** ids, the document target, and
  measured values.
- **Validate before applying.** Every bulk write accepts `validate_only` and
  reports per-item errors without changing the document.
- **Separate read tools from write tools** so hosts can approve them differently.
- **No private capability.** Every operation runs through the same Session and
  Arrangement commands, guards and undo history as the UI.

### 3.1 Markups (`kinetic_read_markups`, `kinetic_markups`)

- **Read:** filter by page, region, layer, kind, preset or label text. Each item
  carries geometry extents, quantities (length, area, perimeter, volume, count,
  angle), layer, preset name, item code, author and validity. Optional vertices.
  Optional totals grouped by preset, layer or page. Paged.
- **Place many:** a list of `{tool or preset, page, anchor, label}`; atomic, one
  undo step; `validate_only`. Area outlines are checked for self-crossing.
- **Edit many:** label, style, layer, depth, slope, preset, by id.
- **Geometry:** replace points, move by an offset, add or remove a cutout, add
  marks to a count.
- **Delete many** by id, with the count confirmed in the reply.
- **Select and reveal** for the user.
- **Quantities:** the Quantities table as rows, and CSV written to a path.

### 3.2 Vectors and verification render (`kinetic_read_vectors`)

- **Read fills and strokes** on a page or region: id, fill and stroke colour,
  opacity, bounds, area in points² (and m² when scaled), drawing order. Grouped
  by colour so "the pink fill" is one lookup. Paged; vertices only on request.
- **Outlines:** for chosen ids, return simple (non-crossing) rings, with options
  to subtract shapes drawn on top and to drop legend swatches by region.
- **Trace to markups (wave 2):** `kinetic_markups` place accepts
  `{"space":"vector_shapes","ids":[…],"subtract":[…]}` so points never pass
  through the model.
- **Render with markups:** `render_page` gains an option to include unsaved
  markups and measurements, so an assistant can check its own work.

### 3.3 Structure (`kinetic_layers`, `kinetic_sheets`, `kinetic_pins`) — wave 2

Thin adapters over `SetLayers`, `Arrangement` and `SetPins`/`MovePin`, with the
same guards as the UI. Deleting sheets or layers needs `confirm: true`.

### 3.4 Files and preferences (`kinetic_files`, `kinetic_workspace`) — wave 2

New PDF, export quantities CSV, start and leave compare, recent files; units,
precision and author; preset delete, rename and regroup; layout modes.

### 3.6 Page content (`kinetic_content`) — wave 5

Clip (copy a region, with what is drawn over it, to paste as a markup), cut and
erase a region of the page's own drawing, through the same session commands as
the Area tools. Undoable; renders of a sheet with an unsaved erasure stay refused.

### 3.5 Cross-cutting

- **Sequence:** `kinetic_control` `sequence` runs up to 64 commands against one
  starting target, passing each step's new target to the next. Stops at the
  first error and reports how many steps applied. Status: scaffolded.
- **Coverage test:** a unit test lists every app action and session command and
  fails unless each is mapped to a control command or named in an "intentionally
  not exposed" table. New features then cannot silently miss MCP. Wave 3.
- **Tool surface:** task tools for common work, `kinetic_control` kept as the
  complete fallback. Read tools carry the read-only annotation.
- **Permissions:** markup placement is part of Assistant access (owner decision,
  8 December 2026). The "Experimental markup proposals" checkbox is removed; the
  access notice lists what a client can change. Assistant access itself stays a
  local, per-window opt-in that no client can toggle.
- **Naming:** the `experiment` module and command are folded into the markups
  area (preview, commit and bulk placement share one core). Neither exists on
  `main`, so there is no compatibility name to keep.
- **Single entry point for several windows:** the broker from
  `MCP-BEST-PRACTICES.md` is still planned; not part of these waves.

## 4. Work split

One checkout is shared by three agents, so each owns separate files. The
orchestrator owns the shared files and wires each area in through one seam:
`Command::<Area> { request }` → `App::control_<area>` → `mcp::<area>`.

| Wave | Owner | Scope | Files owned |
| --- | --- | --- | --- |
| 0 | Orchestrator | Seams, `sequence`, MCP helper, this plan | `src/control/mod.rs`, `src/app/control.rs`, `src/control/replay.rs`, `src/mcp/mod.rs`, `docs/AUTOMATION.md`, `tests/control_live.rs` |
| 1 | Pane `wG:p3` | Markups (3.1), absorbing `experiment` | `src/control/markups.rs`, `src/app/control/markups.rs`, `src/mcp/markups.rs`, `src/experiment/`, `src/app/control/experiment.rs`, `src/mcp/presets.rs`, `docs/automation/markups.md` |
| 1 | Pane `wG:p2` | Vectors and verification render (3.2) | `src/control/vectors.rs`, `src/app/control/vectors.rs`, `src/mcp/vectors.rs`, `src/app/control/render.rs`, additions to `src/worker.rs` and `src/protocol.rs`, `docs/automation/vectors.md` |
| 2 | Orchestrator | Trace-to-markups wiring; live test coverage | Shared files |
| 2 | Panes | Structure (3.3); files and preferences (3.4) | New files per area |
| 3–4 | Panes | Fold flat commands into areas; place from vector shapes; live test per tool; coverage manifest | Done |
| 5 | Pane `wG:p2` | Page content: clip, cut, erase (3.6) | `src/control/content.rs`, `src/app/control/content.rs`, `src/mcp/content.rs` |
| 5 | Pane `wG:p3` | Workspace: new PDF, layout, units, author, presets; older drawings; copy and paste (3.4) | `src/control/workspace.rs`, `src/app/control/workspace.rs`, `src/mcp/workspace.rs` |
| 6 | Orchestrator | Merge checklist (section 5) | Shared files |

Rules for every pane: edit only owned files; keep the crate compiling at each
step; never reset, stash or check out files; report hot-file needs to the
orchestrator instead of editing them; add unit tests beside the code.

## 5. Production bar

The branch is intended for `main`. Every workstream meets this before it is
called done:

- **Layering:** `src/control` holds plain request and reply types with no app
  state. `src/app/control` adapts them onto Session, Arrangement and worker
  requests on the UI thread. `src/mcp` only names tools, maps arguments and
  shapes replies. No document logic in `src/mcp`; no transport types below it.
- **One implementation per rule:** validation and shape construction are shared
  between the UI, preview, commit and bulk paths. A rule is never re-stated.
- **Same guards as the UI:** edits go through session commands (sheet edits
  through arrangement), keep undo, respect locked or hidden layers, signature
  protection and structural-save gates, and reject stale targets.
- **Bounded:** every list is paged and every request has size limits, stated in
  the schema description.
- **Errors say what to do next**, using the existing `ErrorCode` set.
- **Readable code:** match the surrounding style, one statement per line, named
  helpers over dense expressions, a file header per `AGENTS.md`, no dead code,
  no placeholder operations.
- **Tests:** unit tests beside the code for each operation, its guards and undo;
  the live MCP test covers one end-to-end path per tool, including save and reopen
  where data is persisted.
- **Checks that must pass:** `cargo build --workspace --all-targets`,
  `cargo test --workspace`, and
  `cargo check --bin kinetic-pdf --features store --locked`.
- **Docs:** `docs/AUTOMATION.md` describes every tool; `PRIVACY.md` and the
  access notice match what a client can do.

Merge checklist (orchestrator):

- [ ] No remaining `experiment` names; no scaffold placeholders.
- [ ] Earlier dense code in `src/app/control/` and `src/mcp/` reformatted to the bar above.
- [ ] Access notice and `PRIVACY.md` reviewed against the final tool list.
- [ ] All three checks pass on a clean checkout; history squashed into reviewable commits.
- [ ] Evaluation tasks (section 8) recorded.

## 6. Intentionally not exposed

| Feature | Reason |
| --- | --- |
| Signing and certification | A signature asserts a person's intent; `docs/SIGNATURES.md` safety gates assume a human at the dialog |
| Print | Sends data to a device outside the app; the dialog stays manual |
| Quit, and turning Assistant access on or off | The assistant must not control its own access or end the session |
| About and What's New | Presentation only |
| Compare | Left for now (owner decision, 8 December 2026) |

## 7. Owner decisions (8 December 2026)

- **Erase, cut and clip page content:** exposed, with no separate confirmation.
  They stay undoable and unsaved until the file is saved, and the access notice
  names them.
- **About and What's New:** not exposed.
- **Compare:** left for now.
- **Markup placement:** part of Assistant access; no separate opt-in.
- **Test documents:** nothing tracked may identify a document used for testing.

## 8. Evaluation

Repeat the pavement takeoff on the sample drawing and record calls and bytes:

- [ ] Measure every fill of one legend colour with a named preset: target ≤ 3 calls.
- [ ] Report area totals by pavement type: 1 call.
- [ ] Replace three chosen markups: 1 call, one undo step.
- [ ] Confirm the result from a render that includes unsaved markups: 1 call.
- [ ] Repeat on a rotated sheet and a cropped sheet.
