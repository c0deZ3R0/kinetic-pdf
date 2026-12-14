//! Live property catalog for inspection and selective copying through ordinary edits.
//!
//! Paths describe stored session values, not a reconstruction of PDF appearances.
//! PATH: src/app/control/markups/properties.rs
//! CONSUMED BY: the markups area (`properties` and `copy_properties`)
use super::*;
use contract::{Edit, LiveProperties};
use markup_model::markup::{Style, WidthUnit};
use markup_model::MarkupKind as Kind;
use serde_json::{json, Value};

macro_rules! fields {
    ($($name:ident = $path:literal),+ $(,)?) => {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Field { $($name),+ }
        impl Field {
            fn parse(path: &str) -> Result<Self, Error> {
                match path {
                    $($path => Ok(Self::$name),)+
                    _ => Err(invalid(format!("Unknown live property path {path}"))),
                }
            }
            fn path(self) -> &'static str { match self { $(Self::$name => $path),+ } }
        }
    };
}
fields! {
    Depth = "depth_m", Slope = "slope_degrees",
    Align = "settings.text.align", Valign = "settings.text.valign",
    Tracking = "settings.text.format.tracking", Lines = "settings.text.flow.line_spacing",
    After = "settings.text.flow.paragraph_spacing", Indent = "settings.text.flow.indent", List = "settings.text.flow.list",
    Gradient = "settings.style.gradient",
    Padding = "settings.text.padding", Fit = "settings.text.fit",
    Stroke = "settings.style.stroke", Opacity = "settings.style.opacity",
    Width = "settings.style.width", WidthUnit = "settings.style.width_unit", Dash = "settings.style.dash",
    Fill = "settings.style.fill", FillOpacity = "settings.style.fill_opacity", Pattern = "settings.style.pattern",
    PatternColour = "settings.style.pattern_colour", PatternOpacity = "settings.style.pattern_opacity",
    PatternSize = "settings.style.pattern_size",
}

fn put(out: &mut Value, field: Field, value: Value) {
    let mut slot = out;
    for key in field.path().split('.') { slot = &mut slot[key]; }
    *slot = value;
}

/// No entry means absent. An entry with no single value is mixed; JSON null is
/// a real value (for example, deliberately no fill).
struct Property {
    field: Field,
    value: Option<Value>,
    editable: bool,
}

struct Properties {
    id: String,
    read_only: Option<String>,
    entries: Vec<Property>,
    geometry_changes: Vec<String>,
}

impl Properties {
    fn add(&mut self, field: Field, value: Value) {
        self.entries.push(Property { field, value: Some(value), editable: true });
    }

    fn add_style(&mut self, s: &Style, fills: bool, change_units: bool) {
        use Field::*;
        self.add(Stroke, json!(s.stroke));
        self.add(Opacity, json!(s.opacity));
        self.add(Width, json!(s.width));
        self.entries.push(Property { field: WidthUnit, value: Some(json!(s.width_unit)), editable: change_units });
        self.add(Dash, json!(s.dash));
        if fills {
            self.add(Fill, json!(s.fill));
            self.add(FillOpacity, json!(s.fill_opacity));
            self.add(Pattern, json!(s.pattern));
            self.add(PatternColour, json!(s.pattern_colour));
            self.add(PatternOpacity, json!(s.pattern_opacity));
            self.add(PatternSize, json!(s.pattern_size));
        }
    }

    fn get(&self, field: Field) -> Option<&Property> { self.entries.iter().find(|p| p.field == field) }

    fn read(self, fields: &[Field]) -> LiveProperties {
        let absent_fields = fields.iter().filter(|&&f| self.get(f).is_none()).map(|f| f.path().to_owned()).collect();
        let writable = self.read_only.is_none();
        let mut reply = LiveProperties { id: self.id, values: json!({}), supported_fields: vec![], writable,
            geometry_changes: self.geometry_changes, writable_fields: vec![], mixed_fields: vec![], absent_fields };
        for Property { field, value, editable } in self.entries {
            reply.supported_fields.push(field.path().into());
            if writable && editable { reply.writable_fields.push(field.path().into()); }
            if let Some(value) = value {
                if fields.is_empty() || fields.contains(&field) { put(&mut reply.values, field, value); }
            } else {
                reply.mixed_fields.push(field.path().into());
            }
        }
        reply
    }

