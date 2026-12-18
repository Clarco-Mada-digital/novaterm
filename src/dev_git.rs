//! Panneau git du mode développeur : barre de branche (changer, créer, supprimer,
//! suivre une branche distante), récupérer, mettre de côté (stash), tout indexer,
//! annuler le dernier commit, et la zone de commit.
//!
//! Tout passe par git en arrière-plan : l'interface ne se fige jamais. Aucune
//! opération ne détruit de travail : pas de `--force`, pas de `reset --hard` ;
//! une branche non fusionnée n'est pas supprimée.

use super::*;

/// Opération git lancée depuis le panneau.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum GitOp {
    Switch(String),
    /// Mettre les changements de côté (stash), puis changer de branche.
    StashSwitch(String),
    /// Créer une branche locale qui suit une branche distante (« origin/x »).
    Track(String),
    /// Nouvelle branche depuis la position actuelle (les changements suivent).
    Create(String),
    /// Supprimer une branche locale (refusé par git si elle n'est pas fusionnée).
    Delete(String),
    Fetch,
    StashPush,
    StashPop,
    /// `git reset --soft HEAD~1` : le dernier commit redevient des changements
    /// indexés, son message revient dans la zone de commit.
    UndoCommit,
    /// Message du dernier commit (pour le modifier).
    LastMessage,
}

impl GitOp {
    fn done(&self) -> String {
        match self {
            GitOp::Switch(b) | GitOp::Create(b) => crate::i18n::tf("Branche « {} »", &[b]),
            GitOp::StashSwitch(b) => crate::i18n::tf("Changements mis de côté, branche « {} »", &[b]),
            GitOp::Track(r) => crate::i18n::tf("Branche « {} » récupérée", &[&local_name(r)]),
            GitOp::Delete(b) => crate::i18n::tf("Branche « {} » supprimée", &[b]),
            GitOp::Fetch => t("Infos du dépôt distant à jour").to_string(),
            GitOp::StashPush => t("Changements mis de côté").to_string(),
            GitOp::StashPop => t("Changements repris").to_string(),
            GitOp::UndoCommit => t("Dernier commit annulé : ses changements sont gardés").to_string(),
            GitOp::LastMessage => String::new(),
        }
    }
}

/// « origin/feature/x » → « feature/x ».
fn local_name(remote: &str) -> String {
    remote.split_once('/').map(|(_, b)| b.to_string()).unwrap_or_else(|| remote.to_string())
}

/// Branche de la liste.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Branch {
    pub name: String,
    pub remote: bool,
    pub current: bool,
    /// Date du dernier commit (secondes Unix).
    pub when: u64,
    /// Écart avec la branche suivie : « ahead 1, behind 2 ».
    pub track: String,
}

/// Analyse de `git for-each-ref` (champs séparés par NUL, une branche par ligne).
pub(super) fn parse_branches(text: &str) -> Vec<Branch> {
    let mut out: Vec<Branch> = Vec::new();
    for line in text.lines() {
        let mut f = line.split('\0');
        let (Some(full), Some(head), Some(when), track) = (f.next(), f.next(), f.next(), f.next().unwrap_or("")) else { continue };
        if let Some(name) = full.strip_prefix("refs/heads/") {
            out.push(Branch { name: name.to_string(), remote: false, current: head == "*", when: when.parse().unwrap_or(0), track: track.trim_matches(['[', ']']).to_string() });
        } else if let Some(name) = full.strip_prefix("refs/remotes/") {
            // « origin/HEAD » n'est qu'un alias.
            if name.ends_with("/HEAD") {
                continue;
            }
            out.push(Branch { name: name.to_string(), remote: true, current: false, when: when.parse().unwrap_or(0), track: String::new() });
        }
    }
    // Branches distantes déjà présentes en local : inutile de les proposer deux fois.
    let locals: Vec<String> = out.iter().filter(|b| !b.remote).map(|b| b.name.clone()).collect();
    out.retain(|b| !b.remote || !locals.contains(&local_name(&b.name)));
    out
}

