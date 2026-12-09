//! Monospace font loading, cell metrics and a cache of rasterized glyphs.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use fontdb::{Database, Family, Query, Style, Weight};
use swash::scale::{Render, ScaleContext, Source, StrikeWith, image::Content};
use swash::zeno::{Angle, Format, Transform};
use swash::{FontRef, GlyphId};

/// Families tried in this order before the generic monospace family.
const PREFERRED_MONO: &[&str] = &[
    "JetBrains Mono",
    "Cascadia Mono",
    "DejaVu Sans Mono",
    "Menlo",
    "Consolas",
    "Liberation Mono",
    "Noto Sans Mono",
];

/// Families searched first for characters the main font lacks (symbols,
/// braille spinners, emoji).
const FALLBACK_FAMILIES: &[&str] = &[
    "DejaVu Sans Mono",
    "DejaVu Sans",
    "Noto Sans Symbols 2",
    "Noto Sans Symbols",
    "Noto Sans Math",
    "Symbola",
    "Segoe UI Symbol",
    "Apple Symbols",
    "Noto Color Emoji",
    "Segoe UI Emoji",
    "Apple Color Emoji",
];

fn database() -> &'static Database {
    static DB: OnceLock<Database> = OnceLock::new();
    DB.get_or_init(|| {
        let mut db = Database::new();
        db.load_system_fonts();
        db
    })
}

/// Loads the system font database in the background so that the first
/// terminal opens without a pause.
pub fn preload() {
    std::thread::spawn(|| {
        database();
    });
}

/// Monospace families installed on the system, sorted by name.
pub fn monospace_families() -> Vec<String> {
    let mut families: Vec<String> = database()
        .faces()
        .filter(|face| face.monospaced)
        .filter_map(|face| face.families.first().map(|(name, _)| name.clone()))
        .collect();
    families.sort_by_key(|name| name.to_lowercase());
    families.dedup();
    families
}

#[derive(Clone)]
struct Face {
    data: Arc<Vec<u8>>,
    offset: u32,
    key: swash::CacheKey,
}

impl Face {
    fn load(id: fontdb::ID) -> Option<Self> {
        database().with_face_data(id, |data, index| {
            let data = Arc::new(data.to_vec());
            let font = FontRef::from_index(&data, index as usize)?;
            Some(Face {
                offset: font.offset,
                key: font.key,
                data: data.clone(),
            })
        })?
    }

    fn font(&self) -> FontRef<'_> {
        FontRef {
            data: &self.data,
            offset: self.offset,
            key: self.key,
        }
    }

    fn glyph(&self, ch: char) -> GlyphId {
        self.font().charmap().map(ch)
    }
}

/// Sizes of one cell in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CellMetrics {
    pub width: u32,
    pub height: u32,
    /// Distance from the top of the cell to the baseline.
    pub baseline: i32,
    pub underline_offset: i32,
    pub stroke: u32,
}

/// A rasterized glyph positioned relative to the cell origin on the baseline.
pub struct Glyph {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub color: bool,
    /// Alpha mask (one byte per pixel) or RGBA when `color`.
    pub data: Vec<u8>,
}

#[derive(Hash, PartialEq, Eq, Clone, Copy)]
struct GlyphKey {
    face: usize,
    glyph: GlyphId,
    bold: bool,
    italic: bool,
    /// Width of the cells the glyph may occupy, for scaling down wide emoji.
    cells: u8,
}

/// The fonts of one terminal size.
pub struct FontSet {
    size_px: f32,
    faces: Vec<Face>,
    /// Index into `faces`; bold variant of the main family, if the system has
    /// one. Without it bold text is emboldened.
    regular: usize,
    bold: Option<usize>,
    fallback_by_char: HashMap<char, Option<usize>>,
    loaded_ids: HashMap<fontdb::ID, usize>,
    glyphs: HashMap<GlyphKey, Option<Arc<Glyph>>>,
    context: ScaleContext,
    pub metrics: CellMetrics,
}

