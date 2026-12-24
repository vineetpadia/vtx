use std::{collections::BTreeMap, fmt::Write};

use super::model::Scene;

pub fn show(ui: &mut egui::Ui, scene: &Scene) {
    let Some(assembly) = &scene.explosion else {
        return;
    };
    ui.menu_button("Bill of materials", |ui| {
        ui.label(format!("{} components · whole assembly", assembly.count));
        ui.separator();
        if ui.button("Save CSV…").clicked() {
            ui.close();
            if let Some(mut path) = rfd::FileDialog::new()
                .add_filter("CSV", &["csv"])
                .set_file_name("Bill of materials.csv")
                .save_file()
            {
                if path.extension().is_none() {
                    path.set_extension("csv");
                    if path.exists() {
                        rfd::MessageDialog::new()
                            .set_title("CSV file already exists")
                            .set_description(
                                "Choose the existing .csv file explicitly to replace it.",
                            )
                            .show();
                        return;
                    }
                }
                if !path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("csv"))
                {
                    rfd::MessageDialog::new()
                        .set_title("Invalid extension")
                        .set_description("Choose a filename ending in .csv.")
                        .show();
                    return;
                }
                // Let spreadsheet apps detect UTF-8 without adding a BOM to clipboard text.
                let mut text = csv(scene);
                text.insert(0, '\u{feff}');
                if let Err(err) = std::fs::write(&path, text) {
                    rfd::MessageDialog::new()
                        .set_level(rfd::MessageLevel::Error)
                        .set_title("Could not save bill of materials")
                        .set_description(format!("{}\n{err}", path.display()))
                        .show();
                }
            }
        }
        if ui.button("Copy to clipboard").clicked() {
            ui.ctx().copy_text(csv(scene));
            ui.close();
        }
    });
}

/// Count assembly components, not draw batches, material regions or visible rows.
pub fn csv(scene: &Scene) -> String {
    let ids = scene
        .explosion
        .iter()
        .flat_map(|assembly| assembly.component_ids());
    rows(ids, &scene.parts_review.labels)
}

fn rows(ids: impl Iterator<Item = usize>, labels: &BTreeMap<usize, String>) -> String {
    let mut named = BTreeMap::new();
    let mut unnamed = Vec::new();
    for id in ids {
        // Match the Parts tree: slash-separated parents are not part of the leaf label.
        let leaf = labels
            .get(&id)
            .and_then(|path| path.rsplit('/').find(|s| !s.is_empty()));
        if let Some(name) = leaf.filter(|s| !s.trim().is_empty()) {
            *named.entry(super::parts::base_name(name)).or_insert(0usize) += 1;
        } else {
            unnamed.push(id);
        }
    }

    let mut text = String::from("Component,Quantity\r\n");
    for (name, qty) in named {
        // CSV quoting alone doesn't prevent spreadsheet formula evaluation.
        let first = name.trim_start_matches(|c: char| {
            c.is_whitespace() || c.is_control() || matches!(c, '\u{feff}' | '\u{200b}')
        });
        text.push('"');
        if first.starts_with(['=', '+', '-', '@', '＝', '＋', '－', '＠'])
            || name.starts_with(['\t', '\r', '\n'])
        {
            text.push('\'');
        }
        write!(text, "{}\",{qty}\r\n", name.replace('"', "\"\"")).unwrap();
    }
    // Keep synthetic labels out of the grouping key, even if a real part is named Part N.
    for id in unnamed {
        write!(text, "\"Part {} (unnamed)\",1\r\n", id + 1).unwrap();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_leaf_labels_across_groups_and_keeps_sparse_fallbacks_separate() {
        let labels = BTreeMap::from([
            (0, "Left/Bolt".into()),
            (1, "Right/Bolt/".into()),
            (2, "Not in assembly".into()),
            (3, "Part 5".into()),
            (6, "  ".into()),
        ]);
        assert_eq!(
            rows([0, 1, 3, 4, 6].iter().copied(), &labels),
            concat!(
                "Component,Quantity\r\n",
                "\"Bolt\",2\r\n\"Part 5\",1\r\n",
                "\"Part 5 (unnamed)\",1\r\n\"Part 7 (unnamed)\",1\r\n",
            )
        );
    }

    #[test]
    fn escapes_multiline_unicode_and_guards_formulas_after_path_split() {
        let labels = BTreeMap::from([(0, "Ø6, \"long\"\r\nbolt".into())]);
        assert_eq!(
            rows(0..1, &labels),
            "Component,Quantity\r\n\"Ø6, \"\"long\"\"\r\nbolt\",1\r\n"
        );
        for name in ["=1", " +1", "\t-1", "\u{feff}@x", "\r\n=1", "＝1"] {
            let labels = BTreeMap::from([(0, format!("Group/{name}"))]);
            assert_eq!(
                rows(0..1, &labels),
                format!("Component,Quantity\r\n\"'{name}\",1\r\n")
            );
        }
    }
}
