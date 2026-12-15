//! Mode développeur : « mur d'agents », l'écran de tous les agents d'un coup d'œil.
//!
//! Chaque tuile montre les dernières lignes du terminal de l'agent, son état
//! (au travail, au repos, question) et les réponses rapides ; un clic l'ouvre.

use super::*;

#[derive(Default)]
pub(super) struct Wall {
    /// Écran de chaque panneau : (sortie vue, moment de la lecture, texte).
    cache: HashMap<u64, (std::time::Instant, std::time::Instant, String)>,
}

impl NovaApp {
    pub(super) fn dev_toggle_wall(&mut self) {
        self.dev.wall = if self.dev.wall.is_some() { None } else { Some(Wall::default()) };
    }

    pub(in crate::app) fn dev_wall_open(&self) -> bool {
        self.dev.wall.is_some()
    }

    /// Panneaux montrés : agents, puis terminaux ouverts par des agents (MCP).
    fn wall_panes(&self) -> Vec<(u64, String)> {
        let mut v: Vec<(u64, String)> = self.dev.pane_agent.iter().filter(|(id, _)| self.panes.contains_key(id)).map(|(id, b)| (*id, self.agent_name(b))).collect();
        for id in self.agent_ctl.opened.keys() {
            if self.panes.contains_key(id) && !v.iter().any(|(i, _)| i == id) {
                let title = self.tabs.iter().find(|t| t.tree.contains(*id)).and_then(|t| t.title.clone()).unwrap_or_else(|| format!("◆ {}", t("Agent")));
                v.push((*id, title));
            }
        }
        v.sort_by_key(|(id, _)| *id);
        // Même agent lancé plusieurs fois : « Codex #1 », « Codex #2 »…
        let names: Vec<String> = v.iter().map(|(_, n)| n.clone()).collect();
        let mut seen: HashMap<String, usize> = HashMap::new();
        for (_, n) in v.iter_mut() {
            if names.iter().filter(|x| *x == n).count() > 1 {
                let k = seen.entry(n.clone()).or_insert(0);
                *k += 1;
                *n = format!("{n} #{k}");
            }
        }
        v
    }