pub(super) fn spawn_branches(root: PathBuf) -> Receiver<Vec<Branch>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let o = git_cmd(&root)
            .args(["for-each-ref", "--sort=-committerdate", "--format=%(refname)%00%(HEAD)%00%(committerdate:unix)%00%(upstream:track)", "refs/heads", "refs/remotes"])
            .output();
        let list = o.ok().filter(|o| o.status.success()).map(|o| parse_branches(&String::from_utf8_lossy(&o.stdout))).unwrap_or_default();
        let _ = tx.send(list);
    });
    rx
}

/// git a refusé de changer de branche à cause de changements locaux.
pub(super) fn blocked_by_changes(err: &str) -> bool {
    err.contains("would be overwritten") || err.contains("commit your changes or stash them")
}

pub(super) fn spawn_op(root: PathBuf, op: GitOp) -> Receiver<Result<String, String>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let run = |args: &[&str]| -> Result<String, String> {
            let o = git_cmd(&root)
                .args(args)
                .env("GIT_TERMINAL_PROMPT", "0")
                .stdin(std::process::Stdio::null())
                .output()
                .map_err(|_| t("git est introuvable").to_string())?;
            let out = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            if o.status.success() {
                Ok(out)
            } else {
                Err(out.trim().to_string())
            }
        };
        let name_ok = |b: &str| if safe_ref(b) { Ok(()) } else { Err(crate::i18n::tf("Nom de branche invalide : {}", &[&b])) };
        let res = (|| match &op {
            GitOp::Switch(b) => {
                name_ok(b)?;
                run(&["switch", b])
            }
            GitOp::StashSwitch(b) => {
                name_ok(b)?;
                run(&["stash", "push", "-u", "-m", &format!("novaterm : avant de passer à {b}")])?;
                run(&["switch", b])
            }
            GitOp::Track(r) => {
                name_ok(r)?;
                run(&["switch", "--track", r])
            }
            GitOp::Create(b) => {
                name_ok(b)?;
                run(&["switch", "-c", b])
            }
            GitOp::Delete(b) => {
                name_ok(b)?;
                run(&["branch", "-d", b])
            }
            GitOp::Fetch => unreachable!("Fetch passe par spawn_sync (délai, sans invite)"),
            GitOp::StashPush => run(&["stash", "push", "-u"]),
            GitOp::StashPop => run(&["stash", "pop"]),
            GitOp::UndoCommit => {
                if run(&["rev-parse", "--verify", "-q", "HEAD~1"]).is_err() {
                    return Err(t("C'est le premier commit du dépôt : rien avant lui").to_string());
                }
                let msg = run(&["log", "-1", "--format=%B"])?;
                run(&["reset", "--soft", "HEAD~1"])?;
                Ok(msg.trim_end().to_string())
            }
            GitOp::LastMessage => run(&["log", "-1", "--format=%B"]).map(|m| m.trim_end().to_string()),
        })();
        let _ = tx.send(res);
    });
    rx
}

/// Nombre de modifications mises de côté (lu dans le journal de `refs/stash`).
pub(super) fn stash_count(root: &Path) -> usize {
    let dotgit = root.join(".git");
    if dotgit.is_dir() {
        return std::fs::read_to_string(dotgit.join("logs/refs/stash")).map(|s| s.lines().count()).unwrap_or(0);
    }
    // Copie isolée (worktree) : la réserve est celle du dépôt principal.
    git_cmd(root).args(["stash", "list"]).output().map(|o| o.stdout.split(|b| *b == b'\n').filter(|l| !l.is_empty()).count()).unwrap_or(0)
}

/// Case à cocher dessinée : Some(true) cochée, Some(false) vide, None partielle.
pub(super) fn paint_check(p: &egui::Painter, c: Pos2, state: Option<bool>, accent: Color32, fg: Color32, hover: bool) {
    let r = Rect::from_center_size(c, Vec2::splat(12.0));
    match state {
        Some(false) => {
            p.rect_stroke(r, 3.0, Stroke::new(1.2_f32, fg.gamma_multiply(if hover { 0.7 } else { 0.4 })), egui::StrokeKind::Inside);
        }
        _ => {
            p.rect_filled(r, 3.0, if hover { accent } else { accent.gamma_multiply(0.85) });
        }
    }
    let ink = Stroke::new(1.6_f32, Color32::from_rgb(20, 22, 28));
    match state {
        Some(true) => {
            p.line(vec![c + Vec2::new(-3.2, 0.2), c + Vec2::new(-0.9, 2.5), c + Vec2::new(3.4, -2.4)], ink);
        }
        None => {
            p.line_segment([c + Vec2::new(-3.0, 0.0), c + Vec2::new(3.0, 0.0)], ink);
        }
        Some(false) => {}
    }
}

