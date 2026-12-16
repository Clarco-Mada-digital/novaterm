//! Ligatures de police (->, =>, !=, >=, ===… quand la police en contient).
//!
//! Le moteur de texte d'egui ne fait pas de mise en forme (shaping) : il dessine
//! un glyphe par caractère. On passe donc le texte à rustybuzz, on repère les
//! glyphes que la police remplace (fonctionnalités `calt` / `liga`), on masque
//! les caractères concernés et on dessine à leur place le glyphe de ligature,
//! rastérisé par ab_glyph dans une petite texture.
//!
//! Seules les suites de symboles sont examinées : un texte sans « ->, == … »
//! ne coûte rien de plus.

use std::collections::HashMap;
use std::sync::Arc;

use ab_glyph::{Font, FontRef, GlyphId, PxScale};
use egui::{Color32, ColorImage, Pos2, Rect, Shape, TextureHandle, TextureOptions, Vec2};

/// Caractères qui peuvent former une ligature dans les polices de code.
fn is_lig_char(c: char) -> bool {
    matches!(c, '!' | '#' | '$' | '%' | '&' | '*' | '+' | '-' | '.' | '/' | ':' | ';' | '<' | '=' | '>' | '?' | '@' | '\\' | '^' | '_' | '|' | '~' | '[' | ']' | '{' | '}' | '(' | ')')
}

/// Le texte contient-il au moins deux symboles consécutifs ?
pub fn has_candidates(text: &str) -> bool {
    let mut prev = false;
    for c in text.chars() {
        let cur = is_lig_char(c);
        if cur && prev {
            return true;
        }
        prev = cur;
    }
    false
}

/// Glyphe de remplacement à dessiner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LigGlyph {
    /// Index (en caractères) du caractère sur lequel le glyphe est posé.
    pub char_index: usize,
    pub glyph: u16,
    /// Décalage par rapport à ce caractère, en unités de la police.
    pub dx: f32,
    pub dy: f32,
}

/// Résultat de la mise en forme d'une ligne.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shaped {
    /// Caractères (index) à ne pas dessiner normalement.
    pub hidden: Vec<usize>,
    pub glyphs: Vec<LigGlyph>,
}

struct GlyphTex {
    tex: TextureHandle,
    /// Position du coin haut-gauche par rapport à l'origine (ligne de base), en pixels.
    offset: Vec2,
    size: Vec2,
}

/// Police chargée pour la mise en forme.
struct FaceData {
    bytes: Arc<Vec<u8>>,
    index: u32,
    /// Police préparée pour la mise en forme (lue une fois).
    shaper: harfrust::Font,
    /// Hauteur non mise à l'échelle (ab_glyph), pour convertir les unités en pixels.
    height_unscaled: f32,
}

#[derive(Default)]
pub struct Ligatures {
    faces: HashMap<String, Option<FaceData>>,
    shaped: HashMap<(String, String), Shaped>,
    glyphs: HashMap<(String, u16, u32), Option<GlyphTex>>,
}

impl Ligatures {
    /// À appeler quand une police change.
    pub fn clear(&mut self) {
        self.faces.clear();
        self.shaped.clear();
        self.glyphs.clear();
    }

    /// Enregistre la police d'une clé (« term », « editor ») si ce n'est pas fait.
    pub fn ensure_face(&mut self, key: &str, load: impl FnOnce() -> Option<(Arc<Vec<u8>>, u32)>) {
        if self.faces.contains_key(key) {
            return;
        }
        let face = load().and_then(|(bytes, index)| {
            let f = FontRef::try_from_slice_and_index(&bytes, index).ok()?;
            let height_unscaled = f.height_unscaled();
            drop(f);
            // harfrust doit aussi pouvoir lire la police.
            let shaper = shaper_font(&bytes, index)?;
            Some(FaceData { bytes, index, shaper, height_unscaled })
        });
        self.faces.insert(key.to_string(), face);
    }

    /// Mise en forme d'une ligne (sans « \n ») avec la police `key`.
    pub fn shape(&mut self, key: &str, line: &str) -> Shaped {
        if !has_candidates(line) {
            return Shaped::default();
        }
        let Some(Some(face)) = self.faces.get(key) else { return Shaped::default() };
        let cache_key = (key.to_string(), line.to_string());
        if let Some(s) = self.shaped.get(&cache_key) {
            return s.clone();
        }
        let out = shape_with(&face.shaper, line);
        if self.shaped.len() > 8192 {
            self.shaped.clear();
        }
        self.shaped.insert(cache_key, out.clone());
        out
    }

    /// Facteur unités de police → pixels pour une taille egui (en pixels).
    pub fn units_to_px(&self, key: &str, px: f32) -> f32 {
        match self.faces.get(key) {
            Some(Some(f)) if f.height_unscaled > 0.0 => px / f.height_unscaled,
            _ => 0.0,
        }
    }

