//! Mode développeur : espace de travail d'un projet (`.novaterm.toml`).

use super::*;
use crate::project_file::{fingerprint, template, ProjectFile, FILE_NAME};

/// Fichier de projet lu pour un dossier (relu toutes les quelques secondes).
pub(super) struct ProjectCache {
    pub root: PathBuf,
    at: f64,
    /// None : pas de fichier ; Some(Err) : fichier illisible ou refusé.
    pub file: Option<Result<(ProjectFile, String), String>>,
}

impl NovaApp {
    /// Fichier de projet du Space actif (lu au plus toutes les 3 s).
    pub(super) fn dev_project(&mut self, root: &Path, time: f64) -> Option<&Result<(ProjectFile, String), String>> {
        if !self.config.dev_project_file {
            return None;
        }
        let stale = self.dev.project.as_ref().is_none_or(|p| p.root != root || time - p.at > 3.0);
        if stale {
            let path = root.join(FILE_NAME);
            let file = match std::fs::metadata(&path) {
                Ok(m) if m.len() > 256 * 1024 => Some(Err(t("Fichier trop gros").to_string())),
                Ok(_) => Some(std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|text| ProjectFile::parse(&text).map(|f| (f, fingerprint(root, &text))))),
                Err(_) => None,
            };
            self.dev.project = Some(ProjectCache { root: root.to_path_buf(), at: time, file });
        }
        self.dev.project.as_ref().and_then(|p| p.file.as_ref())
    }

    /// Ouvre l'espace de travail : directement si ce fichier (inchangé) a déjà été
    /// accepté, sinon après confirmation.
    pub(super) fn dev_open_workspace(&mut self, root: PathBuf) {
        let time = self.ctx.input(|i| i.time);
        self.dev.project = None;
        let Some(res) = self.dev_project(&root, time).cloned() else {
            self.toast(t("Ce projet n'a pas de fichier .novaterm.toml"));
            return;
        };
        match res {
            Err(e) => self.toast(crate::i18n::tf(".novaterm.toml refusé : {}", &[&e])),
            Ok((f, fp)) => {
                if self.config.trusted_projects.contains(&fp) {
                    self.dev_launch_workspace(&root, &f);
                } else {
                    self.ask_confirm(ConfirmKind::Workspace(root, f.summary(), fp), Vec::new());
                }
            }
        }
    }

    /// Après confirmation : la confiance est retenue tant que le fichier ne change pas.
    pub(in crate::app) fn dev_trust_workspace(&mut self, root: PathBuf, fp: String) {
        if !self.config.trusted_projects.contains(&fp) {
            self.config.trusted_projects.push(fp.clone());
            // Pas d'accumulation sans fin : les plus anciennes confiances partent.
            let n = self.config.trusted_projects.len();
            if n > 200 {
                self.config.trusted_projects.drain(..n - 200);
            }
            self.config_dirty = true;
        }
        let time = self.ctx.input(|i| i.time);
        self.dev.project = None;
        // Le fichier doit être encore celui qui a été montré.
        match self.dev_project(&root, time).cloned() {
            Some(Ok((f, now))) if now == fp => self.dev_launch_workspace(&root, &f),
            _ => self.toast(t(".novaterm.toml a changé entre-temps : rien n'a été lancé")),
        }
    }

    fn dev_launch_workspace(&mut self, root: &Path, f: &ProjectFile) {
        // Double clic, double confirmation : un seul lancement.
        let now = self.ctx.input(|i| i.time);
        if self.dev.ws_launched.as_ref().is_some_and(|(r, at)| r == root && now - at < 3.0) {
            return;
        }
        self.dev.ws_launched = Some((root.to_path_buf(), now));
        let env: Vec<(String, String)> = f.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let first = self.tabs.len();
        for tab in &f.tabs {
            let mut ids = Vec::new();
            for p in &tab.panes {
                let dir = p.cwd().and_then(|c| crate::project_file::inside(root, c)).filter(|d| d.is_dir()).unwrap_or_else(|| root.to_path_buf());
                if let Some(id) = self.spawn_pane_env(Some(dir.clone()), &env) {
                    self.dev.pane_space.insert(id, space_of(&dir));
                    if let (Some(cmd), Some(pane)) = (p.command(), self.panes.get_mut(&id)) {
                        pane.write_input(format!("{cmd}\r").as_bytes());
                    }
                    ids.push(id);
                }
            }
            if ids.is_empty() {
                if let Some(id) = self.spawn_pane_env(Some(root.to_path_buf()), &env) {
                    self.dev.pane_space.insert(id, space_of(root));
                    ids.push(id);
                }
            }
            let Some(&focus) = ids.first() else { continue };
            let dir = if tab.layout.as_deref() == Some("rows") { Dir::Vertical } else { Dir::Horizontal };
            // Panneaux répartis à parts égales : chaque division garde 1/n pour la gauche.
            let mut tree = SplitTree::Leaf(*ids.last().unwrap_or(&focus));
            for (k, id) in ids.iter().rev().skip(1).enumerate() {
                tree = SplitTree::Split { dir, ratio: 1.0 / (k as f32 + 2.0), left: Box::new(SplitTree::Leaf(*id)), right: Box::new(tree) };
            }
            let mut t = Tab::new(focus);
            t.tree = tree;
            t.title = tab.title.clone().filter(|s| !s.trim().is_empty());
            self.tabs.push(t);
        }
        for bin in &f.agents {
            if platform::which(bin).is_none() {
                self.toast(crate::i18n::tf("Agent « {} » introuvable sur cet ordinateur", &[bin]));
                continue;
            }
            if let Some(id) = self.spawn_pane_env(Some(root.to_path_buf()), &env) {
                self.dev.pane_space.insert(id, space_of(root));
                if let Some(p) = self.panes.get_mut(&id) {
                    p.write_input(format!("{bin}\r").as_bytes());
                }
                let mut t = Tab::new(id);
                t.title = Some(format!("◆ {}", self.agent_name(bin)));
                self.tabs.push(t);
            }
        }
        if self.tabs.len() > first {
            self.active = first;
            let name = f.name.clone().unwrap_or_else(|| display_name(root));
            self.toast(crate::i18n::tf("Espace de travail « {} » ouvert", &[&name]));
        }
    }

    /// Crée un `.novaterm.toml` modèle (jamais par-dessus un fichier existant) et l'ouvre.
    pub(super) fn dev_create_project_file(&mut self, root: PathBuf) {
        let path = root.join(FILE_NAME);
        if path.exists() {
            self.dev_navigate(Some(path));
            return;
        }
        let tasks: Vec<(String, String)> = crate::tasks::detect(&root).into_iter().map(|t| (t.name, t.command)).collect();
        let text = template(&display_name(&root), &tasks);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path).and_then(|mut f| std::io::Write::write_all(&mut f, text.as_bytes())) {
            Ok(()) => {
                // Écrit par vous, depuis NovaTerm : déjà digne de confiance.
                let fp = fingerprint(&root, &text);
                if !self.config.trusted_projects.contains(&fp) {
                    self.config.trusted_projects.push(fp);
                    self.config_dirty = true;
                }
                self.dev.project = None;
                self.config.dev_right = true;
                self.dev_navigate(Some(path));
                self.toast(t(".novaterm.toml créé : décrivez vos onglets, commandes et agents"));
            }
            Err(e) => self.toast(e.to_string()),
        }
    }

    /// Tâches du fichier de projet (menu ▶ et palette).
    pub(super) fn dev_project_tasks(&mut self, root: &Path, time: f64) -> Vec<crate::tasks::Task> {
        match self.dev_project(root, time) {
            Some(Ok((f, _))) => f.tasks.iter().map(|(n, c)| crate::tasks::Task { name: n.clone(), command: c.clone(), source: FILE_NAME }).collect(),
            _ => Vec::new(),
        }
    }
}