/// Longueur conseillée de la première ligne d'un message de commit.
const SUBJECT_SOFT: usize = 50;
const SUBJECT_HARD: usize = 72;

impl NovaApp {
    /// Lance une opération git (une à la fois).
    pub(super) fn dev_git_op(&mut self, op: GitOp) {
        let Some(st) = &self.dev.git else { return };
        if self.dev.git_op.is_some() || self.dev.sync_rx.is_some() {
            return;
        }
        let root = st.root.clone();
        let rx = if op == GitOp::Fetch { spawn_sync(root, vec!["fetch".into(), "--prune".into()]) } else { spawn_op(root, op.clone()) };
        self.dev.fetch_quiet = false;
        self.dev.git_op = Some((op, rx));
    }

    /// Résultat d'une opération git.
    pub(super) fn dev_poll_git_op(&mut self) {
        if let Some(rx) = &self.dev.branches_rx {
            if let Ok(list) = rx.try_recv() {
                self.dev.branches = list;
                self.dev.branches_rx = None;
            }
        }
        let Some((op, rx)) = &self.dev.git_op else { return };
        let Ok(res) = rx.try_recv() else { return };
        let op = op.clone();
        self.dev.git_op = None;
        // Récupération automatique : sans message (une erreur va seulement au journal).
        if std::mem::take(&mut self.dev.fetch_quiet) {
            self.dev.git_at = -10.0;
            if let Err(e) = res {
                crate::journal::warn(format!("git fetch automatique : {}", truncate(&sync_summary(&e), 200)));
            }
            return;
        }
        self.dev.git_at = -10.0;
        match (op, res) {
            (GitOp::LastMessage, Ok(msg)) => {
                if self.dev.commit_msg.trim().is_empty() {
                    self.dev.commit_msg = msg;
                }
            }
            (GitOp::UndoCommit, Ok(msg)) => {
                if self.dev.commit_msg.trim().is_empty() {
                    self.dev.commit_msg = msg;
                }
                self.toast(GitOp::UndoCommit.done());
            }
            (op, Ok(_)) => {
                if matches!(op, GitOp::Switch(_) | GitOp::StashSwitch(_) | GitOp::Track(_) | GitOp::Create(_)) {
                    self.dev.selected_change = None;
                    self.dev.diff = None;
                    self.dev.dir_cache.clear();
                    self.dev.flat_cache = None;
                }
                self.toast(op.done());
            }
            (GitOp::Switch(b), Err(e)) if blocked_by_changes(&e) => self.dev.switch_blocked = Some(b),
            (_, Err(e)) => self.toast(truncate(&sync_summary(&e), 200)),
        }
    }

