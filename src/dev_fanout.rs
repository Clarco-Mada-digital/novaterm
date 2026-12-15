//! Mode développeur : une même demande envoyée à plusieurs agents, chacun dans sa
//! copie isolée (git worktree), puis comparaison des résultats côte à côte.

use super::*;

/// Commande qui lance un agent avec une demande initiale (déjà mise entre guillemets).
/// None : l'agent ne sait pas recevoir de demande au lancement.
pub(super) fn prompt_command(bin: &str, quoted: &str) -> Option<String> {
    match bin {
        "claude" | "codex" => Some(format!("{bin} {quoted}")),
        "opencode" => Some(format!("opencode --prompt {quoted}")),
        "agy" | "gemini" | "qwen" => Some(format!("{bin} -i {quoted}")),
        _ => None,
    }
}

/// Fenêtre de préparation (demande + agents choisis).
#[derive(Default)]
pub(super) struct FanoutForm {
    pub root: PathBuf,
    pub prompt: String,
    pub picked: Vec<String>,
    pub isolated: bool,
}

/// Un agent du groupe : (nom, programme, dossier, branche si copie isolée, panneau).
#[derive(Clone)]
pub(super) struct Member {
    pub name: String,
    pub dir: PathBuf,
    pub branch: Option<String>,
    pub pane: u64,
    /// (fichiers, ajouts, suppressions) par rapport au point de départ.
    pub stat: (usize, usize, usize),
}

pub(super) struct Fanout {
    pub prompt: String,
    pub base: Option<String>,
    pub members: Vec<Member>,
    at: f64,
    rx: Option<Receiver<Vec<(usize, usize, usize)>>>,
}

/// Fichiers changés (commités ou non) dans une copie depuis `base`.
fn stat_since(dir: &Path, base: &str) -> (usize, usize, usize) {
    let o = git_cmd(dir).args(["diff", "--numstat", base]).output();
    let mut s = (0, 0, 0);
    if let Ok(o) = o {
        for l in String::from_utf8_lossy(&o.stdout).lines() {
            let mut it = l.split('\t');
            s.0 += 1;
            s.1 += it.next().and_then(|a| a.parse::<usize>().ok()).unwrap_or(0);
            s.2 += it.next().and_then(|a| a.parse::<usize>().ok()).unwrap_or(0);
        }
    }
    // Fichiers nouveaux pas encore suivis.
    if let Ok(o) = git_cmd(dir).args(["ls-files", "--others", "--exclude-standard"]).output() {
        s.0 += String::from_utf8_lossy(&o.stdout).lines().filter(|l| !l.is_empty()).count();
    }
    s
}

impl NovaApp {
    pub(super) fn dev_open_fanout(&mut self) {
        let Some(root) = self.active_space() else {
            self.toast(t("Aucun projet actif"));
            return;
        };
        let isolated = root.join(".git").exists();
        // Rien n'est coché d'office (chaque agent peut coûter) : le dernier choix est repris.
        let picked = self.config.dev_fanout_agents.iter().filter(|b| self.dev.agents.iter().any(|a| &a.bin == *b) && prompt_command(b, "x").is_some()).cloned().collect();
        self.dev.fanout_form = Some(FanoutForm { root, prompt: String::new(), picked, isolated });
    }

    pub(in crate::app) fn dev_fanout_open(&self) -> bool {
        self.dev.fanout_form.is_some()
    }

