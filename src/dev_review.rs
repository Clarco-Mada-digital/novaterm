//! Mode développeur : revue du travail fait dans une copie isolée (git worktree),
//! puis fusion dans le projet principal (conflits compris) ou abandon.

use super::*;

#[derive(Clone, Debug, Default)]
pub(super) struct ReviewData {
    pub base: String,
    pub commits: Vec<(String, String)>,
    /// (code, chemin, ajouts, suppressions) entre la base et la branche.
    pub files: Vec<(char, String, usize, usize)>,
    /// Changements non commités dans la copie (pas inclus dans une fusion).
    pub wt_dirty: usize,
    /// Changements non commités dans le projet principal (fusion refusée).
    pub main_dirty: usize,
    /// Fusion en cours dans le projet principal, et fichiers en conflit.
    pub merging: bool,
    pub conflicts: Vec<String>,
    pub merged: bool,
}

pub(super) struct Review {
    pub wt: PathBuf,
    pub main: PathBuf,
    pub branch: String,
    rx: Option<Receiver<Result<ReviewData, String>>>,
    data: Option<ReviewData>,
    error: Option<String>,
    file: Option<(String, Vec<DiffLine>)>,
    file_rx: Option<Receiver<(String, Vec<DiffLine>)>>,
    op_rx: Option<Receiver<Result<String, String>>>,
}

fn out(root: &Path, args: &[&str]) -> Option<String> {
    git_cmd(root).args(args).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).to_string())
}

fn count_changes(root: &Path) -> usize {
    out(root, &["status", "--porcelain=v1"]).map(|s| s.lines().filter(|l| !l.trim().is_empty()).count()).unwrap_or(0)
}

pub(super) fn load_review(wt: &Path, main: &Path, branch: &str) -> Result<ReviewData, String> {
    let base = out(main, &["rev-parse", "--abbrev-ref", "HEAD"]).map(|s| s.trim().to_string()).filter(|b| b != "HEAD").ok_or_else(|| t("Le projet principal n'est sur aucune branche").to_string())?;
    let range = format!("{base}..{branch}");
    let tri = format!("{base}...{branch}");
    let commits = out(main, &["log", "--no-color", "--format=%h%x1f%s", &range])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('\x1f'))
        .map(|(h, s)| (h.to_string(), s.to_string()))
        .collect();
    let mut files: Vec<(char, String, usize, usize)> = out(main, &["diff", "--name-status", "-M", &tri])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut it = l.split('\t');
            let code = it.next()?.chars().next()?;
            let path = it.next_back()?.to_string();
            Some((code, path, 0, 0))
        })
        .collect();
    for l in out(main, &["diff", "--numstat", "-M", &tri]).unwrap_or_default().lines() {
        let mut it = l.splitn(3, '\t');
        let (a, r, p) = (it.next().unwrap_or(""), it.next().unwrap_or(""), it.next().unwrap_or(""));
        // Renommage : « ancien => nouveau » ou « dir/{a => b}/f ».
        let p = p.rsplit(" => ").next().unwrap_or(p).trim_end_matches('}');
        if let Some(f) = files.iter_mut().find(|f| f.1.ends_with(p) || f.1 == p) {
            f.2 = a.parse().unwrap_or(0);
            f.3 = r.parse().unwrap_or(0);
        }
    }
    let merging = out(main, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_some();
    let conflicts = out(main, &["diff", "--name-only", "--diff-filter=U"]).unwrap_or_default().lines().map(String::from).filter(|l| !l.is_empty()).collect();
    let merged = out(main, &["merge-base", "--is-ancestor", branch, &base]).is_some();
    Ok(ReviewData { base, commits, files, wt_dirty: count_changes(wt), main_dirty: count_changes(main), merging, conflicts, merged })
}

/// Plusieurs commandes git à la suite (arrêt à la première erreur).
fn spawn_steps(root: PathBuf, steps: Vec<Vec<String>>) -> Receiver<Result<String, String>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut all = String::new();
        for args in steps {
            match git_cmd(&root).args(&args).stdin(std::process::Stdio::null()).output() {
                Ok(o) => {
                    let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
                    all.push_str(&text);
                    if !o.status.success() {
                        let _ = tx.send(Err(text.trim().to_string()));
                        return;
                    }
                }
                Err(_) => {
                    let _ = tx.send(Err(t("git est introuvable").to_string()));
                    return;
                }
            }
        }
        let _ = tx.send(Ok(all));
    });
    rx
}

