//! Mode développeur : visionneuse d'images et lecture des fichiers Markdown.

use super::*;

/// Fichiers affichés comme des images (plutôt qu'ouverts dans l'éditeur de texte).
pub(super) fn is_image(path: &Path) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "svg" | "svgz")
}

/// Fichier Markdown : lecture mise en forme ou édition.
pub(super) fn is_markdown(path: &Path) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "md" | "markdown" | "mdown" | "mkd")
}

/// Taille maximale d'une image affichée (octets).
const MAX_IMAGE: u64 = 64 * 1024 * 1024;

/// Image ouverte dans la colonne de droite.
pub(super) struct ImageView {
    pub path: PathBuf,
    bytes: u64,
    rx: Option<Receiver<Result<crate::images::Decoded, String>>>,
    tex: Option<egui::TextureHandle>,
    size: [usize; 2],
    error: Option<String>,
    /// None : ajustée à la colonne ; sinon facteur (1.0 = taille réelle).
    zoom: Option<f32>,
    mtime: Option<std::time::SystemTime>,
    checked_at: f64,
}

impl ImageView {
    pub fn open(path: &Path) -> Self {
        let meta = std::fs::metadata(path).ok();
        let mut v = ImageView {
            path: path.to_path_buf(),
            bytes: meta.as_ref().map(|m| m.len()).unwrap_or(0),
            rx: None,
            tex: None,
            size: [0, 0],
            error: None,
            zoom: None,
            mtime: meta.and_then(|m| m.modified().ok()),
            checked_at: 0.0,
        };
        v.load();
        v
    }

    /// Décodage en arrière-plan (un gros JPEG figerait l'interface).
    fn load(&mut self) {
        if self.bytes > MAX_IMAGE {
            self.error = Some(crate::i18n::tf("Image trop grosse pour l'aperçu ({} Mo)", &[&(self.bytes / 1024 / 1024)]));
            return;
        }
        let (tx, rx) = mpsc::channel();
        let path = self.path.clone();
        std::thread::spawn(move || {
            let res = std::fs::read(&path).map_err(|e| e.to_string()).and_then(|b| crate::images::decode_bytes(&b));
            let _ = tx.send(res);
        });
        self.rx = Some(rx);
    }

    /// Recharge si le fichier a changé (une image régénérée par un agent, un build…).
    fn check_disk(&mut self, time: f64) {
        if time - self.checked_at < 1.0 || self.rx.is_some() {
            return;
        }
        self.checked_at = time;
        let meta = std::fs::metadata(&self.path).ok();
        let m = meta.as_ref().and_then(|m| m.modified().ok());
        if m.is_some() && m != self.mtime {
            self.mtime = m;
            self.bytes = meta.map(|m| m.len()).unwrap_or(0);
            self.error = None;
            self.load();
        }
    }
}

fn fmt_size(b: u64) -> String {
    match b {
        0..1024 => format!("{b} o"),
        1024..1_048_576 => format!("{:.0} Ko", b as f64 / 1024.0),
        _ => format!("{:.1} Mo", b as f64 / 1_048_576.0),
    }
}

