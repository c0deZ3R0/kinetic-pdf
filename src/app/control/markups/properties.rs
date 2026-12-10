//! Live, opt-in property inspection and selective copying through normal batch edits.
//! PATH: src/app/control/markups/properties.rs
//! CONSUMED BY: markups area properties / copy_properties, not the preset library.
use super::*;
use crate::app::tools::ToolSettings;
use contract::{Edit, LiveProperties};
use markup_model::MarkupKind as Kind;
use serde_json::{json, Value};

fn put(out: &mut Value, path: &str, value: Value) {
    let mut slot = out;
    for key in path.split('.') { slot = &mut slot[key]; }
    *slot = value;
}

impl App {
    fn live_properties(&self, row: RowId, fields: &[String]) -> Result<LiveProperties, Error> {
        let session = &self.control_document()?.session;
        let mut props = LiveProperties { id: row_name(row), values: json!({}), supported_fields: vec![], mixed_fields: vec![], writable: true };
        let mut add = |field: &str, value: Value| {
            props.supported_fields.push(field.to_owned());
            if fields.is_empty() || fields.iter().any(|f| f == field) { put(&mut props.values, field, value); }
        };
        let style = match row {
            RowId::Note(uid) => {
                let entry = session.highlight(uid).unwrap();
                add("settings.style.stroke", json!(entry.hl.color));
                props.writable = entry.is_new();
                None
            }
            RowId::Drawing(uid) => {
                let m = &session.markup(uid).unwrap().markup;
                props.writable = m.key.is_none();
                Some((ToolSettings::of_drawing(m).style, m.kind.fills(), false))
            }
            RowId::Measure(id) => {
                let m = session.measures().get(id).unwrap();
                props.writable = session.layers().is_editable(m);
                if matches!(m.kind, Kind::Area | Kind::Volume) { add("depth_m", json!(m.extras.depth_m.unwrap_or(0.))); }
                if matches!(m.kind, Kind::Length | Kind::Polylength | Kind::Area | Kind::Volume | Kind::Perimeter) {
                    add("slope_degrees", json!(m.extras.slope.map_or(0., |s| s.degrees())));
                }
                if let Some(t) = &m.extras.text {
                    add("settings.text.align", json!(t.align()));
                    if !t.paragraphs.iter().all(|p| p.align == t.align()) { props.mixed_fields.push("settings.text.align".into()); }
                    add("settings.text.valign", json!(t.valign));
                    add("settings.text.padding", json!(t.padding));
                    add("settings.text.fit", json!(t.fit));
                }
                (m.kind != Kind::Clip).then(|| (m.style.clone(), matches!(m.kind, Kind::Area | Kind::Volume | Kind::Box | Kind::Ellipse | Kind::Text | Kind::Cloud), true))
            }
        };
        if let Some((s, fills, width_unit)) = style {
            add("settings.style.stroke", json!(s.stroke));
            add("settings.style.opacity", json!(s.opacity));
            add("settings.style.width", json!(s.width));
            if width_unit { add("settings.style.width_unit", json!(s.width_unit)); }
            add("settings.style.dash", json!(s.dash));
            if fills {
                add("settings.style.fill", json!(s.fill));
                add("settings.style.fill_opacity", json!(s.fill_opacity));
                add("settings.style.pattern", json!(s.pattern));
                add("settings.style.pattern_colour", json!(s.pattern_colour));
                add("settings.style.pattern_opacity", json!(s.pattern_opacity));
                add("settings.style.pattern_size", json!(s.pattern_size));
            }
        }
        if !props.mixed_fields.is_empty() {
            if let Some(text) = props.values.pointer_mut("/settings/text").and_then(Value::as_object_mut) { text.remove("align"); }
        }
        if let Some(field) = fields.iter().find(|f| !props.supported_fields.contains(f)) {
            return Err(invalid(format!("{} has no single supported value for {field}", props.id)));
        }
        Ok(props)
    }

    pub(super) fn markup_properties(&mut self, ids: Option<Vec<String>>, fields: &[String]) -> Result<Reply, Error> {
        self.control_measurements_ready()?;
        if fields.len() > 24 { return Err(invalid("At most 24 property paths per read")); }
        let rows = match ids {
            Some(ids) => { check_batch(ids.len(), 16)?; self.rows_of(&ids)? }
            None => self.picked_rows(),
        };
        if rows.len() > 16 { return Err(invalid("Read at most 16 selected items; pass explicit ids in groups")); }
        let items = rows.into_iter().map(|r| self.live_properties(r, fields)).collect::<Result<Vec<_>, _>>()?;
        if serde_json::to_vec(&items).map_err(|e| invalid(e.to_string()))?.len() > 60 * 1024 { return Err(invalid("Property result too large; request fewer ids or fields")); }
        Ok(Reply::Properties { items })
    }

    pub(super) fn copy_properties(&mut self, source: &str, ids: Vec<String>, fields: &[String], validate_only: bool) -> Result<Reply, Error> {
        self.control_measurements()?;
        check_batch(ids.len(), contract::MAX_BATCH)?;
        check_batch(fields.len(), 24)?;
        let src = self.row_of(source)?;
        let source_props = self.live_properties(src,fields)?;
        if fields.iter().any(|f| source_props.mixed_fields.contains(f)) { return Err(invalid("The source has mixed values for a requested field")); }
        let values = source_props.values;
        let mut items = Vec::with_capacity(ids.len());
        let mut seen = Vec::new();
        for id in ids {
            let row = self.row_of(&id)?;
            if row == src || seen.contains(&row) { return Err(invalid("Destinations must be distinct and exclude the source")); }
            seen.push(row);
            if !self.live_properties(row,fields)?.writable { return Err(invalid(format!("Properties are read-only on {id}"))); }
            let mut patch = values.clone(); patch["id"] = json!(id);
            items.push(serde_json::from_value::<Edit>(patch).map_err(|e| invalid(e.to_string()))?);
        }
        self.edit_markups(items, validate_only)
    }
}