    fn require(&self, field: Field) -> Result<&Property, Error> {
        self.get(field).ok_or_else(|| invalid(format!("{} has no live property {}", self.id, field.path())))
    }

    fn source_patch(&self, fields: &[Field]) -> Result<Value, Error> {
        let mut patch = json!({});
        for &field in fields {
            let value = self.require(field)?.value.as_ref()
                .ok_or_else(|| invalid(format!("Source {} has mixed values for {}; set a uniform value first", self.id, field.path())))?;
            put(&mut patch, field, value.clone());
        }
        Ok(patch)
    }

    fn width_unit(&self) -> Option<WidthUnit> {
        serde_json::from_value(self.get(Field::WidthUnit)?.value.clone()?).ok()
    }

    fn accept_copy(&self, source: &Self, fields: &[Field]) -> Result<(), Error> {
        if let Some(reason) = &self.read_only {
            return Err(Error::new(ErrorCode::Unavailable, format!("Properties are read-only on {}: {reason}", self.id)));
        }
        for &field in fields {
            if !self.require(field)?.editable {
                return Err(invalid(format!("{} has fixed ScreenPixels width; omit {} when units already match", self.id, field.path())));
            }
        }
        if fields.contains(&Field::Width) && !fields.contains(&Field::WidthUnit) {
            // Any item reporting a width also reports its unit. Never transfer
            // a number between page points and screen pixels implicitly.
            match (source.width_unit(), self.width_unit()) {
                (Some(from), Some(to)) if from == to => (),
                (Some(from), Some(to)) => return Err(invalid(format!(
                    "Cannot copy width from {from:?} to {to:?} on {}; include settings.style.width_unit only if the destination can change units, or omit width", self.id
                ))),
                _ => return Err(invalid("Cannot copy width without known units")),
            }
        }
        Ok(())
    }
}

fn parse_fields(fields: &[String]) -> Result<Vec<Field>, Error> {
    if fields.len() > 24 { return Err(invalid("At most 24 property paths per request")); }
    let mut parsed = Vec::with_capacity(fields.len());
    for path in fields {
        let field = Field::parse(path)?;
        if !parsed.contains(&field) { parsed.push(field); }
    }
    Ok(parsed)
}