impl NovaApp {
    pub(super) fn render_image_view(&mut self, ui: &mut egui::Ui, time: f64, cmds: &mut Vec<DevCmd>) {
        let fg = rgb(self.theme.foreground);
        let dim = fg.gamma_multiply(0.55);
        let Some(v) = self.dev.image.as_mut() else { return };
        v.check_disk(time);
        if let Some(rx) = &v.rx {
            match rx.try_recv() {
                Ok(Ok(d)) => {
                    v.size = d.image.size;
                    let opts = egui::TextureOptions::LINEAR;
                    v.tex = Some(ui.ctx().load_texture(format!("dev_image:{}", v.path.display()), (*d.image).clone(), opts));
                    v.rx = None;
                }
                Ok(Err(e)) => {
                    v.error = Some(e);
                    v.rx = None;
                }
                Err(_) => ui.ctx().request_repaint_after(Duration::from_millis(50)),
            }
        }
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        let path = v.path.clone();
        ui.horizontal(|ui| {
            if flat_button(ui, "←", fg).on_hover_text(t("Retour aux fichiers")).clicked() {
                cmds.push(DevCmd::CloseFile);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if flat_button(ui, "↗", fg).on_hover_text(t("Ouvrir avec l'application par défaut")).clicked() {
                    cmds.push(DevCmd::OpenFolder(path.clone()));
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(egui::RichText::new(display_name(&path)).strong().color(fg)).truncate()).on_hover_text(tilde(&path));
                });
            });
        });
        if let Some(e) = &v.error {
            ui.add_space(6.0);
            ui.add(egui::Label::new(egui::RichText::new(e).small().color(dim)).wrap());
            return;
        }
        let Some(tex) = v.tex.clone() else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(egui::RichText::new(t("Chargement de l'image…")).small().color(dim));
            });
            return;
        };
        let [w, h] = v.size;
        let (w, h) = (w.max(1) as f32, h.max(1) as f32);
        let avail = ui.available_size() - Vec2::new(0.0, 26.0);
        let fit = (avail.x / w).min(avail.y.max(60.0) / h).min(1.0);
        let zoom = v.zoom.unwrap_or(fit);
        // Barre : dimensions, poids, zoom.
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(format!("{} × {} · {} · {:.0} %", w as u32, h as u32, fmt_size(v.bytes), zoom * 100.0)).small().color(dim));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("+").on_hover_text(t("Agrandir (Ctrl+molette)")).clicked() {
                    v.zoom = Some((zoom * 1.25).min(16.0));
                }
                if ui.small_button("−").on_hover_text(t("Réduire (Ctrl+molette)")).clicked() {
                    v.zoom = Some((zoom / 1.25).max(0.02));
                }
                if ui.selectable_label(v.zoom == Some(1.0), "1:1").on_hover_text(t("Taille réelle")).clicked() {
                    v.zoom = Some(1.0);
                }
                if ui.selectable_label(v.zoom.is_none(), t("Ajuster")).on_hover_text(t("Ajuster à la colonne")).clicked() {
                    v.zoom = None;
                }
            });
        });
        let size = Vec2::new(w, h) * zoom;
        let out = egui::ScrollArea::both().id_salt("dev_image_scroll").auto_shrink([false, false]).show(ui, |ui| {
            // Centrée quand elle est plus petite que la colonne.
            let area = ui.available_size().max(size);
            let (rect, resp) = ui.allocate_exact_size(area, Sense::click_and_drag());
            let img = Rect::from_center_size(rect.center(), size);
            // Damier sous les zones transparentes.
            let painter = ui.painter_at(rect);
            let cell = 8.0;
            let (a, b) = (fg.gamma_multiply(0.06), fg.gamma_multiply(0.12));
            painter.rect_filled(img, 0.0, a);
            let vis = img.intersect(ui.clip_rect());
            if vis.is_positive() && (vis.width() / cell) * (vis.height() / cell) < 40_000.0 {
                let x0 = ((vis.left() - img.left()) / cell).floor() as i32;
                let y0 = ((vis.top() - img.top()) / cell).floor() as i32;
                let x1 = ((vis.right() - img.left()) / cell).ceil() as i32;
                let y1 = ((vis.bottom() - img.top()) / cell).ceil() as i32;
                for y in y0..y1 {
                    for x in x0..x1 {
                        if (x + y) % 2 == 0 {
                            let r = Rect::from_min_size(img.min + Vec2::new(x as f32 * cell, y as f32 * cell), Vec2::splat(cell)).intersect(img);
                            painter.rect_filled(r, 0.0, b);
                        }
                    }
                }
            }
            painter.image(tex.id(), img, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
            resp
        });
        let resp = out.inner;
        // Ctrl+molette (ou pincement) pour zoomer ; double-clic : ajuster / taille réelle.
        if resp.hovered() {
            let z = ui.input(|i| i.zoom_delta());
            if z != 1.0 {
                v.zoom = Some((zoom * z).clamp(0.02, 16.0));
            }
        }
        if resp.double_clicked() {
            v.zoom = if v.zoom.is_none() { Some(1.0) } else { None };
        }
    }

    /// Lecture mise en forme d'un fichier Markdown. Les liens vers d'autres fichiers
    /// du projet s'ouvrent ici ; les liens web, dans le navigateur.
    pub(super) fn render_markdown(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<DevCmd>) {
        let Some(f) = &self.dev.open_file else { return };
        let dir = f.path.parent().map(Path::to_path_buf).unwrap_or_default();
        let text = f.text.clone();
        let base = format!("file://{}/", dir.display());
        egui::ScrollArea::vertical().id_salt("dev_md_scroll").auto_shrink([false, false]).show(ui, |ui| {
            egui::Frame::NONE.inner_margin(egui::Margin::symmetric(6, 4)).show(ui, |ui| {
                egui_commonmark::CommonMarkViewer::new()
                    .default_implicit_uri_scheme(base)
                    .max_image_width(Some(ui.available_width().max(50.0) as usize))
                    .show(ui, &mut self.dev.md_cache, &text);
            });
        });
        // Liens relatifs (autre .md, fichier du projet) : ouverts dans l'éditeur.
        ui.ctx().output_mut(|o| {
            o.commands.retain(|c| {
                let egui::OutputCommand::OpenUrl(u) = c else { return true };
                let url = u.url.as_str();
                if url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:") {
                    return true;
                }
                let local = url.split('#').next().unwrap_or("");
                if !local.is_empty() && !local.contains("://") {
                    let p = dir.join(local);
                    if p.exists() {
                        cmds.push(DevCmd::ViewFile(p));
                    }
                }
                false
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert!(is_image(Path::new("a/B.PNG")) && is_image(Path::new("logo.svg")));
        assert!(!is_image(Path::new("main.rs")) && !is_image(Path::new("png")));
        assert!(is_markdown(Path::new("README.md")) && !is_markdown(Path::new("notes.txt")));
        assert_eq!(fmt_size(2048), "2 Ko");
    }
}