impl FontSet {
    /// `family` is the user's choice; empty means automatic.
    pub fn new(family: &str, size_px: f32) -> Self {
        let db = database();
        let mut names: Vec<&str> = Vec::new();
        if !family.trim().is_empty() {
            names.push(family.trim());
        }
        names.extend_from_slice(PREFERRED_MONO);
        let mut families: Vec<Family> = names.iter().map(|name| Family::Name(name)).collect();
        families.push(Family::Monospace);

        let query = |weight| Query {
            families: &families,
            weight,
            style: Style::Normal,
            ..Query::default()
        };
        let regular_id = db.query(&query(Weight::NORMAL));
        let mut faces = Vec::new();
        let mut loaded_ids = HashMap::new();
        if let Some(face) = regular_id.and_then(Face::load) {
            loaded_ids.insert(regular_id.expect("checked"), 0);
            faces.push(face);
        } else if let Some((id, face)) = db
            .faces()
            .find_map(|info| Some((info.id, Face::load(info.id)?)))
        {
            loaded_ids.insert(id, 0);
            faces.push(face);
        }

        // Only a bold face of the same family counts.
        let bold = db.query(&query(Weight::BOLD)).and_then(|bold_id| {
            let same_family = match (regular_id.and_then(|id| db.face(id)), db.face(bold_id)) {
                (Some(regular), Some(bold)) => {
                    regular.families.first().map(|f| &f.0) == bold.families.first().map(|f| &f.0)
                        && bold.weight.0 >= 600
                }
                _ => false,
            };
            if !same_family {
                return None;
            }
            let face = Face::load(bold_id)?;
            faces.push(face);
            loaded_ids.insert(bold_id, faces.len() - 1);
            Some(faces.len() - 1)
        });

        let metrics = faces
            .first()
            .map(|face| cell_metrics(face, size_px))
            .unwrap_or(CellMetrics {
                width: (size_px * 0.6).ceil() as u32,
                height: (size_px * 1.3).ceil() as u32,
                baseline: size_px.ceil() as i32,
                underline_offset: 2,
                stroke: 1,
            });

        Self {
            size_px,
            faces,
            regular: 0,
            bold,
            fallback_by_char: HashMap::new(),
            loaded_ids,
            glyphs: HashMap::new(),
            context: ScaleContext::new(),
            metrics,
        }
    }

    /// The rasterized glyph for a character, or `None` for blank ones.
    pub fn glyph(&mut self, ch: char, bold: bool, italic: bool, cells: u8) -> Option<Arc<Glyph>> {
        if self.faces.is_empty() {
            return None;
        }
        let (face, glyph) = self.resolve(ch, bold)?;
        let synthetic_bold = bold && Some(face) != self.bold;
        let key = GlyphKey {
            face,
            glyph,
            bold: synthetic_bold,
            italic,
            cells,
        };
        if let Some(cached) = self.glyphs.get(&key) {
            return cached.clone();
        }
        let rendered = self.rasterize(key).map(Arc::new);
        self.glyphs.insert(key, rendered.clone());
        rendered
    }

    fn resolve(&mut self, ch: char, bold: bool) -> Option<(usize, GlyphId)> {
        let main = if bold {
            self.bold.unwrap_or(self.regular)
        } else {
            self.regular
        };
        let glyph = self.faces[main].glyph(ch);
        if glyph != 0 {
            return Some((main, glyph));
        }
        if main != self.regular {
            let glyph = self.faces[self.regular].glyph(ch);
            if glyph != 0 {
                return Some((self.regular, glyph));
            }
        }
        let face = match self.fallback_by_char.get(&ch) {
            Some(found) => *found,
            None => {
                let found = self.find_fallback(ch);
                self.fallback_by_char.insert(ch, found);
                found
            }
        }?;
        Some((face, self.faces[face].glyph(ch)))
    }

