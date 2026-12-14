//! Adapter to the existing saved-tool configuration, without a second settings model.
//!
//! Lists, saves and takes up tools and presets for the workspace area, and patches
//! settings for it and for markup restyling, so both accept exactly the same fields.
//!
//! PATH: src/app/control/tools.rs
//! CONSUMED BY: src/app/control/workspace.rs, src/app/control/markups/edit.rs
use super::super::tools::{ToolKey, ToolSettings};
use super::*;

impl App {
    pub(super) fn control_tools(&self) -> api::workspace::Reply {
        let available = actions::Action::catalog()
            .into_iter()
            .filter_map(|action| {
                let key = match action {
                    actions::Action::Highlighter => ToolKey::Highlight,
                    actions::Action::Pin => ToolKey::Pin,
                    actions::Action::Text(arrow) => ToolKey::Text { arrow },
                    actions::Action::Draw(kind) => ToolKey::Draw(kind),
                    actions::Action::Measure(tool) => ToolKey::Measure(tool),
                    _ => return None,
                };
                ToolKey::from_stored(&key.stored())?;
                Some(api::workspace::Tool {
                    name: action.label(),
                    group: String::new(),
                    kind: key.stored(),
                    settings: serde_json::to_value(self.tools.settings(key)).unwrap(),
                })
            })
            .chain(std::iter::once(api::workspace::Tool {
                name: "Markdown frame".into(), group: String::new(), kind: "text.markdown".into(),
                settings: serde_json::json!({}),
            }))
            .collect();
        let saved = (0..self.tools.saved_count())
            .filter_map(|at| self.tools.saved_tool(at))
            .map(|tool| api::workspace::Tool {
                name: tool.name.clone(),
                group: tool.group.clone(),
                kind: tool.key.clone(),
                settings: serde_json::to_value(&tool.settings).unwrap(),
            })
            .collect();
        api::workspace::Reply::Tools { saved, available }
    }

    pub(super) fn control_save_preset(
        &mut self,
        name: String,
        group: String,
        kind: String,
        patch: Option<serde_json::Value>,
        replace: bool,
    ) -> std::result::Result<bool, Error> {
        checked_name(&name)?;
        if group.len() > 256 {
            return Err(invalid("Tool group is too long"));
        }
        let key = ToolKey::from_stored(&kind)
            .ok_or_else(|| invalid("Unknown or non-storable tool kind; list tools first"))?;
        let existing = (0..self.tools.saved_count()).find(|&at| {
            self.tools
                .saved_tool(at)
                .is_some_and(|t| t.name == name.trim() && t.group == group.trim())
        });
        if existing.is_some() && !replace {
            return Err(Error::new(
                ErrorCode::NeedsConfirmation,
                "A tool with that name/group exists; set replace explicitly to update it",
            ));
        }
        let initial = existing
            .and_then(|at| self.tools.saved_tool(at))
            .filter(|t| t.key == kind)
            .map_or_else(|| ToolSettings::new(key), |t| t.settings.clone());
        let settings = configured_tool(key, initial, patch)?;
        self.tools.save_tool(&name, &group, key, settings);
        Ok(key.supports_placement())
    }

    pub(super) fn control_select_tool(&mut self, kind: &str) -> std::result::Result<(), Error> {
        if kind == "text.markdown" { self.take_up_markdown(); return Ok(()); }
        let key = ToolKey::from_stored(kind).ok_or_else(|| invalid("Unknown tool kind"))?;
        match key {
            ToolKey::Pin => self.take_up_pin(),
            ToolKey::Highlight => self.take_up_highlighter(),
            ToolKey::Measure(tool) => self.set_measure_tool(Some(tool)),
            ToolKey::Draw(kind) => self.take_up_drawing(kind),
            ToolKey::Text { arrow } => self.take_up_text(arrow),
        }
        Ok(())
    }

    pub(super) fn control_select_saved(&mut self, preset: &api::markups::PresetRef) -> std::result::Result<(), Error> {
        let at = self.preset_at(preset)?;
        if self.tools.saved_tool(at).and_then(|t| t.key()).is_none() {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Saved tool kind is unsupported",
            ));
        }
        self.take_up_saved(at);
        Ok(())
    }
}

/// Patches `initial` with known settings only, then validates the result. Shared by
/// saving a preset and restyling a markup, so both accept exactly the same fields.
pub(super) fn patched_settings(
    initial: ToolSettings,
    patch: serde_json::Value,
) -> std::result::Result<ToolSettings, Error> {
    let settings = merge_checked(initial, patch)?;
    validate_settings(&settings)?;
    Ok(settings)
}