impl App {
    fn live_properties(&self, row: RowId) -> Result<Properties, Error> {
        use Field::*;
        let session = &self.control_document()?.session;
        let mut props = Properties { id: row_name(row), read_only: None, entries: vec![], geometry_changes: vec![] };
        let file_appearance = || Some("the file draws the appearance".into());
        match row {
            RowId::Note(uid) => {
                let entry = session.highlight(uid).unwrap();
                props.add(Stroke, json!(entry.hl.color));
                if !entry.is_new() { props.read_only = file_appearance(); }
            }
            RowId::Drawing(uid) => {
                let m = &session.markup(uid).unwrap().markup;
                if m.key.is_some() {
                    // The PDF reader records a colour but does not extract width,
                    // fill, opacity or pattern from the file's appearance stream.
                    props.add(Stroke, json!(m.color));
                    props.read_only = file_appearance();
                } else {
                    props.geometry_changes = vec!["move".into(), "replace".into()];
                    props.add_style(&crate::app::tools::ToolSettings::of_drawing(m).style, m.kind.fills(), false);
                }
            }
            RowId::Measure(id) => {
                let m = session.measures().get(id).unwrap();
                if !session.layers().is_editable(m) {
                    props.read_only = Some(format!("layer {} is hidden or locked", session.layers().path(m.layer)));
                } else {
                    props.geometry_changes = super::edit::geometry_changes(m);
                }
                if super::edit::takes_depth(m.kind) { props.add(Depth, json!(m.extras.depth_m.unwrap_or(0.))); }
                if super::edit::takes_slope(m.kind) { props.add(Slope, json!(m.extras.slope.map_or(0., |s| s.degrees()))); }
                if let Some(t) = &m.extras.text {
                    if let Some(first) = t.paragraphs.first() {
                        let value = t.paragraphs.iter().all(|p| p.align == first.align).then(|| json!(first.align));
                        props.entries.push(Property { field: Align, value, editable: true });
                    }
                    props.add(Valign, json!(t.valign));
                    props.add(Padding, json!(t.padding));
                    props.add(Fit, json!(t.fit));
                    props.add(Lines, json!(t.flow.line_spacing));
                    props.add(After, json!(t.flow.paragraph_spacing));
                    props.add(Indent, json!(t.flow.indent));
                    props.add(List, json!(t.flow.list));
                    let tracking = t.format().tracking;
                    let value = t.paragraphs.iter().flat_map(|p| &p.runs).all(|r| r.format.tracking == tracking).then(|| json!(tracking));
                    props.entries.push(Property { field: Tracking, value, editable: true });
                }
                if m.kind != Kind::Clip {
                    let fills = matches!(m.kind, Kind::Area | Kind::Volume | Kind::Polygon | Kind::Box | Kind::Ellipse | Kind::Text | Kind::Cloud);
                    props.add_style(&m.style, fills, true);
                    if fills && m.kind != Kind::Text { props.add(Gradient, json!(m.style.gradient)); }
                }
            }
        }
        Ok(props)
    }

    pub(super) fn markup_properties(&mut self, ids: Option<Vec<String>>, fields: &[String], compact: bool) -> Result<Reply, Error> {
        self.control_measurements_ready()?;
        let fields = parse_fields(fields)?;
        let rows = match ids {
            Some(ids) => { check_batch(ids.len(), 16)?; self.rows_of(&ids)? }
            None => self.picked_rows(),
        };
        if rows.len() > 16 { return Err(invalid("Read at most 16 selected items; pass explicit ids in groups")); }
        let items = rows.into_iter().map(|r| self.live_properties(r).map(|p| p.read(&fields))).collect::<Result<Vec<_>, _>>()?;
        let reply = if compact {
            Reply::PropertyValues { items: items.into_iter().map(|v| contract::PropertyValues {
                id: v.id, values: v.values, mixed_fields: v.mixed_fields, absent_fields: v.absent_fields,
            }).collect() }
        } else { Reply::Properties { items } };
        if serde_json::to_vec(&reply).map_err(|e| invalid(e.to_string()))?.len() > 60 * 1024 { return Err(invalid("Property result too large; request fewer ids or fields")); }
        Ok(reply)
    }

    pub(super) fn copy_properties(&mut self, source: &str, ids: Vec<String>, fields: &[String], validate_only: bool) -> Result<Reply, Error> {
        self.control_measurements()?;
        check_batch(ids.len(), contract::MAX_BATCH)?;
        check_batch(fields.len(), 24)?;
        let fields = parse_fields(fields)?;
        let src = self.row_of(source)?;
        let source = self.live_properties(src)?;
        let patch = source.source_patch(&fields)?;
        let mut seen = Vec::with_capacity(ids.len());
        let items = ids.into_iter().map(|id| {
            let row = self.row_of(&id)?;
            if row == src || seen.contains(&row) { return Err(invalid("Destinations must be distinct and exclude the source")); }
            seen.push(row);
            self.live_properties(row)?.accept_copy(&source, &fields)?;
            let mut patch = patch.clone();
            patch["id"] = json!(id);
            serde_json::from_value::<Edit>(patch).map_err(|e| invalid(e.to_string()))
        }).collect();
        self.apply_markup_edits(items, validate_only)
    }
}