    /// Branche de l'en-tête du panneau, cliquable : ouvre le menu des branches.
    pub(super) fn branch_chip(&mut self, ui: &mut egui::Ui, root: &Path, branch: &str, cmds: &mut Vec<DevCmd>) {
        let fg = rgb(self.theme.foreground);
        let dim = fg.gamma_multiply(0.55);
        let accent = rgb(self.theme.cursor);
        let popup = Id::new("dev_branch_popup");
        let open = ui.memory(|m| m.is_popup_open(popup));
        let name = fit_text(ui, branch.to_string(), egui::FontId::proportional(12.0), dim, (ui.available_width() - 60.0).max(40.0));
        let (rect, r) = ui.allocate_exact_size(Vec2::new(name.size().x + 34.0, 20.0), Sense::click());
        let hot = open || r.hovered();
        let p = ui.painter();
        if hot {
            p.rect_filled(rect, 5.0, fg.gamma_multiply(if open { 0.12 } else { 0.07 }));
        }
        let color = if hot { fg } else { dim };
        paint_branch_icon(p, Pos2::new(rect.left() + 8.0, rect.center().y), Stroke::new(1.1_f32, if hot { accent } else { dim }));
        p.galley(Pos2::new(rect.left() + 17.0, rect.center().y - name.size().y / 2.0), name, color);
        let caret = Pos2::new(rect.right() - 7.0, rect.center().y);
        p.add(egui::Shape::convex_polygon(vec![caret + Vec2::new(-3.0, -1.3), caret + Vec2::new(3.0, -1.3), caret + Vec2::new(0.0, 2.2)], color.gamma_multiply(0.8), Stroke::NONE));
        let r = r.on_hover_text(t("Changer de branche, en créer une…"));
        if r.clicked() {
            ui.memory_mut(|m| m.toggle_popup(popup));
            self.dev.branch_filter.clear();
            if self.dev.branches_rx.is_none() {
                self.dev.branches_rx = Some(spawn_branches(root.to_path_buf()));
            }
        }
        egui::popup::popup_below_widget(ui, popup, &r, egui::PopupCloseBehavior::CloseOnClickOutside, |ui| {
            ui.set_min_width(280.0);
            self.branch_menu(ui, cmds);
        });
    }

