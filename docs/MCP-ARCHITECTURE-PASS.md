# MCP architecture pass after 78ce16a

Goal: remove ambiguity from property copies, catch drift between the advertised and enforced contracts, and pin down clip ordering. No new user-facing stacking commands, linked legends, generic transactions, broker redesign or tool removals. Keep the feature branch local; no commits, pushes or PRs during the pass. Do not edit user PDFs, touch running windows or use their credentials. Use generated fixtures, uv for automation, and `CARGO_TARGET_DIR=target/work` for every Cargo command.

## Outcome

- **Verified — properties:** generated fixtures exercised all 17 advertised writable paths, including width-unit mismatches, mixed text alignment, atomic failure and undo/redo. Imported drawing colour is its recorded value, not a reconstruction of the appearance stream.
- **Verified — clip order:** editing a back clip’s author preserved its annotation slot and the overlap pixels before save, after incremental save and after reopen. Existing PDFs whose order already drifted are not repaired.
- **Verified — discovery:** the generated 23-tool list measured 189,022 bytes as compact JSON (67,191 for `kinetic_control`). The window selector now advertises the nonempty-ID constraint already enforced by dispatch. The combined local workspace run passed 1,000 tests (15 ignored); the separate Store feature check passed.
- **Still open:** an exhaustive audit of routing, read/write classification and target requirements for every operation; deciding whether discovery size warrants a change; hands-on verification in Claude Desktop and an installed Store package. No claim of release sign-off.

## A — Property fidelity (pane 2)

Own `src/app/control/markups/{properties,edit,older,tests}.rs`, `src/control/markups.rs`, `docs/automation/markups.md`, and new property-specific tests. Preserve operation names and compact list responses. Make property metadata the shared authority for live reads and selective copies, without creating a second implementation of ordinary edits. Distinguish readable paths, writable paths, mixed and absent values; keep existing response fields compatible. In particular, legacy width is in screen pixels. Never imply an exact width copy across incompatible units: preserve the source unit when explicitly requested and supported, otherwise reject a mismatch with a useful explanation. Do not silently expand a request to unrelated fields.

Acceptance: generated native/legacy items, null fills, fractional opacity, mixed paragraph alignment, measurement depth/slope, read-only imported items and locked destinations. For each advertised writable field, exercise read → edit → read on a supported item. Verify source/other fields unchanged, all-or-nothing across a mixed destination batch, and one undo. Report limitations instead of guessing supported properties.

## B — Clip ordering regression (pane 3)

Own a new `tests/clip_order.rs` and, only if needed, focused changes under `crates/pdf-io/` (including its tests). Start from `target/agent-briefs/clip-stacking-trace.md` and reproduce with generated overlapping coloured clips. Change only the back clip’s author. Compare overlap pixels and stable IDs before/after an unsaved render, incremental save and reopen. Verify the front clip remains the one Kinetic picks. Include an unrelated annotation to guard its position. Require evidence the regression fails at the checkpoint; don't commit an ignored or failing test as the fix. If a narrow writer fix preserves existing annotation slots/order, implement it. If fixing it requires a new z-order model, changes outside ownership or choosing new stacking semantics, stop and report the design decision. No reorder tool or new persistent format in this pass.

## C — MCP contract and discovery (orchestrator)

Own `src/mcp/`, transport contract tests and this plan. Audit each split tool’s advertised operations against runtime dispatch and target checks; distinguish read-only PDF operations from actions with UI/clipboard effects and dry runs. Measure serialized `tools/list` bytes using local generated schemas (not a user endpoint), report the largest tools and avoid a schema redesign without evidence. Add focused contract tests for confirmed drift. Do not expand broker permissions.

## Integration gate

Each track reports changed paths, checks, remaining gaps. Ask before touching another track’s files. Review the combined diff, run the full local locked workspace suite and separate Store check, then report findings by severity. No release or merge implied.
