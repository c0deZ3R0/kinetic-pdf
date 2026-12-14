# Document automation

**Tools → Document automation…** works on the current PDF. Use an editable, standalone text box or Markdown frame for a footer such as `{{Project}} · {{page}} / {{pages}}`. Select it, add `Project` and a value, then **Bind selection & apply**. No values need to be defined for page numbering alone. Page numbers are one-based physical sheets, not custom sheet labels. Double-click to edit the original placeholders. The preview, saved appearance and `/Contents` use resolved values. Unknown names stay visible.

- **Update fields** with nothing selected to change existing bindings. **Reset values** clears the project data, not the placeholders. Definitions are carried by bound frames, so deleting the last bound frame removes them. Values are single-line, not formulas. Do not use the reset command to redact a document: incremental saves retain history.
- **Master artwork** uses one named source object per publication. Select a border, logo or footer, name it and enter other sheet numbers, e.g. `2, 4, 5`. Omit the cover. Members keep physical size and the nearer horizontal and vertical edge margins in displayed coordinates. To update all members, edit one, then **Publish** from it again. Leaving the list empty updates existing members without adding any. **Detach selected** keeps the local artwork. Publication is explicit; members remain editable, not locked live instances. Linked stories, groups and measurements are not master sources. Load target sheet geometry first.
- A template is a saved, editable PDF, not a separate file format. Open it and choose **New from this saved PDF**. This opens an untitled copy of the current saved revision. Reset project values in the copy and save under another name. Everything in the source file is copied, including revision history. Start from a clean template, not a confidential project.

## MCP

Use the current document target and the normal operation/permission guards. All writes support `validate_only: true`. Frame and master edits use one markup history step each. No operation saves a PDF.

| Tool | Operation | Inputs / result |
| --- | --- | --- |
| `kinetic_read_markups` | `document_automation` | Returns `values`, `bound` IDs and `masters` by name. Get geometry and source using `list`. |
| `kinetic_markups` | `set_fields` | Optional `ids` to bind, `values: {"Project":"Rail"}`, optional `reset` before the patch. |
| `kinetic_markups` | `apply_master` | Source `id`, `name` and optional `sheets: [2,4,5]`. To detach send `id` and `detach: true`. |
| `kinetic_workspace` | `new_from_template` | Current saved document only. Poll the returned open operation and acquire the new target before editing. |