    pub(super) fn render_wall(&mut self, ctx: &egui::Context, time: f64) {
        if self.dev.wall.is_none() {
            return;
        }
        let panes = self.wall_panes();
        // Écrans relus (seulement ceux qui ont écrit depuis la dernière fois).
        if let Some(w) = self.dev.wall.as_mut() {
            w.cache.retain(|id, _| panes.iter().any(|(p, _)| p == id));
            for (id, _) in &panes {
                let Some(p) = self.panes.get(id) else { continue };
                // Relu au plus 4 fois par seconde : un agent bavard ne fait pas tourner le mur à plein.
                let stale = w.cache.get(id).is_none_or(|(at, read, _)| *at != p.last_output && read.elapsed() >= Duration::from_millis(250));
                if stale {
                    w.cache.insert(*id, (p.last_output, std::time::Instant::now(), p.screen_text()));
                }
            }
        }
        ctx.request_repaint_after(Duration::from_millis(400));
        let fg = rgb(self.theme.foreground);
        let dim = fg.gamma_multiply(0.55);
        let accent = rgb(self.theme.cursor);
        let ask = rgb(self.theme.ansi[3]);
        let bg = rgb(self.theme.background);
        let mut cmds = Vec::new();
        let mut open = true;
        let screen = ctx.screen_rect();
        let size = Vec2::new(screen.width() * 0.9, screen.height() * 0.86);
        egui::Window::new(crate::i18n::tf("Mur d'agents ({})", &[&panes.len()]))
            .id(Id::new("dev_wall"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size(size)
            .default_pos(screen.center() - size / 2.0)
            .show(ctx, |ui| {
                if panes.is_empty() {
                    ui.label(egui::RichText::new(t("Aucun agent lancé. « + » dans la colonne Agents pour en démarrer un.")).color(dim));
                    return;
                }
                let n = panes.len();
                let avail = ui.available_size();
                // Colonnes : tuiles le plus proches possible d'un rapport 16/10.
                let cols = (1..=n).min_by_key(|c| {
                    let rows = n.div_ceil(*c);
                    let w = avail.x / *c as f32;
                    let h = avail.y / rows as f32;
                    ((w / h - 1.6).abs() * 100.0) as i32
                }).unwrap_or(1);
                let rows = n.div_ceil(cols);
                let gap = 8.0;
                let tile = Vec2::new((avail.x - gap * (cols as f32 - 1.0)) / cols as f32, ((avail.y - gap * (rows as f32 - 1.0)) / rows as f32).max(120.0));
                let origin = ui.cursor().min;
                ui.allocate_space(Vec2::new(avail.x, tile.y * rows as f32 + gap * (rows as f32 - 1.0)));
                let wall = self.dev.wall.as_ref();
                for (k, (id, name)) in panes.iter().enumerate() {
                    let (r, c) = (k / cols, k % cols);
                    let rect = Rect::from_min_size(origin + Vec2::new(c as f32 * (tile.x + gap), r as f32 * (tile.y + gap)), tile);
                    let resp = ui.interact(rect, Id::new(("wall_tile", *id)), Sense::click());
                    let Some(p) = self.panes.get(id) else { continue };
                    let busy = p.last_output.elapsed().as_secs_f32() < 1.5;
                    let question = self.dev.agent_wait.get(id).and_then(|(_, q)| q.clone()).filter(|_| !busy);
                    let border = if question.is_some() { ask } else if busy { accent } else { fg.gamma_multiply(0.15) };
                    let painter = ui.painter_at(rect);
                    painter.rect(rect, 8.0, bg, Stroke::new(if resp.hovered() { 2.0 } else { 1.2_f32 }, border), egui::StrokeKind::Inside);
                    // En-tête : nom, Space, état.
                    let head = Rect::from_min_size(rect.min, Vec2::new(rect.width(), 26.0));
                    painter.rect_filled(head, CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 }, border.gamma_multiply(0.18));
                    let sp = self.dev.pane_space.get(id).map(|s| display_name(s)).unwrap_or_default();
                    let label = if sp.is_empty() { name.clone() } else { format!("{name}  ·  {sp}") };
                    let state_w = 26.0;
                    let g = fit_text(ui, label, egui::FontId::proportional(13.0), fg, rect.width() - 20.0 - state_w);
                    painter.galley(Pos2::new(rect.left() + 10.0, head.center().y - g.size().y / 2.0), g, fg);
                    let sc = Pos2::new(rect.right() - 16.0, head.center().y);
                    if question.is_some() {
                        painter.circle_filled(sc, 7.0, ask);
                        painter.text(sc, egui::Align2::CENTER_CENTER, "?", egui::FontId::proportional(11.0), bg);
                    } else if busy {
                        paint_spinner(&painter, sc, 5.5, accent, time);
                    } else {
                        painter.text(sc, egui::Align2::CENTER_CENTER, fmt_ago(p.last_output.elapsed().as_secs()), egui::FontId::proportional(10.5), dim);
                    }
                    // Dernières lignes de l'écran, à la taille de la tuile.
                    let body = Rect::from_min_max(Pos2::new(rect.left() + 8.0, head.bottom() + 4.0), Pos2::new(rect.right() - 8.0, rect.bottom() - if question.is_some() { 34.0 } else { 6.0 }));
                    let font = egui::FontId::monospace((tile.y / 32.0).clamp(9.0, 12.0));
                    let line_h = ui.fonts(|f| f.row_height(&font));
                    let max_lines = ((body.height() / line_h).floor() as usize).max(1);
                    let text = wall.and_then(|w| w.cache.get(id)).map(|(_, _, s)| s.as_str()).unwrap_or("");
                    let lines: Vec<&str> = text.lines().collect();
                    let start = lines.len().saturating_sub(max_lines);
                    let clip = painter.with_clip_rect(body);
                    for (i, l) in lines[start..].iter().enumerate() {
                        clip.text(Pos2::new(body.left(), body.top() + i as f32 * line_h), egui::Align2::LEFT_TOP, *l, font.clone(), fg.gamma_multiply(0.82));
                    }
                    // Réponses rapides en bas de la tuile.
                    if let Some(q) = &question {
                        let bar = Rect::from_min_max(Pos2::new(rect.left() + 8.0, rect.bottom() - 30.0), Pos2::new(rect.right() - 8.0, rect.bottom() - 4.0));
                        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(bar).layout(egui::Layout::left_to_right(egui::Align::Center)));
                        for ch in q.choices.iter().take(4) {
                            if child.small_button(truncate(&ch.label, 18)).on_hover_text(&q.text).clicked() {
                                cmds.push(DevCmd::AnswerAgent(*id, ch.keys.clone()));
                            }
                        }
                    }
                    if resp.on_hover_text(t("Ouvrir ce terminal")).clicked() {
                        cmds.push(DevCmd::FocusPane(*id));
                        cmds.push(DevCmd::Wall);
                    }
                }
            });
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            open = false;
        }
        if !open {
            self.dev.wall = None;
        }
        self.dev_apply(cmds);
    }
}