/// New tools and placements never inherit a legacy cross. Normalize before
/// partial patches and again after an explicit null, then validate the result.
/// Existing document restyles use `patched_settings` instead.
pub(super) fn configured_tool(key: ToolKey, initial: ToolSettings, patch: Option<serde_json::Value>) -> Result<ToolSettings, Error> {
    let initial = initial.for_tool(key);
    let settings = match patch {
        Some(patch) => merge_checked(initial, patch)?.for_tool(key),
        None => initial,
    };
    if settings.style.count_marker.is_some() && key != ToolKey::Measure(crate::app::scale::MeasureTool::Count) {
        return Err(invalid("Only count tools accept a count marker"));
    }
    validate_settings(&settings)?;
    Ok(settings)
}

fn merge_checked(initial: ToolSettings, patch: serde_json::Value) -> Result<ToolSettings, Error> {
    let mut value = serde_json::to_value(initial).map_err(|e| invalid(e.to_string()))?;
    merge_settings(&mut value, patch);
    let settings: ToolSettings =
        serde::Deserialize::deserialize(&value).map_err(|e| invalid(e.to_string()))?;
    // A round trip through the model exposes ignored fields, including objects
    // whose previous value was null. Validation never depends on saved values.
    let known = serde_json::to_value(&settings).map_err(|e| invalid(e.to_string()))?;
    check_fields(&value, &known, "settings")?;
    Ok(settings)
}

fn merge_settings(base: &mut serde_json::Value, patch: serde_json::Value) {
    // A new tagged symbol replaces the old variant: SVG source must not leak
    // into a built-in, while a same-kind patch may still adjust just its SVG.
    if patch.get("kind").is_some_and(|kind| base.get("kind").is_some_and(|old| old != kind)) {
        *base = patch;
        return;
    }
    if let (Some(base), Some(patch)) = (base.as_object_mut(), patch.as_object()) {
        for (key, value) in patch {
            merge_settings(
                base.entry(key).or_insert(serde_json::Value::Null),
                value.clone(),
            );
        }
    } else {
        *base = patch;
    }
}

fn check_fields(
    supplied: &serde_json::Value,
    known: &serde_json::Value,
    path: &str,
) -> std::result::Result<(), Error> {
    if let Some(fields) = supplied.as_object() {
        for (key, value) in fields {
            let path = format!("{path}.{key}");
            let field = known
                .get(key)
                .ok_or_else(|| invalid(format!("Unknown tool setting: {path}")))?;
            check_fields(value, field, &path)?;
        }
    } else if let Some(items) = supplied.as_array() {
        for (index, value) in items.iter().enumerate() {
            if let Some(field) = known.get(index) {
                check_fields(value, field, &format!("{path}[{index}]"))?;
            }
        }
    }
    Ok(())
}