    pub(super) fn dev_launch_fanout(&mut self, form: FanoutForm) {
        let cmd_shell = self.shell_is_cmd();
        // cmd développe %VAR% et !VAR! même entre guillemets.
        if cmd_shell && form.prompt.contains(['%', '!', '"']) {
            self.toast(t("Avec cmd, la demande ne peut contenir ni %, ni !, ni guillemet (utilisez PowerShell)"));
            return;
        }
        let Some(quoted) = shell_quote(form.prompt.trim(), cmd_shell) else {
            self.toast(t("Demande refusée : caractères de contrôle"));
            return;
        };
        let base = form.isolated.then(|| git_cmd(&form.root).args(["rev-parse", "HEAD"]).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())).flatten();
        let mut members = Vec::new();
        let first_tab = self.tabs.len();
        for bin in &form.picked {
            let Some(cmd) = prompt_command(bin, &quoted) else { continue };
            let name = self.agent_name(bin);
            let (dir, branch) = if form.isolated {
                match create_worktree(&form.root, bin) {
                    Ok((p, b)) => (p, Some(b)),
                    Err(e) => {
                        self.toast(crate::i18n::tf("{} : copie isolée impossible ({})", &[&name, &e]));
                        continue;
                    }
                }
            } else {
                (form.root.clone(), None)
            };
            if form.isolated {
                let s = dir.display().to_string();
                if !self.config.dev_spaces.contains(&s) {
                    self.config.dev_spaces.push(s);
                    self.config_dirty = true;
                }
            }
            let before = self.tabs.len();
            self.dev_open_tab(dir.clone(), Some(&cmd), Some(format!("◆ {name}")));
            if self.tabs.len() > before {
                let pane = self.tabs[before].focused;
                members.push(Member { name, dir, branch, pane, stat: (0, 0, 0) });
            }
        }
        if members.is_empty() {
            return;
        }
        self.active = first_tab.min(self.tabs.len() - 1);
        self.toast(crate::i18n::tf("Demande envoyée à {} agent(s) — comparez dans « Comparer les agents »", &[&members.len()]));
        self.dev.fanout = Some(Fanout { prompt: form.prompt.trim().to_string(), base, members, at: -100.0, rx: None });
        self.dev.fanout_compare = true;
    }

    pub(super) fn render_fanout(&mut self, ctx: &egui::Context, time: f64) {
        self.render_fanout_form(ctx);
        // Statistiques des copies (en arrière-plan, toutes les 4 s).
        if let Some(f) = self.dev.fanout.as_mut() {
            f.members.retain(|m| self.panes.contains_key(&m.pane) || m.branch.is_some());
            if let Some(rx) = &f.rx {
                if let Ok(stats) = rx.try_recv() {
                    for (m, s) in f.members.iter_mut().zip(stats) {
                        m.stat = s;
                    }
                    f.rx = None;
                }
            }
            if self.dev.fanout_compare && f.rx.is_none() && time - f.at > 4.0 {
                f.at = time;
                if let Some(base) = f.base.clone() {
                    let dirs: Vec<PathBuf> = f.members.iter().map(|m| m.dir.clone()).collect();
                    let (tx, rx) = mpsc::channel();
                    std::thread::spawn(move || {
                        let _ = tx.send(dirs.iter().map(|d| stat_since(d, &base)).collect());
                    });
                    f.rx = Some(rx);
                }
            }
        }
        if !self.dev.fanout_compare {
            return;
        }
        let Some(f) = self.dev.fanout.as_ref() else {
            self.dev.fanout_compare = false;
            return;
        };
        ctx.request_repaint_after(Duration::from_secs(1));
        let fg = rgb(self.theme.foreground);
        let dim = fg.gamma_multiply(0.55);
        let accent = rgb(self.theme.cursor);
        let ask = rgb(self.theme.ansi[3]);
        let mut open = true;
        let mut cmds = Vec::new();
        let rows: Vec<(Member, bool, bool)> = f
            .members
            .iter()
            .map(|m| {
                let busy = self.panes.get(&m.pane).is_some_and(|p| p.last_output.elapsed().as_secs_f32() < 1.5);
                let asking = self.dev.agent_wait.get(&m.pane).is_some_and(|(_, q)| q.is_some());
                (m.clone(), busy, asking)
            })
            .collect();
        let prompt = f.prompt.clone();
        egui::Window::new(t("Comparer les agents"))
            .id(Id::new("dev_fanout_cmp"))
            .open(&mut open)
            .collapsible(true)
            .resizable(true)
            .default_width(560.0)
            .default_pos(Pos2::new(ctx.screen_rect().right() - 600.0, 80.0))
            .show(ctx, |ui| {
                ui.add(egui::Label::new(egui::RichText::new(format!("« {} »", truncate(&prompt, 300))).italics().color(fg.gamma_multiply(0.85))).wrap());
                ui.separator();
                egui::Grid::new("fanout_grid").num_columns(4).spacing([14.0, 6.0]).striped(true).show(ui, |ui| {
                    for (m, busy, asking) in &rows {
                        ui.label(egui::RichText::new(&m.name).strong());
                        if *asking {
                            ui.label(egui::RichText::new(t("? attend votre réponse")).color(ask));
                        } else if *busy {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(egui::RichText::new(t("au travail")).color(accent));
                            });
                        } else if !self.panes.contains_key(&m.pane) {
                            ui.label(egui::RichText::new(t("terminé (onglet fermé)")).color(dim));
                        } else {
                            ui.label(egui::RichText::new(t("au repos")).color(dim));
                        }
                        if m.branch.is_some() {
                            let (n, a, r) = m.stat;
                            ui.label(egui::RichText::new(crate::i18n::tf("{} fichier(s) · +{} −{}", &[&n, &a, &r])).small().color(dim));
                        } else {
                            ui.label("");
                        }
                        ui.horizontal(|ui| {
                            if self.panes.contains_key(&m.pane) && ui.small_button(t("Voir")).clicked() {
                                cmds.push(DevCmd::FocusPane(m.pane));
                            }
                            if m.branch.is_some() && ui.small_button(t("Revoir…")).on_hover_text(t("Diff complet, puis fusionner ce résultat ou le jeter")).clicked() {
                                cmds.push(DevCmd::Review(m.dir.clone()));
                            }
                        });
                        ui.end_row();
                    }
                });
                ui.add_space(4.0);
                ui.label(egui::RichText::new(t("Gardez le meilleur résultat avec « Revoir… → Fusionner », puis jetez les autres copies.")).small().color(dim));
            });
        if !open {
            self.dev.fanout_compare = false;
        }
        self.dev_apply(cmds);
    }

    fn render_fanout_form(&mut self, ctx: &egui::Context) {
        let agents: Vec<(String, String, bool)> = self
            .dev
            .agents
            .iter()
            .filter(|a| !self.config.dev_agents_hidden.contains(&a.bin))
            .map(|a| (a.bin.clone(), a.name.clone(), prompt_command(&a.bin, "x").is_some()))
            .collect();
        let Some(form) = self.dev.fanout_form.as_mut() else { return };
        let mut open = true;
        let mut go = false;
        let is_git = form.root.join(".git").exists();
        egui::Window::new(t("Une demande, plusieurs agents"))
            .id(Id::new("dev_fanout_form"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(520.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(egui::RichText::new(crate::i18n::tf("Projet : {}", &[&display_name(&form.root)])).small());
                let r = ui.add(egui::TextEdit::multiline(&mut form.prompt).hint_text(t("Ce que les agents doivent faire…")).desired_rows(5).desired_width(f32::INFINITY));
                if form.prompt.is_empty() {
                    r.request_focus();
                }
                ui.add_space(4.0);
                ui.label(t("Agents :"));
                ui.horizontal_wrapped(|ui| {
                    for (bin, name, ok) in &agents {
                        let mut on = form.picked.contains(bin);
                        let resp = ui.add_enabled(*ok, egui::Checkbox::new(&mut on, name));
                        let resp = if *ok { resp } else { resp.on_disabled_hover_text(t("Cet agent ne sait pas recevoir une demande au lancement")) };
                        if resp.changed() {
                            if on {
                                form.picked.push(bin.clone());
                            } else {
                                form.picked.retain(|b| b != bin);
                            }
                        }
                    }
                });
                if agents.is_empty() {
                    ui.label(egui::RichText::new(t("Aucun agent d'IA trouvé sur cet ordinateur")).small().weak());
                }
                ui.add_enabled(is_git, egui::Checkbox::new(&mut form.isolated, t("Chacun dans sa copie isolée (recommandé)")))
                    .on_hover_text(t("Une branche et un dossier par agent (git worktree) : ils ne se gênent pas, et vous comparez puis gardez le meilleur"))
                    .on_disabled_hover_text(t("Seulement dans un dépôt git"));
                if !form.isolated && form.picked.len() > 1 {
                    ui.label(egui::RichText::new(t("⚠ Sans copie isolée, les agents modifient les mêmes fichiers en même temps.")).small().color(egui::Color32::from_rgb(220, 170, 60)));
                }
                ui.separator();
                let ok = !form.prompt.trim().is_empty() && !form.picked.is_empty();
                if ui.add_enabled(ok, egui::Button::new(crate::i18n::tf("Envoyer à {} agent(s)", &[&form.picked.len()]))).clicked() {
                    go = true;
                }
            });
        if go {
            if let Some(form) = self.dev.fanout_form.take() {
                if self.config.dev_fanout_agents != form.picked {
                    self.config.dev_fanout_agents = form.picked.clone();
                    self.config_dirty = true;
                }
                self.dev_launch_fanout(form);
            }
            return;
        }
        if !open || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.dev.fanout_form = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands() {
        assert_eq!(prompt_command("claude", "'x'").unwrap(), "claude 'x'");
        assert_eq!(prompt_command("opencode", "'x'").unwrap(), "opencode --prompt 'x'");
        assert_eq!(prompt_command("agy", "'x'").unwrap(), "agy -i 'x'");
        assert!(prompt_command("aider", "'x'").is_none());
    }
}