    /// Ligne au-dessus des fichiers : tout cocher, nombre, +/−, récupérer, autres actions.
    pub(super) fn render_changes_header(&mut self, ui: &mut egui::Ui, st: &GitStatus, cmds: &mut Vec<DevCmd>) {
        let fg = rgb(self.theme.foreground);
        let dim = fg.gamma_multiply(0.55);
        let accent = rgb(self.theme.cursor);
        let busy = self.dev.git_op.is_some() || self.dev.sync_rx.is_some();
        let (tot_a, tot_r) = st.changes.iter().fold((0, 0), |(a, r), c| (a + c.added, r + c.removed));
        let picked = st.changes.iter().filter(|c| self.dev.commit_included(c)).count();
        ui.horizontal(|ui| {
            if !st.changes.is_empty() {
                // Case « tout » : cochée, vide, ou partielle.
                let (rect, r) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::click());
                let state = if picked == st.changes.len() { Some(true) } else if picked == 0 { Some(false) } else { None };
                paint_check(ui.painter(), rect.center(), state, accent, fg, r.hovered());
                let r = r.on_hover_text(t("Tout cocher / tout décocher pour le commit"));
                if r.clicked() {
                    let all = picked != st.changes.len();
                    for c in &st.changes {
                        self.dev.commit_pick.insert(c.path.clone(), all);
                    }
                }
                let text = if picked == st.changes.len() { crate::i18n::tf("{} fichier(s)", &[&st.changes.len()]) } else { crate::i18n::tf("{} sur {} fichier(s)", &[&picked, &st.changes.len()]) };
                ui.label(egui::RichText::new(text).small().color(dim));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.menu_button(egui::RichText::new("⋯").strong(), |ui| {
                    ui.set_min_width(230.0);
                    let has_changes = !st.changes.is_empty();
                    let sync = st.sync.clone().unwrap_or_default();
                    let mut item = |ui: &mut egui::Ui, enabled: bool, label: &str, tip: &str, op: GitOp| {
                        if ui.add_enabled(enabled && !busy, egui::Button::new(label)).on_hover_text(tip).on_disabled_hover_text(tip).clicked() {
                            cmds.push(DevCmd::Git(op));
                            ui.close_menu();
                        }
                    };
                    item(ui, has_changes, t("Mettre de côté les changements"), t("git stash -u : l'arbre de travail redevient propre"), GitOp::StashPush);
                    let pop = if st.stash > 0 { crate::i18n::tf("Reprendre les changements mis de côté ({})", &[&st.stash]) } else { t("Reprendre les changements mis de côté").to_string() };
                    item(ui, st.stash > 0, &pop, "git stash pop", GitOp::StashPop);
                    ui.separator();
                    // Seulement un commit qui n'a pas encore été envoyé.
                    let unpushed = sync.has_commits && (sync.upstream.is_none() || sync.ahead > 0);
                    let tip = if unpushed { t("git reset --soft : le commit disparaît, ses changements restent") } else { t("Déjà envoyé : annuler réécrirait l'historique partagé") };
                    item(ui, unpushed, t("Annuler le dernier commit"), tip, GitOp::UndoCommit);
                    ui.separator();
                    if ui.button(t("Historique (graphe)…")).clicked() {
                        cmds.push(DevCmd::OpenHistory);
                        ui.close_menu();
                    }
                });
                let fetching = matches!(self.dev.git_op, Some((GitOp::Fetch, _)));
                if fetching {
                    ui.spinner();
                } else if st.sync.as_ref().is_some_and(|s| s.upstream.is_some() || s.remote.is_some())
                    && ui.add_enabled(!busy, egui::Button::new("↻").frame(false)).on_hover_text(t("Récupérer les infos du dépôt distant (git fetch) : rien ne change dans vos fichiers")).clicked()
                {
                    cmds.push(DevCmd::Git(GitOp::Fetch));
                }
                if st.stash > 0 {
                    ui.label(egui::RichText::new(format!("⧉ {}", st.stash)).small().color(accent)).on_hover_text(crate::i18n::tf("{} changement(s) mis de côté (menu ⋯ pour les reprendre)", &[&st.stash]));
                }
                if !st.changes.is_empty() {
                    ui.label(egui::RichText::new(format!("-{tot_r}")).small().color(rgb(self.theme.ansi[1])));
                    ui.label(egui::RichText::new(format!("+{tot_a}")).small().color(rgb(self.theme.ansi[2])));
                }
            });
        });
        // Changement de branche refusé : des changements locaux seraient écrasés.
        if let Some(b) = self.dev.switch_blocked.clone() {
            let warn = rgb(self.theme.ansi[3]);
            egui::Frame::NONE.fill(warn.gamma_multiply(0.12)).corner_radius(6).inner_margin(6).show(ui, |ui| {
                ui.add(egui::Label::new(egui::RichText::new(crate::i18n::tf("Vos changements en cours empêchent de passer à « {} ».", &[&b])).small()).wrap());
                ui.horizontal(|ui| {
                    if ui.small_button(t("Les mettre de côté et changer")).on_hover_text(t("git stash -u, puis git switch : rien n'est perdu, « Reprendre » les ramène")).clicked() {
                        cmds.push(DevCmd::Git(GitOp::StashSwitch(b.clone())));
                        self.dev.switch_blocked = None;
                    }
                    if ui.small_button(t("Annuler")).clicked() {
                        self.dev.switch_blocked = None;
                    }
                });
            });
        }
    }

    /// Contenu du menu des branches.
    fn branch_menu(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<DevCmd>) {
        let fg = rgb(self.theme.foreground);
        let dim = fg.gamma_multiply(0.55);
        let green = rgb(self.theme.ansi[2]);
        let r = ui.add(egui::TextEdit::singleline(&mut self.dev.branch_filter).hint_text(t("Chercher ou nommer une nouvelle branche")).desired_width(f32::INFINITY));
        if !r.has_focus() && self.dev.branch_filter.is_empty() {
            r.request_focus();
        }
        let filter = self.dev.branch_filter.trim().to_string();
        let low = filter.to_lowercase();
        let shown: Vec<Branch> = self.dev.branches.iter().filter(|b| low.is_empty() || b.name.to_lowercase().contains(&low)).cloned().collect();
        let exact = self.dev.branches.iter().any(|b| !b.remote && b.name == filter);
        let mut chosen: Option<GitOp> = None;
        // Entrée : la première branche trouvée, sinon création.
        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            chosen = match shown.first() {
                Some(b) if !b.current => Some(if b.remote { GitOp::Track(b.name.clone()) } else { GitOp::Switch(b.name.clone()) }),
                Some(_) => None,
                None if !filter.is_empty() => Some(GitOp::Create(filter.clone())),
                None => None,
            };
        }
        if !filter.is_empty() && !exact {
            let valid = safe_ref(&filter);
            let label = crate::i18n::tf("＋ Créer la branche « {} »", &[&filter]);
            let tip = if valid { t("Depuis la position actuelle ; vos changements en cours la suivent") } else { t("Lettres, chiffres, / . _ - seulement") };
            if ui.add_enabled(valid, egui::Button::new(egui::RichText::new(label).color(green)).frame(false)).on_hover_text(tip).on_disabled_hover_text(tip).clicked() {
                chosen = Some(GitOp::Create(filter.clone()));
            }
        }
        if self.dev.branches_rx.is_some() && self.dev.branches.is_empty() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(egui::RichText::new(t("Lecture des branches…")).small().color(dim));
            });
        }
        // Hauteur selon le nombre de branches (le menu ne doit pas en cacher).
        let rows = shown.len() as f32 * 26.0 + if shown.iter().any(|b| b.remote) { 44.0 } else { 22.0 };
        egui::ScrollArea::vertical().max_height(320.0).min_scrolled_height(rows.min(320.0)).show(ui, |ui| {
            let header = |ui: &mut egui::Ui, text: &str| {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(text).small().strong().color(dim));
            };
            let (locals, remotes): (Vec<&Branch>, Vec<&Branch>) = shown.iter().partition(|b| !b.remote);
            if !locals.is_empty() {
                header(ui, t("BRANCHES"));
            }
            for b in locals {
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 24.0), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(rect, 4.0, fg.gamma_multiply(0.08));
                }
                let p = ui.painter();
                if b.current {
                    p.circle_filled(Pos2::new(rect.left() + 8.0, rect.center().y), 3.5, green);
                }
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                let ago = if b.when > 0 { fmt_ago(now.saturating_sub(b.when)) } else { String::new() };
                let right = [b.track.replace("ahead ", "↑").replace("behind ", "↓").replace(", ", " "), ago].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("  ·  ");
                let rg = p.layout_no_wrap(right, egui::FontId::proportional(11.0), dim);
                let rw = rg.size().x;
                p.galley(Pos2::new(rect.right() - 6.0 - rw, rect.center().y - rg.size().y / 2.0), rg, dim);
                let font = if b.current { egui::FontId::new(13.0, egui::FontFamily::Proportional) } else { egui::FontId::proportional(13.0) };
                let g = fit_text(ui, b.name.clone(), font, if b.current { fg } else { fg.gamma_multiply(0.9) }, rect.width() - 30.0 - rw);
                ui.painter().galley(Pos2::new(rect.left() + 18.0, rect.center().y - g.size().y / 2.0), g, fg);
                let tip = if b.current { t("Branche actuelle") } else { t("Passer sur cette branche (clic droit : autres actions)") };
                let resp = resp.on_hover_text(tip);
                if resp.clicked() && !b.current {
                    chosen = Some(GitOp::Switch(b.name.clone()));
                }
                if !b.current {
                    resp.context_menu(|ui| {
                        if ui.button(t("Passer sur cette branche")).clicked() {
                            chosen = Some(GitOp::Switch(b.name.clone()));
                            ui.close_menu();
                        }
                        if ui.button(t("Supprimer la branche")).on_hover_text(t("git branch -d : refusé si elle contient des commits non fusionnés")).clicked() {
                            chosen = Some(GitOp::Delete(b.name.clone()));
                            ui.close_menu();
                        }
                    });
                }
            }
            if !remotes.is_empty() {
                header(ui, t("SUR LE DÉPÔT DISTANT"));
            }
            for b in remotes.iter().take(60) {
                let r = ui.add(egui::Button::new(egui::RichText::new(&b.name).color(fg.gamma_multiply(0.8))).frame(false)).on_hover_text(crate::i18n::tf("Créer la branche locale « {} » qui la suit, et passer dessus", &[&local_name(&b.name)]));
                if r.clicked() {
                    chosen = Some(GitOp::Track(b.name.clone()));
                }
            }
        });
        if let Some(op) = chosen {
            cmds.push(DevCmd::Git(op));
            ui.memory_mut(|m| m.close_popup());
        }
    }

    /// Zone de commit : message (compteur de la première ligne), options, bouton.
    pub(super) fn render_commit_box(&mut self, ui: &mut egui::Ui, st: &GitStatus, cmds: &mut Vec<DevCmd>) {
        let fg = rgb(self.theme.foreground);
        let dim = fg.gamma_multiply(0.55);
        let accent = rgb(self.theme.cursor);
        let yellow = rgb(self.theme.ansi[3]);
        let red = rgb(self.theme.ansi[1]);
        let picked = st.changes.iter().filter(|c| self.dev.commit_included(c)).count();
        let sync = st.sync.clone().unwrap_or_default();
        let can_amend = sync.has_commits && (sync.upstream.is_none() || sync.ahead > 0);
        if !can_amend {
            self.dev.commit_amend = false;
        }
        let what = if self.dev.commit_amend {
            crate::i18n::tf("Remplace le dernier commit (pas encore envoyé) · {} fichier(s) ajouté(s)", &[&picked])
        } else if picked == st.changes.len() {
            crate::i18n::tf("tous les changements ({})", &[&st.changes.len()])
        } else {
            crate::i18n::tf("{} fichier(s) sur {}", &[&picked, &st.changes.len()])
        };
        // Fichiers sensibles décochés d'office : on dit pourquoi.
        let secrets: Vec<&str> = st.changes.iter().filter(|c| c.code == '?' && looks_secret(&c.path) && !self.dev.commit_pick.contains_key(&c.path)).map(|c| c.path.as_str()).collect();
        let card = egui::Frame::NONE.fill(fg.gamma_multiply(0.045)).stroke(Stroke::new(1.0_f32, fg.gamma_multiply(0.10))).corner_radius(8).inner_margin(egui::Margin::same(8));
        card.show(ui, |ui| {
            ui.set_width(ui.available_width());
            let r = ui.add(
                egui::TextEdit::multiline(&mut self.dev.commit_msg)
                    .id(Id::new("dev_commit_msg"))
                    .hint_text(t("Résumé des changements\n\nDétails (facultatif)"))
                    .frame(false)
                    .desired_rows(3)
                    .desired_width(f32::INFINITY),
            );
            if r.has_focus() && ui.input(|i| i.key_pressed(Key::Enter) && (i.modifiers.ctrl || i.modifiers.command)) {
                self.dev.commit_msg = self.dev.commit_msg.trim_end().to_string();
                cmds.push(DevCmd::Commit(false));
            }
            ui.add_space(2.0);
            ui.separator();
            ui.horizontal(|ui| {
                // Longueur de la première ligne (≤ 50 conseillé, 72 au plus).
                let subject = self.dev.commit_msg.lines().next().unwrap_or("").chars().count();
                if subject > 0 {
                    let c = if subject > SUBJECT_HARD { red } else if subject > SUBJECT_SOFT { yellow } else { dim };
                    ui.label(egui::RichText::new(subject.to_string()).small().monospace().color(c)).on_hover_text(t("Première ligne : 50 caractères conseillés, 72 au plus"));
                }
                let writing = self.dev.commit_ai.is_some();
                let ai_tip = crate::i18n::tf("Rédiger le message avec l'assistant IA ({})", &[&self.config.ai_provider.label()]);
                if writing {
                    ui.spinner();
                } else if ui.add(egui::Button::new("✨").frame(false)).on_hover_text(ai_tip).clicked() {
                    cmds.push(DevCmd::AiCommitMsg(st.root.clone()));
                }
                let amend_tip = if can_amend { t("Modifier le dernier commit (message et contenu) au lieu d'en créer un") } else { t("Seulement un commit pas encore envoyé") };
                let was = self.dev.commit_amend;
                ui.add_enabled_ui(can_amend, |ui| {
                    ui.toggle_value(&mut self.dev.commit_amend, egui::RichText::new(t("Modifier le dernier")).small()).on_hover_text(amend_tip).on_disabled_hover_text(amend_tip);
                });
                if self.dev.commit_amend && !was && self.dev.commit_msg.trim().is_empty() {
                    cmds.push(DevCmd::Git(GitOp::LastMessage));
                }
                // Bouton principal à droite, avec « Commit et pousser » dans son menu.
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let busy = self.dev.commit_rx.is_some();
                    let enabled = !busy && !self.dev.commit_msg.trim().is_empty() && (picked > 0 || self.dev.commit_amend);
                    let can_push = sync.push_args().is_some();
                    ui.add_enabled_ui(enabled && can_push, |ui| {
                        ui.menu_button("▾", |ui| {
                            if ui.button(t("Commit et pousser")).clicked() {
                                cmds.push(DevCmd::Commit(true));
                                ui.close_menu();
                            }
                        });
                    });
                    let label = if busy {
                        t("Commit…").to_string()
                    } else if self.dev.commit_amend {
                        t("✓ Modifier le commit").to_string()
                    } else {
                        t("✓ Commit").to_string()
                    };
                    let btn = egui::Button::new(egui::RichText::new(label).strong().color(if enabled { rgb(self.theme.background) } else { dim })).fill(if enabled { accent } else { fg.gamma_multiply(0.08) }).corner_radius(6).min_size(Vec2::new(96.0, 26.0));
                    if ui.add_enabled(enabled, btn).on_hover_text(crate::i18n::tf("Commit : {} (Ctrl+Entrée)", &[&what])).on_disabled_hover_text(if picked == 0 && !self.dev.commit_amend { t("Cochez au moins un fichier") } else { t("Écrivez d'abord un message de commit") }).clicked() {
                        cmds.push(DevCmd::Commit(false));
                    }
                });
            });
            ui.label(egui::RichText::new(&what).small().color(dim));
            if !secrets.is_empty() {
                ui.add(egui::Label::new(egui::RichText::new(crate::i18n::tf("⚠ Décoché par sécurité (fichier sensible) : {}", &[&secrets.join(", ")])).small().color(yellow)).wrap());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branches_parsing() {
        let text = "refs/heads/main\0*\x001700000000\0[ahead 1]\nrefs/heads/feat/x\0 \x001690000000\0\nrefs/remotes/origin/HEAD\0 \x001700000000\0\nrefs/remotes/origin/main\0 \x001700000000\0\nrefs/remotes/origin/old\0 \x001600000000\0\n";
        let b = parse_branches(text);
        assert_eq!(b.iter().map(|b| (b.name.as_str(), b.remote, b.current)).collect::<Vec<_>>(), vec![("main", false, true), ("feat/x", false, false), ("origin/old", true, false)]);
        assert_eq!((b[0].track.as_str(), b[0].when), ("ahead 1", 1_700_000_000));
        assert_eq!(local_name("origin/feat/y"), "feat/y");
        assert!(blocked_by_changes("error: Your local changes to the following files would be overwritten by checkout:\n\ta.txt\nPlease commit your changes or stash them before you switch branches."));
    }

    #[test]
    fn branch_ops() {
        let dir = std::env::temp_dir().join(format!("novaterm-branch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| assert!(git_cmd(&dir).args(args).output().unwrap().status.success(), "{args:?}");
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "core.autocrlf", "false"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(dir.join("a.txt"), "1\n").unwrap();
        git(&["add", "a.txt"]);
        git(&["commit", "-q", "-m", "un"]);
        let op = |o: GitOp| spawn_op(dir.clone(), o).recv().unwrap();
        assert!(op(GitOp::Create("feat".into())).is_ok());
        std::fs::write(dir.join("a.txt"), "2\n").unwrap();
        git(&["commit", "-q", "-am", "deux"]);
        // Changement local qui serait écrasé : refusé, puis mis de côté et changé.
        std::fs::write(dir.join("a.txt"), "3\n").unwrap();
        let e = op(GitOp::Switch("main".into())).unwrap_err();
        assert!(blocked_by_changes(&e), "{e}");
        assert!(op(GitOp::StashSwitch("main".into())).is_ok());
        assert_eq!(stash_count(&dir), 1);
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "1\n");
        // Branche non fusionnée : git refuse de la supprimer.
        assert!(op(GitOp::Delete("feat".into())).is_err());
        assert!(op(GitOp::Switch("-x".into())).is_err());
        // Annuler le dernier commit : son message revient, ses changements restent.
        assert!(op(GitOp::Switch("feat".into())).is_ok());
        assert_eq!(op(GitOp::UndoCommit).unwrap(), "deux");
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "2\n");
        assert!(op(GitOp::UndoCommit).is_err(), "premier commit");
        let list = spawn_branches(dir.clone()).recv().unwrap();
        assert!(list.iter().any(|b| b.name == "feat" && b.current));
        let _ = std::fs::remove_dir_all(dir);
    }
}