fn validate_settings(s: &ToolSettings) -> std::result::Result<(), Error> {
    let style = &s.style;
    if let Some(marker) = &style.count_marker {
        marker.validate_style(style).map_err(|error| invalid(format!("Invalid count marker: {error}")))?;
    }
    let color = |rgb: [f32; 3]| {
        rgb.into_iter()
            .all(|c| c.is_finite() && (0.0..=1.0).contains(&c))
    };
    if !color(style.stroke)
        || style.fill.is_some_and(|v| !color(v))
        || style.pattern_colour.is_some_and(|v| !color(v))
        || style.label_colour.is_some_and(|v| !color(v))
        || !color(s.text.format.colour)
        || s.defaults.layer_colour.is_some_and(|v| !color(v))
    {
        return Err(invalid("Colours must be RGB values between 0 and 1"));
    }
    if style.gradient.as_ref().is_some_and(|g| !g.valid()) {
        return Err(invalid("Use 2–8 increasing gradient stops from 0 to 1 with colours, opacity and centre in 0..1"));
    }
    for opacity in [style.opacity, style.fill_opacity, style.pattern_opacity] {
        if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
            return Err(invalid("Opacity must be between 0 and 1"));
        }
    }
    if !style.width.is_finite()
        || !(0.0..=1000.0).contains(&style.width)
        || !(0.1..=1000.0).contains(&style.label_size)
        || !(0.1..=10000.0).contains(&style.pattern_size)
        || !(0.1..=1000.0).contains(&s.text.format.size)
        || !s.text.flow.valid() || !(-0.1..=1.0).contains(&s.text.format.tracking)
        || !(0.0..=1000.0).contains(&s.text.padding)
        || style.dash.len() > 32
        || style
            .dash
            .iter()
            .any(|d| !d.is_finite() || *d <= 0.0 || *d > 10000.0)
        || s.depth_m
            .is_some_and(|d| !d.is_finite() || !(0.0..=100000.0).contains(&d))
    {
        return Err(invalid("Tool dimensions are outside supported ranges"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::super::tests::app_with_a_document;
    use super::*;

    #[test]
    fn inline_svg_count_preset_is_atomic_and_does_not_select_or_place() {
        let (mut app, _) = app_with_a_document();
        app.tools = super::super::super::tools::Tools::default();
        let state = app.control_state();
        let selected_tool = app.measure_tool;
        let active_measure = app.active_measure;
        let session = &app.doc.as_ref().unwrap().session;
        let document_before = (session.measures().len(), session.is_dirty(), session.can_undo());
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><path d="M1 1 L9 9 M9 1 L1 9" fill="none" stroke="black"/></svg>"#;
        let patch = serde_json::json!({"style": {
            "count_marker": {"size_pt": 18.0, "symbol": {"kind": "svg", "svg": svg}},
            "width": 2.0, "stroke": [0.2, 0.4, 0.6], "opacity": 0.8
        }});
        app.control_save_preset("Custom count".into(), "Tests".into(), "measure.count".into(), Some(patch), false).unwrap();
        assert_eq!(app.tools.saved_count(), 1);
        let before = app.tools.saved_tool(0).unwrap().settings.clone();
        assert_eq!(before.style.count_marker.as_ref().unwrap().size_pt, 18.0);
        assert_eq!(before.style.width, 2.0);
        assert_eq!(app.control_state().document, state.document, "saving a preset does not edit the PDF");
        assert_eq!(app.measure_tool, selected_tool, "saving does not select the tool");
        assert_eq!(app.active_measure, active_measure);
        let session = &app.doc.as_ref().unwrap().session;
        assert_eq!((session.measures().len(), session.is_dirty(), session.can_undo()), document_before);
        for patch in [
            serde_json::json!({"style": {"count_marker": {"size_pt": 0.0}}}),
            serde_json::json!({"style": {"width": 0.0}}),
            serde_json::json!({"style": {"opacity": 0.0}}),
            serde_json::json!({"style": {"count_marker": null, "width": 0.0}}),
            serde_json::json!({"style": {"count_marker": {"symbol": {"svg": "<svg><script/></svg>"}}}}),
            serde_json::json!({"style": {"count_marker": {"unknown": true}}}),
        ] {
            let error = app.control_save_preset("Custom count".into(), "Tests".into(), "measure.count".into(), Some(patch), true).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidParameters);
            assert_eq!(app.tools.saved_tool(0).unwrap().settings, before, "failed validation must not replace the saved preset");
        }
        app.control_save_preset("Custom count".into(), "Tests".into(), "measure.count".into(), Some(serde_json::json!({"style": {"count_marker": {"symbol": {"kind": "circle"}}}})), true).unwrap();
        let marker = app.tools.saved_tool(0).unwrap().settings.style.count_marker.as_ref().unwrap();
        assert_eq!(marker.symbol, markup_model::count::CountSymbol::Circle);
        assert_eq!(marker.size_pt, 18.0, "changing symbol keeps size independent");
        app.control_save_preset("Custom count".into(), "Tests".into(), "measure.count".into(), Some(serde_json::json!({"style": {"count_marker": null}})), true).unwrap();
        assert_eq!(app.tools.saved_tool(0).unwrap().settings.style.count_marker, Some(markup_model::count::CountMarker::default()), "newly saved tools cannot select legacy artwork");
    }

    #[test]
    fn unknown_fields_are_rejected_even_when_optional_settings_were_null() {
        let (mut app, _) = app_with_a_document();
        app.tools = super::super::super::tools::Tools::default();
        let configure = |app: &mut App, patch, replace| {
            app.control_save_preset(
                "Slope".into(),
                "Tests".into(),
                "measure.length".into(),
                Some(patch),
                replace,
            )
        };
        let typo = serde_json::json!({"slope": {"rise": 1, "run": 2, "rnu": 3}});
        let error = configure(&mut app, typo.clone(), false).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidParameters);
        assert!(error.message.contains("settings.slope.rnu"));
        assert_eq!(app.tools.saved_count(), 0);

        configure(
            &mut app,
            serde_json::json!({"slope": {"rise": 1, "run": 2}}),
            false,
        )
        .unwrap();
        let before = app.tools.saved_tool(0).unwrap().settings.clone();
        for patch in [
            typo,
            serde_json::json!({"style": {"widht": 3}}),
            serde_json::json!({"defaults": {"layre": "Walls"}}),
            serde_json::json!({"text": {"format": {"szie": 12}}}),
            serde_json::json!({"unknown": true}),
        ] {
            assert_eq!(
                configure(&mut app, patch, true).unwrap_err().code,
                ErrorCode::InvalidParameters
            );
            assert_eq!(app.tools.saved_tool(0).unwrap().settings, before);
        }
        configure(&mut app, serde_json::json!({"slope": {"rise": 3}}), true).unwrap();
        let slope = app.tools.saved_tool(0).unwrap().settings.slope.unwrap();
        assert_eq!((slope.rise, slope.run), (3.0, 2.0));
        configure(&mut app, serde_json::json!({"slope": null}), true).unwrap();
        assert!(app.tools.saved_tool(0).unwrap().settings.slope.is_none());
    }
}