    fn find_fallback(&mut self, ch: char) -> Option<usize> {
        let db = database();
        let named = FALLBACK_FAMILIES.iter().filter_map(|name| {
            db.query(&Query {
                families: &[Family::Name(name)],
                ..Query::default()
            })
        });
        let candidates: Vec<fontdb::ID> = named.chain(db.faces().map(|info| info.id)).collect();
        for id in candidates {
            if let Some(&index) = self.loaded_ids.get(&id) {
                if self.faces[index].glyph(ch) != 0 {
                    return Some(index);
                }
                continue;
            }
            let has_glyph = db
                .with_face_data(id, |data, index| {
                    FontRef::from_index(data, index as usize)
                        .is_some_and(|font| font.charmap().map(ch) != 0)
                })
                .unwrap_or(false);
            if has_glyph && let Some(face) = Face::load(id) {
                self.faces.push(face);
                let index = self.faces.len() - 1;
                self.loaded_ids.insert(id, index);
                return Some(index);
            }
        }
        None
    }

    fn rasterize(&mut self, key: GlyphKey) -> Option<Glyph> {
        let face = self.faces[key.face].clone();
        let font = face.font();
        let mut scaler = self
            .context
            .builder(font)
            .size(self.size_px)
            .hint(true)
            .build();
        let mut render = Render::new(&[
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Bitmap(StrikeWith::BestFit),
            Source::Outline,
        ]);
        render.format(Format::Alpha);
        if key.bold {
            render.embolden((self.size_px / 18.0).max(0.6));
        }
        if key.italic {
            render.transform(Some(Transform::skew(
                Angle::from_degrees(12.0),
                Angle::ZERO,
            )));
        }
        let image = render.render(&mut scaler, key.glyph)?;
        if image.placement.width == 0 || image.placement.height == 0 {
            return None;
        }
        let color = image.content == Content::Color;
        let mut glyph = Glyph {
            left: image.placement.left,
            top: image.placement.top,
            width: image.placement.width,
            height: image.placement.height,
            color,
            data: image.data,
        };
        // Color bitmaps (emoji) come in fixed strikes; fit them into the cells.
        let max_width = self.metrics.width * key.cells as u32;
        let max_height = self.metrics.height;
        if color && (glyph.width > max_width || glyph.height > max_height) {
            glyph = scale_color_glyph(&glyph, max_width, max_height, self.metrics.baseline);
        }
        Some(glyph)
    }
}

fn cell_metrics(face: &Face, size_px: f32) -> CellMetrics {
    let font = face.font();
    let metrics = font.metrics(&[]).scale(size_px);
    let glyph_metrics = font.glyph_metrics(&[]).scale(size_px);
    let zero = font.charmap().map('0');
    let advance = glyph_metrics.advance_width(zero).max(size_px * 0.5);
    let height = (metrics.ascent + metrics.descent + metrics.leading).max(size_px);
    // A little extra line spacing keeps box drawing characters connected
    // while leaving room for descenders.
    let height = (height * 1.08).round().max(1.0);
    let ascent = metrics.ascent.round();
    let padding = ((height - (metrics.ascent + metrics.descent)) / 2.0)
        .max(0.0)
        .floor();
    let stroke = (size_px / 14.0).round().max(1.0) as u32;
    CellMetrics {
        width: advance.round().max(1.0) as u32,
        height: height as u32,
        baseline: (ascent + padding) as i32,
        underline_offset: (metrics.descent / 2.0).round().max(1.0) as i32,
        stroke,
    }
}

/// Nearest-neighbour downscale of an RGBA glyph to fit the box.
fn scale_color_glyph(glyph: &Glyph, max_width: u32, max_height: u32, baseline: i32) -> Glyph {
    let scale =
        (max_width as f32 / glyph.width as f32).min(max_height as f32 / glyph.height as f32);
    let width = ((glyph.width as f32 * scale).round() as u32).max(1);
    let height = ((glyph.height as f32 * scale).round() as u32).max(1);
    let mut data = vec![0u8; (width * height * 4) as usize];
    for y in 0..height {
        let source_y = ((y as f32 / scale) as u32).min(glyph.height - 1);
        for x in 0..width {
            let source_x = ((x as f32 / scale) as u32).min(glyph.width - 1);
            let source = ((source_y * glyph.width + source_x) * 4) as usize;
            let target = ((y * width + x) * 4) as usize;
            data[target..target + 4].copy_from_slice(&glyph.data[source..source + 4]);
        }
    }
    Glyph {
        left: 0,
        top: baseline.min(height as i32),
        width,
        height,
        color: true,
        data,
    }
}
