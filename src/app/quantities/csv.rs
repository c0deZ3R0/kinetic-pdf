//! Quantities CSV export. Each markup has one detail row, including its group
//! identity and name. Only detail rows carry raw numeric quantities; expanding a
//! group on screen must never duplicate its measurements in a spreadsheet.
//!
//! PATH: src/app/quantities/csv.rs
//! CONSUMED BY: Quantities dock and assistant CSV export.

use super::*;

pub(super) const CSV_HEADINGS: &str = "Group,Name,Description,Author,Kind,Page,Measured,Length,Area,Perimeter,Depth,Volume,Count,\
Depth (m),Length (m),Area (m2),Perimeter (m),Volume (m3),Count (n),Angle (deg),Radius (m),Diameter (m),Note,Markup group ID,Markup group name";

fn cell(s: &str) -> String {
    if s.contains([',', '"', '\r', '\n']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_owned() }
}

pub(super) fn csv_line(row: &Row, heading: &str, shown: &[String; 4], depth: &str, volume: &str, membership: Option<(markup_model::MarkupGroupId, &str)>) -> String {
    let number = |v: Option<f64>| v.map_or(String::new(), |v| format!("{v:.6}"));
    let q = row.numbers().unwrap_or_default();
    let note = match &row.result {
        Ok(q) if q.uncalibrated => "no scale on this page".to_owned(),
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    };
    let mut fields = vec![cell(heading), cell(&row.name), cell(&row.label), cell(&row.author), cell(row.kind.label()), (row.page + 1).to_string(), cell(&row.text)];
    fields.extend(shown[..3].iter().map(|s| cell(s)));
    fields.extend([cell(depth), cell(volume), cell(&shown[3])]);
    fields.extend([
        number(row.depth_m), number(q.length_m), number(q.area_m2), number(q.perimeter_m), number(q.volume_m3),
        q.count.map_or(String::new(), |c| c.to_string()), number(q.angle_deg), number(q.radius_m), number(q.diameter_m), cell(&note),
    ]);
    fields.push(membership.map_or(String::new(), |(id, _)| id.to_nm()));
    fields.push(membership.map_or(String::new(), |(_, name)| cell(name)));
    fields.join(",")
}

pub(super) fn export(app: &App) -> String {
    let (units, precision) = app.quantity_units();
    // Excel on Windows otherwise often reads UTF-8 CSV as Windows-1252.
    let mut out = format!("\u{feff}{CSV_HEADINGS}");
    for (heading, rows) in app.quantity_groups(app.quantity_rows()) {
        let mut summary = Summary::default();
        for row in &rows {
            summary.add(row);
            let membership = match row.id {
                RowId::Measure(id) => app.doc.as_ref().and_then(|d| d.session.measures().get(id)).and_then(|m| Some((m.group_id?, m.group_name.as_str()))),
                _ => None,
            };
            let depth = row.depth_m.map_or(String::new(), |d| format_length(d, units.length, precision));
            let volume = volume_cell(row.numbers().and_then(|q| q.volume_m3), &units, precision);
            out.push('\n');
            out.push_str(&csv_line(row, &heading, &columns(row.numbers(), &units, precision), &depth, &volume, membership));
        }
        if GroupBy::of_column(app.quantity_sort) != GroupBy::None {
            // Logical sort headings retain their display subtotal. Never put a
            // partial sum in a column whose applicable measurements are missing.
            let measured = rows.iter().filter(|r| r.is_measured()).count();
            let mut fields = vec![cell(&heading), format!("Subtotal ({measured} measurements)")];
            fields.resize(7, String::new());
            fields.extend((6..12).map(|column| cell(&summary.cell(column, &units, precision))));
            fields.resize(CSV_HEADINGS.split(',').count(), String::new());
            out.push('\n');
            out.push_str(&fields.join(","));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use markup_model::{Geometry, Markup, Pt};

    #[test]
    fn sort_heading_uses_group_name_and_raw_columns_contain_only_detail_rows() {
        let (mut app, _) = crate::app::tests::app_with_a_document();
        let session = &mut app.doc.as_mut().unwrap().session;
        let ids = ["West", "East"].map(|name| {
            let mut m = Markup::new(0, MarkupKind::Count, Geometry::Points { pts: vec![Pt::new(10.0, 5.0), Pt::new(20.0, 5.0)] });
            m.meta.name = name.into();
            let id = m.id;
            session.apply(Command::AddMeasure(Box::new(m)));
            id
        });
        session.apply(session.group_command(&ids).unwrap());
        session.apply(session.rename_group_command(ids[0], "Outlets").unwrap());
        app.quantity_sort = Some(Sort { column: 0, descending: false });
        let csv = export(&app);
        let mut records = csv.lines().map(|line| line.split(',').collect::<Vec<_>>());
        let header = records.next().unwrap();
        let raw = header.iter().position(|s| *s == "Count (n)").unwrap();
        let shown = header.iter().position(|s| *s == "Count").unwrap();
        let rows: Vec<_> = records.collect();
        assert_eq!(rows.len(), 3, "two detail rows and the sort heading's display subtotal");
        assert!(rows.iter().all(|r| r.len() == header.len() && r[0] == "Outlets"));
        assert_eq!(rows.iter().filter_map(|r| r[raw].parse::<u64>().ok()).sum::<u64>(), 4);
        assert_eq!(rows[2][shown], "4");
        assert!(rows[2][raw].is_empty());
        assert!(rows[..2].iter().all(|r| r.last() == Some(&"Outlets")));
    }
}