impl Review {
    fn reload(&mut self) {
        let (tx, rx) = mpsc::channel();
        let (wt, main, branch) = (self.wt.clone(), self.main.clone(), self.branch.clone());
        std::thread::spawn(move || {
            let _ = tx.send(load_review(&wt, &main, &branch));
        });
        self.rx = Some(rx);
    }

    fn open_file(&mut self, path: String, conflict: bool) {
        let Some(d) = &self.data else { return };
        let (tx, rx) = mpsc::channel();
        let main = self.main.clone();
        let args: Vec<String> = if conflict {
            vec!["diff".into(), "--no-color".into(), "--".into(), path.clone()]
        } else {
            vec!["diff".into(), "--no-color".into(), "-M".into(), format!("{}...{}", d.base, self.branch), "--".into(), path.clone()]
        };
        std::thread::spawn(move || {
            let lines = match git_cmd(&main).args(&args).output() {
                Ok(o) if o.stdout.contains(&0) => vec![DiffLine::Hunk(t("Fichier binaire").to_string())],
                Ok(o) => {
                    let l = parse_diff(&String::from_utf8_lossy(&o.stdout));
                    if l.is_empty() {
                        vec![DiffLine::Hunk(t("Aucune différence textuelle").to_string())]
                    } else {
                        l
                    }
                }
                Err(_) => vec![DiffLine::Hunk(t("git est introuvable").to_string())],
            };
            let _ = tx.send((path, lines));
        });
        self.file_rx = Some(rx);
    }
}

impl NovaApp {
    pub(super) fn dev_open_review(&mut self, wt: PathBuf) {
        let Some((main, branch)) = worktree_info(&wt) else {
            self.toast(t("Ce n'est pas une copie isolée"));
            return;
        };
        let mut r = Review { wt, main, branch, rx: None, data: None, error: None, file: None, file_rx: None, op_rx: None };
        r.reload();
        self.dev.review = Some(r);
    }

    /// Fenêtre ouverte : le clavier lui revient.
    pub(in crate::app) fn dev_review_open(&self) -> bool {
        self.dev.review.is_some()
    }

    /// Après confirmation : supprime la copie et sa branche, même non fusionnée.
    pub(in crate::app) fn dev_discard_worktree(&mut self, wt: PathBuf, main: PathBuf, branch: String) {
        if !safe_ref(&branch) {
            return;
        }
        let steps = vec![vec!["worktree".into(), "remove".into(), "--force".into(), wt.display().to_string()], vec!["branch".into(), "-D".into(), branch]];
        match spawn_steps(main, steps).recv() {
            Ok(Ok(_)) => self.toast(t("Copie isolée et branche supprimées")),
            Ok(Err(e)) => self.toast(truncate(&e, 200)),
            Err(_) => {}
        }
        self.dev.review = None;
        let s = wt.display().to_string();
        self.config.dev_spaces.retain(|p| *p != s);
        self.config_dirty = true;
        self.dev_refresh();
    }

