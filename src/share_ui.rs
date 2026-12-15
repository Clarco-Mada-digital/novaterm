//! Partage d'un terminal en lecture seule : fenêtres et mise à jour de l'écran partagé.

use super::*;
use crate::share::Share;

/// Fenêtre « Partager ce terminal » (avant le démarrage, ou pendant le partage).
pub(super) struct ShareDialog {
    pane: u64,
    lan: bool,
    minutes: u32,
}

impl NovaApp {
    pub(super) fn open_share(&mut self) {
        if self.share.is_some() {
            self.share_window = true;
            return;
        }
        let Some(pane) = self.focused_id() else { return };
        self.share_dialog = Some(ShareDialog { pane, lan: false, minutes: self.config.share_minutes.clamp(1, 24 * 60) });
    }

    pub(super) fn share_modal(&self) -> bool {
        self.share_dialog.is_some()
    }

    fn stop_share(&mut self, why: &str) {
        if self.share.take().is_some() {
            self.share_window = false;
            self.toast(why.to_string());
        }
    }

    /// À chaque image : écran partagé à jour, fin si le panneau a disparu ou si le délai est passé.
    pub(super) fn share_tick(&mut self) {
        let Some(sh) = self.share.as_ref() else { return };
        let pane = sh.pane;
        if !self.panes.contains_key(&pane) {
            return self.stop_share(t("Partage terminé : le terminal a été fermé"));
        }
        if sh.expired() {
            return self.stop_share(t("Partage terminé : délai écoulé"));
        }
        let title = self.pane_title(pane);
        let Some(p) = self.panes.get(&pane) else { return };
        // L'écran n'est relu que s'il a pu changer.
        // Relu au plus 4 fois par seconde (les spectateurs interrogent deux fois par seconde).
        if self.share_seen != Some(p.last_output) && self.share_read.elapsed() >= Duration::from_millis(250) {
            self.share_read = std::time::Instant::now();
            self.share_seen = Some(p.last_output);
            let text = p.screen_text();
            if let Some(sh) = self.share.as_mut() {
                sh.update(&title, text);
            }
        }
        self.ctx.request_repaint_after(Duration::from_secs(1));
    }

    pub(super) fn render_share(&mut self, ctx: &egui::Context) {
        let fg = rgb(self.theme.foreground);
        let dim = fg.gamma_multiply(0.6);
        let warn = rgb(self.theme.ansi[3]);
        if let Some(mut d) = self.share_dialog.take() {
            let mut keep = true;
            let mut start = false;
            egui::Window::new(t("Partager ce terminal"))
                .id(Id::new("share_dialog"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.set_width(420.0);
                    ui.label(t("Les personnes qui ont le lien voient ce terminal en direct, en lecture seule : elles ne peuvent rien taper."));
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(t("Tout ce qui s'affiche est visible : jetons, clés, contenu de fichiers, chemins…")).color(warn));
                    ui.add_space(8.0);
                    ui.radio_value(&mut d.lan, false, t("Cet ordinateur seulement (127.0.0.1)"));
                    ui.add_enabled_ui(self.config.share_allow_lan, |ui| {
                        ui.radio_value(&mut d.lan, true, t("Réseau local (même Wi-Fi / même réseau)"))
                            .on_disabled_hover_text(t("À autoriser dans Réglages → Avancé → Partage"));
                    });
                    if d.lan {
                        ui.label(egui::RichText::new(t("Le lien circule en clair sur le réseau : à éviter sur un réseau public.")).small().color(warn));
                    }
                    ui.horizontal(|ui| {
                        ui.label(t("Arrêt automatique après"));
                        ui.add(egui::DragValue::new(&mut d.minutes).range(1..=24 * 60).suffix(" min"));
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button(t("Démarrer le partage")).clicked() {
                            start = true;
                        }
                        if ui.button(t("Annuler")).clicked() {
                            keep = false;
                        }
                    });
                });
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                keep = false;
            }
            if start {
                keep = false;
                match Share::start(d.pane, d.lan && self.config.share_allow_lan, d.minutes) {
                    Ok(sh) => {
                        self.share_seen = None;
                        self.share = Some(sh);
                        self.share_window = true;
                    }
                    Err(e) => self.toast(crate::i18n::tf("Partage impossible : {}", &[&e])),
                }
            }
            if keep {
                self.share_dialog = Some(d);
            }
        }
        if !self.share_window {
            return;
        }
        let Some(sh) = self.share.as_ref() else {
            self.share_window = false;
            return;
        };
        let (url, lan, viewers, left) = (sh.url.clone(), sh.lan, sh.viewers(), sh.remaining_min());
        let mut open = true;
        let mut stop = false;
        egui::Window::new(t("Terminal partagé"))
            .id(Id::new("share_window"))
            .default_pos(Pos2::new(ctx.screen_rect().right() - 480.0, 70.0))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.set_width(440.0);
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(egui::RichText::new(&url).monospace()).truncate());
                });
                ui.horizontal(|ui| {
                    if ui.button(t("Copier le lien")).clicked() {
                        ui.ctx().copy_text(url.clone());
                    }
                    if ui.button(t("Ouvrir")).clicked() {
                        platform::open(&url);
                    }
                });
                ui.add_space(4.0);
                ui.label(egui::RichText::new(crate::i18n::tf("{} spectateur(s)  ·  {}  ·  arrêt dans {} min", &[&viewers, &if lan { t("réseau local") } else { t("cet ordinateur") }, &left])).small().color(dim));
                ui.add_space(6.0);
                if ui.button(egui::RichText::new(t("Arrêter le partage")).color(warn)).clicked() {
                    stop = true;
                }
            });
        if stop {
            self.stop_share(t("Partage arrêté"));
        } else if !open {
            self.share_window = false;
        }
    }

    /// Badge de la barre de statut pendant un partage.
    pub(super) fn share_badge(&self) -> Option<String> {
        let sh = self.share.as_ref()?;
        Some(crate::i18n::tf("  ·  ● PARTAGÉ ({})", &[&sh.viewers()]))
    }
}
