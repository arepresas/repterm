//! System monospace font discovery and egui font registration.

use egui::{Context, FontData, FontDefinitions, FontFamily};
use fontdb::{Database, Family, Query};
use std::collections::BTreeSet;
use std::sync::Arc;

const SELECTED_FONT: &str = "repterm-selected-font";

pub struct FontCatalog {
    db: Database,
    families: Vec<String>,
}

impl FontCatalog {
    pub fn load() -> Self {
        let mut db = Database::new();
        db.load_system_fonts();
        let mut names = BTreeSet::new();
        for face in db.faces() {
            if face.monospaced {
                for (name, _) in &face.families {
                    if !name.trim().is_empty() {
                        names.insert(name.clone());
                    }
                }
            }
        }
        Self {
            db,
            families: names.into_iter().collect(),
        }
    }

    pub fn families(&self) -> &[String] {
        &self.families
    }

    /// Installs `family` as the first monospace font. An empty name keeps the
    /// bundled egui monospace font. Unknown names also fall back to it.
    pub fn apply(&self, ctx: &Context, family: &str) {
        let mut fonts = FontDefinitions::default();
        if !family.trim().is_empty() {
            if let Some((data, index)) = self.font_data(family) {
                let mut font = FontData::from_owned(data);
                font.index = index;
                fonts
                    .font_data
                    .insert(SELECTED_FONT.to_owned(), Arc::new(font));
                fonts
                    .families
                    .entry(FontFamily::Monospace)
                    .or_default()
                    .insert(0, SELECTED_FONT.to_owned());
            } else {
                log::warn!("monospace font family not found: {family}");
            }
        }
        ctx.set_fonts(fonts);
    }

    fn font_data(&self, family: &str) -> Option<(Vec<u8>, u32)> {
        let query = Query {
            families: &[Family::Name(family)],
            ..Default::default()
        };
        let id = self.db.query(&query)?;
        self.db
            .with_face_data(id, |data, index| (data.to_vec(), index))
    }
}