    pub(super) fn render_review(&mut self, ctx: &egui::Context) {
        let Some(r) = self.dev.review.as_mut() else { return };
        if let Some(rx) = &r.rx {
            if let Ok(res) = rx.try_recv() {
                r.rx = None;
                match res {
                    Ok(d) => {
                        // Premier fichier affiché d'emblée (un conflit s'il y en a).
                        let first = d.conflicts.first().map(|f| (f.clone(), true)).or_else(|| d.files.first().map(|f| (f.1.clone(), false)));
                        r.data = Some(d);
                        r.error = None;
                        if r.file.is_none() && r.file_rx.is_none() {
                            if let Some((f, c)) = first {
                                r.open_file(f, c);
                            }
                        }
                    }
                    Err(e) => r.error = Some(e),
                }
            }
        }
        if let Some(rx) = &r.file_rx {
            if let Ok(f) = rx.try_recv() {
                r.file_rx = None;
                r.file = Some(f);
            }
        }
        let mut done = None;
        if let Some(rx) = &r.op_rx {
            if let Ok(res) = rx.try_recv() {
                r.op_rx = None;
                done = Some(res);
            }
        }
        if r.rx.is_some() || r.file_rx.is_some() || r.op_rx.is_some() {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
        if let Some(res) = done {
            if let Some(r) = self.dev.review.as_mut() {
                r.file = None;
                r.reload();
            }
            match res {
                Ok(o) => self.toast(if o.trim().is_empty() { t("Fait").to_string() } else { truncate(&sync_summary(&o), 160) }),
                Err(e) => self.toast(truncate(&sync_summary(&e), 220)),
            }
            self.dev_refresh();
        }
        let theme = self.theme.clone();
        let fg = rgb(theme.foreground);
        let dim = fg.gamma_multiply(0.55);
        let (green, red, yellow) = (rgb(theme.ansi[2]), rgb(theme.ansi[1]), rgb(theme.ansi[3]));
        let mut open = true;
        let mut cmds = Vec::new();
        let mut confirm_discard = None;
        let screen = ctx.screen_rect();
        let Some(r) = self.dev.review.as_mut() else { return };
        let busy = r.op_rx.is_some();
        egui::Window::new(crate::i18n::tf("Revue — {}", &[&r.branch]))
            .id(Id::new("dev_review"))
            .open(&mut open)
            .default_size(Vec2::new((screen.width() * 0.85).min(1200.0), (screen.height() * 0.8).min(820.0)))
            .default_pos(screen.center() - Vec2::new((screen.width() * 0.85).min(1200.0) / 2.0, (screen.height() * 0.8).min(820.0) / 2.0))
            .collapsible(false)
            .resizable(true)
            .show(ctx, |ui| {
                if let Some(e) = &r.error {
                    ui.colored_label(red, truncate(e, 300));
                }
                let Some(d) = r.data.clone() else {
                    ui.spinner();
                    return;
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(crate::i18n::tf("{} → {} · {} commit(s), {} fichier(s)", &[&r.branch, &d.base, &d.commits.len(), &d.files.len()])).strong());
                    if d.merged && !d.merging {
                        ui.label(egui::RichText::new(t("✓ déjà fusionnée")).color(green));
                    }
                });
                if d.wt_dirty > 0 {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(egui::RichText::new(crate::i18n::tf("⚠ {} changement(s) non commité(s) dans la copie : ils ne seront pas fusionnés.", &[&d.wt_dirty])).small().color(yellow));
                        if ui.small_button(t("Les voir")).clicked() {
                            cmds.push(DevCmd::ActivateSpace(r.wt.clone()));
                        }
                    });
                }
                // --- Fusion en cours : conflits ---------------------------------------
                if d.merging {
                    egui::Frame::NONE.fill(yellow.gamma_multiply(0.12)).corner_radius(6).inner_margin(8).show(ui, |ui| {
                        if d.conflicts.is_empty() {
                            ui.label(egui::RichText::new(t("Fusion en cours : tous les conflits sont réglés.")).strong());
                        } else {
                            ui.label(egui::RichText::new(crate::i18n::tf("Fusion en cours : {} fichier(s) en conflit", &[&d.conflicts.len()])).strong().color(yellow));
                        }
                        for f in &d.conflicts {
                            ui.horizontal(|ui| {
                                if ui.add(egui::SelectableLabel::new(r.file.as_ref().is_some_and(|x| x.0 == *f), egui::RichText::new(f).monospace().small())).clicked() {
                                    r.open_file(f.clone(), true);
                                }
                                if ui.small_button(t("Éditer")).on_hover_text(t("Ouvrir dans l'éditeur pour régler le conflit à la main")).clicked() {
                                    cmds.push(DevCmd::ViewFile(r.main.join(f)));
                                }
                                if ui.small_button(t("Garder la mienne")).on_hover_text(crate::i18n::tf("Version de {}", &[&d.base])).clicked() && !busy {
                                    r.op_rx = Some(spawn_steps(r.main.clone(), vec![vec!["checkout".into(), "--ours".into(), "--".into(), f.clone()], vec!["add".into(), "--".into(), f.clone()]]));
                                }
                                if ui.small_button(t("Garder celle de l'agent")).on_hover_text(crate::i18n::tf("Version de {}", &[&r.branch])).clicked() && !busy {
                                    r.op_rx = Some(spawn_steps(r.main.clone(), vec![vec!["checkout".into(), "--theirs".into(), "--".into(), f.clone()], vec!["add".into(), "--".into(), f.clone()]]));
                                }
                                if ui.small_button(t("Marquer réglé")).on_hover_text(t("git add : après l'avoir corrigé dans l'éditeur")).clicked() && !busy {
                                    r.op_rx = Some(spawn_steps(r.main.clone(), vec![vec!["add".into(), "--".into(), f.clone()]]));
                                }
                            });
                        }
                        ui.horizontal(|ui| {
                            if ui.add_enabled(d.conflicts.is_empty() && !busy, egui::Button::new(t("Terminer la fusion"))).clicked() {
                                r.op_rx = Some(spawn_steps(r.main.clone(), vec![vec!["commit".into(), "--no-edit".into()]]));
                            }
                            if ui.add_enabled(!busy, egui::Button::new(t("Abandonner la fusion"))).on_hover_text("git merge --abort").clicked() {
                                r.op_rx = Some(spawn_steps(r.main.clone(), vec![vec!["merge".into(), "--abort".into()]]));
                            }
                        });
                    });
                }
                ui.separator();
                let left_w = (ui.available_width() * 0.34).clamp(240.0, 420.0);
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(left_w);
                        egui::ScrollArea::vertical().id_salt("rev_list").max_height(ui.available_height() - 44.0).auto_shrink([false, false]).show(ui, |ui| {
                            ui.label(egui::RichText::new(t("COMMITS")).small().strong().color(dim));
                            if d.commits.is_empty() {
                                ui.label(egui::RichText::new(t("Aucun commit : l'agent n'a encore rien commité.")).small().color(dim));
                            }
                            for (h, s) in &d.commits {
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new(h).monospace().small().color(dim));
                                    ui.add(egui::Label::new(egui::RichText::new(s).small()).truncate());
                                });
                            }
                            ui.add_space(6.0);
                            ui.label(egui::RichText::new(t("FICHIERS")).small().strong().color(dim));
                            for (code, path, a, rm) in &d.files {
                                ui.horizontal(|ui| {
                                    let c = match code {
                                        'A' => green,
                                        'D' => red,
                                        _ => yellow,
                                    };
                                    ui.label(egui::RichText::new(code.to_string()).monospace().small().color(c));
                                    if self.config.file_icons_everywhere {
                                        self.icons.ui_icon(ui, path, rgb(self.theme.cursor), rgb(self.theme.foreground), rgb(self.theme.background));
                                    }
                                    let sel = r.file.as_ref().is_some_and(|x| x.0 == *path);
                                    let name = path.rsplit('/').next().unwrap_or(path);
                                    if ui.add(egui::SelectableLabel::new(sel, egui::RichText::new(name).small())).on_hover_text(path).clicked() {
                                        r.open_file(path.clone(), false);
                                    }
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(egui::RichText::new(format!("−{rm}")).small().color(red));
                                        ui.label(egui::RichText::new(format!("+{a}")).small().color(green));
                                    });
                                });
                            }
                        });
                        ui.separator();
                        // --- Décision ----------------------------------------------------
                        ui.horizontal(|ui| {
                            let can_merge = !busy && !d.merging && !d.merged && !d.commits.is_empty() && d.main_dirty == 0;
                            let tip = if d.main_dirty > 0 {
                                crate::i18n::tf("Le projet principal a {} changement(s) non commité(s) : commitez-les ou mettez-les de côté d'abord", &[&d.main_dirty])
                            } else {
                                crate::i18n::tf("git merge --no-ff {} dans {} (projet principal)", &[&r.branch, &d.base])
                            };
                            if ui.add_enabled(can_merge, egui::Button::new(egui::RichText::new(crate::i18n::tf("Fusionner dans {}", &[&d.base])).color(green))).on_hover_text(&tip).on_disabled_hover_text(&tip).clicked() {
                                let msg = format!("Fusion de {}", r.branch);
                                r.op_rx = Some(spawn_steps(r.main.clone(), vec![vec!["merge".into(), "--no-ff".into(), "-m".into(), msg, r.branch.clone()]]));
                            }
                            if ui.add_enabled(!busy && !d.merging, egui::Button::new(egui::RichText::new(t("Jeter…")).color(red))).on_hover_text(t("Supprime la copie et sa branche, même non fusionnée (demande confirmation)")).clicked() {
                                confirm_discard = Some((r.wt.clone(), r.main.clone(), r.branch.clone(), d.commits.len(), d.wt_dirty));
                            }
                            if busy {
                                ui.spinner();
                            }
                        });
                    });
                    ui.separator();
                    ui.vertical(|ui| {
                        if let Some((path, lines)) = &r.file {
                            ui.label(egui::RichText::new(path.as_str()).monospace().small().color(dim));
                            history::show_diff(ui, &theme, lines, "rev_diff", ui.available_height());
                        } else if r.file_rx.is_some() {
                            ui.spinner();
                        } else {
                            ui.label(egui::RichText::new(t("Cliquez sur un fichier pour voir ce que l'agent a changé.")).color(dim));
                        }
                    });
                });
            });
        if ctx.input(|i| i.key_pressed(Key::Escape)) && !ctx.wants_keyboard_input() {
            open = false;
        }
        if let Some((wt, main, branch, n, dirty)) = confirm_discard {
            self.ask_confirm(ConfirmKind::DiscardWorktree(wt, main, branch, n, dirty), Vec::new());
        }
        if !open {
            self.dev.review = None;
        }
        self.dev_apply(cmds);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_merge_and_conflict() {
        let dir = std::env::temp_dir().join(format!("novaterm-rev-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("p");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |at: &Path, args: &[&str]| assert!(git_cmd(at).args(args).output().unwrap().status.success(), "{args:?}");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "core.autocrlf", "false"]); // Windows : pas de CRLF
        git(&repo, &["config", "user.email", "t@t"]);
        git(&repo, &["config", "user.name", "t"]);
        std::fs::write(repo.join("a.txt"), "1\n").unwrap();
        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let (wt, branch) = create_worktree(&repo, "codex").unwrap();
        std::fs::write(wt.join("a.txt"), "agent\n").unwrap();
        std::fs::write(wt.join("b.txt"), "nouveau\n").unwrap();
        git(&wt, &["add", "-A"]);
        git(&wt, &["commit", "-q", "-m", "travail de l'agent"]);
        let d = load_review(&wt, &repo, &branch).unwrap();
        assert_eq!((d.base.as_str(), d.commits.len(), d.files.len(), d.merged, d.merging), ("main", 1, 2, false, false));
        assert!(d.files.iter().any(|f| f.0 == 'A' && f.1 == "b.txt" && f.2 == 1));
        // Conflit : le projet principal a aussi changé a.txt.
        std::fs::write(repo.join("a.txt"), "moi\n").unwrap();
        git(&repo, &["commit", "-q", "-am", "moi"]);
        let r = spawn_steps(repo.clone(), vec![vec!["merge".into(), "--no-ff".into(), "-m".into(), "m".into(), branch.clone()]]).recv().unwrap();
        assert!(r.is_err());
        let d = load_review(&wt, &repo, &branch).unwrap();
        assert!(d.merging && d.conflicts == vec!["a.txt".to_string()]);
        spawn_steps(repo.clone(), vec![vec!["checkout".into(), "--theirs".into(), "--".into(), "a.txt".into()], vec!["add".into(), "--".into(), "a.txt".into()]]).recv().unwrap().unwrap();
        spawn_steps(repo.clone(), vec![vec!["commit".into(), "--no-edit".into()]]).recv().unwrap().unwrap();
        let d = load_review(&wt, &repo, &branch).unwrap();
        assert!(d.merged && !d.merging);
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "agent\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