    /// Forme egui qui dessine un glyphe, origine `origin` (ligne de base, en points).
    pub fn glyph_shape(&mut self, ctx: &egui::Context, key: &str, glyph: u16, size: f32, origin: Pos2, color: Color32) -> Option<Shape> {
        let ppp = ctx.pixels_per_point();
        let px = (size * ppp).round().max(1.0) as u32;
        let gk = (key.to_string(), glyph, px);
        if !self.glyphs.contains_key(&gk) {
            let tex = self.faces.get(key).and_then(|f| f.as_ref()).and_then(|f| rasterize(ctx, f, glyph, px));
            self.glyphs.insert(gk.clone(), tex);
        }
        let g = self.glyphs.get(&gk)?.as_ref()?;
        // Alignement sur les pixels : un glyphe flou à côté de glyphes nets se voit.
        let ox = (origin.x * ppp).round();
        let oy = (origin.y * ppp).round();
        let min = Pos2::new((ox + g.offset.x) / ppp, (oy + g.offset.y) / ppp);
        let rect = Rect::from_min_size(min, g.size / ppp);
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        Some(Shape::image(g.tex.id(), rect, uv, color))
    }
}

/// Police pour harfrust, sans copier les octets (partagés avec ab_glyph).
fn shaper_font(bytes: &Arc<Vec<u8>>, index: u32) -> Option<harfrust::Font> {
    let shared: Arc<dyn AsRef<[u8]> + Send + Sync> = bytes.clone();
    harfrust::Font::new(shared, index)
}

fn shape_with(font: &harfrust::Font, line: &str) -> Shaped {
    let face = harfrust::ShaperFont::new(font);
    let mut out = harfrust::Buffer::new();
    out.push_str(line);
    out.guess_segment_properties();
    if harfrust::shape(&face, &mut out, harfrust::ShapeOptions::new()).is_err() {
        return Shaped::default();
    }
    let infos = out.glyph_infos();
    let positions = out.glyph_positions();
    // Index en caractères de chaque octet de début de caractère.
    let char_of_byte: HashMap<usize, usize> = line.char_indices().enumerate().map(|(ci, (b, _))| (b, ci)).collect();
    let chars: Vec<char> = line.chars().collect();
    let n_chars = chars.len();
    let mut res = Shaped::default();
    // Glyphes regroupés par grappe (cluster = octet du premier caractère).
    let mut i = 0;
    while i < infos.len() {
        let cluster = infos[i].cluster as usize;
        let mut j = i;
        while j < infos.len() && infos[j].cluster as usize == cluster {
            j += 1;
        }
        let start = char_of_byte.get(&cluster).copied().unwrap_or(0);
        let next_cluster = infos.get(j).map(|g| g.cluster as usize);
        let end = next_cluster.and_then(|c| char_of_byte.get(&c).copied()).unwrap_or(n_chars).max(start + 1);
        // Remplacé si plusieurs caractères donnent un glyphe, plusieurs glyphes,
        // ou un glyphe différent de celui du caractère seul.
        let substituted = end - start > 1
            || j - i > 1
            || (start < n_chars && face.nominal_glyph(chars[start] as u32).map(|g| g.to_u32()) != Some(infos[i].glyph_id));
        let mut local = 0.0f32;
        for k in i..j {
            if substituted && infos[k].glyph_id != 0 {
                res.glyphs.push(LigGlyph {
                    char_index: start,
                    glyph: infos[k].glyph_id as u16,
                    dx: local + positions[k].x_offset as f32,
                    dy: -(positions[k].y_offset as f32),
                });
            }
            local += positions[k].x_advance as f32;
        }
        if substituted {
            res.hidden.extend(start..end);
        }
        i = j;
    }
    res
}

fn rasterize(ctx: &egui::Context, face: &FaceData, glyph: u16, px: u32) -> Option<GlyphTex> {
    let font = FontRef::try_from_slice_and_index(&face.bytes, face.index).ok()?;
    let g = GlyphId(glyph).with_scale_and_position(PxScale::from(px as f32), ab_glyph::point(0.0, 0.0));
    let outlined = font.outline_glyph(g)?;
    let b = outlined.px_bounds();
    let (w, h) = (b.width().ceil().max(1.0) as usize, b.height().ceil().max(1.0) as usize);
    if w > 2048 || h > 2048 {
        return None;
    }
    let mut pixels = vec![Color32::TRANSPARENT; w * h];
    outlined.draw(|x, y, c| {
        let (x, y) = (x as usize, y as usize);
        if x < w && y < h {
            let a = (c.clamp(0.0, 1.0) * 255.0).round() as u8;
            pixels[y * w + x] = Color32::from_rgba_premultiplied(a, a, a, a);
        }
    });
    let image = ColorImage { size: [w, h], pixels };
    let tex = ctx.load_texture(format!("lig-{glyph}-{px}"), image, TextureOptions::LINEAR);
    Some(GlyphTex { tex, offset: Vec2::new(b.min.x, b.min.y), size: Vec2::new(w as f32, h as f32) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates() {
        assert!(has_candidates("a -> b"));
        assert!(has_candidates("x != y"));
        assert!(!has_candidates("a - b"));
        assert!(!has_candidates("hello world"));
    }

    #[test]
    fn jetbrains_mono_ligatures() {
        let font = harfrust::Font::new(crate::fonts::BUILTIN_REGULAR, 0).unwrap();
        let s = shape_with(&font, "a -> b != c");
        // « -> » et « != » sont remplacés ; « a », « b », « c » ne le sont pas.
        assert!(s.hidden.contains(&2) && s.hidden.contains(&3), "{s:?}");
        assert!(s.hidden.contains(&7) && s.hidden.contains(&8), "{s:?}");
        assert!(!s.hidden.contains(&0) && !s.hidden.contains(&5) && !s.hidden.contains(&10));
        assert!(!s.glyphs.is_empty());
        assert_eq!(shape_with(&font, "plain text"), Shaped::default());
    }
}
