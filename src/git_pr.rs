//! Mode développeur : pull requests (GitHub via `gh`, sinon page web de comparaison).
//!
//! Création depuis une fenêtre (titre, description, branche cible, brouillon), avec
//! rédaction possible par l'assistant IA ; statut de la PR de la branche courante
//! (vérifications CI, revue) relu de temps en temps.

use super::*;

/// État de la PR de la branche courante.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct PrInfo {
    pub number: u64,
    pub url: String,
    pub state: String,
    pub draft: bool,
    pub review: String,
    pub passed: usize,
    pub failed: usize,
    pub pending: usize,
}

/// Lecture de `gh pr view --json number,url,state,isDraft,reviewDecision,statusCheckRollup`.
pub(super) fn parse_pr(json: &str) -> Option<PrInfo> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let mut p = PrInfo {
        number: v.get("number")?.as_u64()?,
        url: v.get("url")?.as_str()?.to_string(),
        state: v.get("state").and_then(|s| s.as_str()).unwrap_or("").to_string(),
        draft: v.get("isDraft").and_then(|s| s.as_bool()).unwrap_or(false),
        review: v.get("reviewDecision").and_then(|s| s.as_str()).unwrap_or("").to_string(),
        ..Default::default()
    };
    for c in v.get("statusCheckRollup").and_then(|c| c.as_array()).into_iter().flatten() {
        // CheckRun : status + conclusion ; StatusContext : state.
        let concl = c.get("conclusion").and_then(|s| s.as_str()).unwrap_or("");
        let state = c.get("state").and_then(|s| s.as_str()).unwrap_or("");
        let status = c.get("status").and_then(|s| s.as_str()).unwrap_or("");
        match (status, concl, state) {
            (_, "SUCCESS" | "NEUTRAL" | "SKIPPED", _) | (_, _, "SUCCESS") => p.passed += 1,
            (_, "FAILURE" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE", _) | (_, _, "FAILURE" | "ERROR") => p.failed += 1,
            _ => p.pending += 1,
        }
    }
    Some(p)
}

/// Adresse web d'un dépôt distant : (hôte, propriétaire/dépôt), pour GitHub et GitLab.
pub(super) fn web_repo(url: &str) -> Option<(String, String)> {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    let no_user = |r: &str| r.split_once('@').map(|x| x.1.to_string()).unwrap_or_else(|| r.to_string());
    let rest = if let Some(r) = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")) {
        no_user(r)
    } else if let Some(r) = url.strip_prefix("ssh://") {
        // ssh://git@hôte[:port]/chemin
        let r = no_user(r);
        let (host, path) = r.split_once('/')?;
        format!("{}/{path}", host.split(':').next().unwrap_or(host))
    } else if url.contains('@') && url.contains(':') && !url.contains("://") {
        // git@hôte:chemin
        no_user(url).replacen(':', "/", 1)
    } else {
        return None;
    };
    let (host, path) = rest.split_once('/')?;
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c));
    (ok(host) && ok(path) && path.contains('/') && !path.contains("..")).then(|| (host.to_string(), path.to_string()))
}

/// Page web « nouvelle PR » (GitHub) ou « nouvelle MR » (GitLab).
pub(super) fn compare_url(remote: &str, base: &str, branch: &str) -> Option<String> {
    let (host, path) = web_repo(remote)?;
    if !safe_ref(base) || !safe_ref(branch) {
        return None;
    }
    if host.contains("gitlab") {
        Some(format!("https://{host}/{path}/-/merge_requests/new?merge_request%5Bsource_branch%5D={branch}&merge_request%5Btarget_branch%5D={base}"))
    } else {
        Some(format!("https://{host}/{path}/compare/{base}...{branch}?expand=1"))
    }
}

fn gh_cmd(root: &Path) -> std::process::Command {
    let mut c = platform::hidden_command("gh");
    c.current_dir(root).env("GH_PROMPT_DISABLED", "1").env("GH_NO_UPDATE_NOTIFIER", "1").env("NO_COLOR", "1").stdin(std::process::Stdio::null());
    c
}

/// Branche par défaut du dépôt distant (main, master…).
fn default_branch(root: &Path, remote: &str) -> String {
    let get = |args: &[&str]| git_cmd(root).args(args).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    if let Some(r) = get(&["symbolic-ref", "--short", &format!("refs/remotes/{remote}/HEAD")]) {
        if let Some((_, b)) = r.split_once('/') {
            return b.to_string();
        }
    }
    for b in ["main", "master", "develop"] {
        if get(&["rev-parse", "--verify", "-q", &format!("refs/remotes/{remote}/{b}")]).is_some() {
            return b.to_string();
        }
    }
    "main".into()
}

/// Fenêtre « Créer une pull request ».
pub(super) struct PrDialog {
    root: PathBuf,
    branch: String,
    base: String,
    bases: Vec<String>,
    title: String,
    body: String,
    draft: bool,
    /// Commits et fichiers de la branche (contexte pour l'IA et aperçu).
    context: String,
    ai: Option<crate::ai::Job>,
    ai_text: String,
    rx: Option<Receiver<Result<String, String>>>,
    error: Option<String>,
    remote_url: String,
}

/// Statut de la PR de la branche courante (relu toutes les minutes).
#[derive(Default)]
pub(super) struct PrWatch {
    key: Option<(PathBuf, String)>,
    pub at: f64,
    rx: Option<Receiver<Option<PrInfo>>>,
    pub info: Option<PrInfo>,
}

impl NovaApp {
    pub(super) fn has_gh(&mut self) -> bool {
        *self.dev.gh.get_or_insert_with(|| platform::which("gh").is_some())
    }

    /// Relit le statut de la PR de `branch` (au plus une fois par minute).
    pub(super) fn dev_pr_poll(&mut self, time: f64, root: &Path, branch: &str, force: bool) {
        if !self.config.dev_pr_status || !self.has_gh() {
            return;
        }
        let w = &mut self.dev.pr;
        if let Some(rx) = &w.rx {
            if let Ok(info) = rx.try_recv() {
                w.info = info;
                w.rx = None;
            }
        }
        let key = (root.to_path_buf(), branch.to_string());
        let changed = w.key.as_ref() != Some(&key);
        if changed {
            w.info = None;
        }
        if w.rx.is_none() && (changed || force || time - w.at > 60.0) && safe_ref(branch) {
            w.key = Some(key);
            w.at = time;
            let (tx, rx) = mpsc::channel();
            let (root, branch) = (root.to_path_buf(), branch.to_string());
            std::thread::spawn(move || {
                let o = gh_cmd(&root).args(["pr", "view", &branch, "--json", "number,url,state,isDraft,reviewDecision,statusCheckRollup"]).output();
                let info = o.ok().filter(|o| o.status.success()).and_then(|o| parse_pr(&String::from_utf8_lossy(&o.stdout)));
                let _ = tx.send(info);
            });
            w.rx = Some(rx);
        }
    }

    /// Ouvre la fenêtre de création (ou la page web si `gh` n'est pas installé).
    pub(super) fn dev_open_pr(&mut self, root: PathBuf, sync: SyncInfo) {
        let remote = sync.upstream.as_deref().and_then(|u| u.split_once('/')).map(|(r, _)| r.to_string()).or(sync.remote.clone()).unwrap_or_else(|| "origin".into());
        let get = |args: &[&str]| git_cmd(&root).args(args).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
        let remote_url = get(&["remote", "get-url", &remote]).unwrap_or_default();
        let base = default_branch(&root, &remote);
        if !self.has_gh() {
            match compare_url(&remote_url, &base, &sync.branch) {
                Some(url) => {
                    open_external(&url);
                    self.toast(t("Page de création ouverte dans le navigateur (installez « gh » pour créer la PR depuis NovaTerm)"));
                }
                None => self.toast(t("Dépôt distant non reconnu : installez « gh » (GitHub CLI) pour créer une PR")),
            }
            return;
        }
        let range = format!("{remote}/{base}..HEAD");
        let log = get(&["log", "--no-color", "--format=- %s%n%b", &range]).unwrap_or_default();
        let stat = get(&["diff", "--stat", "--no-color", &format!("{remote}/{base}...HEAD")]).unwrap_or_default();
        let subjects: Vec<String> = get(&["log", "--format=%s", &range]).unwrap_or_default().lines().map(String::from).collect();
        // Proposition sans IA : un seul commit → son titre ; sinon le nom de la branche.
        let title = if subjects.len() == 1 { subjects[0].clone() } else { sync.branch.rsplit('/').next().unwrap_or(&sync.branch).replace(['-', '_'], " ") };
        let body = if subjects.len() > 1 { subjects.iter().rev().map(|s| format!("- {s}")).collect::<Vec<_>>().join("\n") } else { String::new() };
        let mut bases: Vec<String> = get(&["for-each-ref", "--format=%(refname:short)", &format!("refs/remotes/{remote}")])
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once('/').map(|x| x.1.to_string()))
            .filter(|b| b != "HEAD" && *b != sync.branch && safe_ref(b))
            .collect();
        if !bases.contains(&base) {
            bases.insert(0, base.clone());
        }
        let mut context = format!("Branch: {}\nBase: {base}\n\nCommits:\n{log}\n\nFiles:\n{stat}", sync.branch);
        if context.len() > 12_000 {
            let cut = (12_000..context.len()).find(|i| context.is_char_boundary(*i)).unwrap_or(context.len());
            context.truncate(cut);
        }
        self.dev.pr_dialog = Some(PrDialog {
            root,
            branch: sync.branch.clone(),
            base,
            bases,
            title,
            body,
            draft: false,
            context,
            ai: None,
            ai_text: String::new(),
            rx: None,
            error: None,
            remote_url,
        });
    }

    pub(super) fn render_pr_dialog(&mut self, ctx: &egui::Context) {
        let ai_ready = self.config.ai_provider.label().to_string();
        let mask = self.config.ai_mask_secrets;
        let Some(d) = self.dev.pr_dialog.as_mut() else { return };
        // Rédaction par l'IA : « Titre » sur la première ligne, la description ensuite.
        if let Some(job) = &d.ai {
            let mut end = None;
            while let Ok(ev) = job.rx.try_recv() {
                match ev {
                    crate::ai::Event::Chunk(c) => d.ai_text.push_str(&c),
                    crate::ai::Event::Done => end = Some(None),
                    crate::ai::Event::Error(e) => end = Some(Some(e)),
                }
            }
            let text = crate::ai::strip_fences(&d.ai_text);
            let mut lines = text.lines();
            if let Some(first) = lines.next() {
                d.title = first.trim().trim_start_matches('#').trim().to_string();
                d.body = lines.collect::<Vec<_>>().join("\n").trim().to_string();
            }
            match end {
                Some(Some(e)) => {
                    d.ai = None;
                    d.error = Some(e);
                }
                Some(None) => d.ai = None,
                None => ctx.request_repaint_after(Duration::from_millis(50)),
            }
        }
        let mut created = None;
        if let Some(rx) = &d.rx {
            match rx.try_recv() {
                Ok(Ok(out)) => {
                    d.rx = None;
                    created = Some(out.lines().rev().find(|l| l.starts_with("https://")).unwrap_or("").to_string());
                }
                Ok(Err(e)) => {
                    d.rx = None;
                    d.error = Some(e);
                }
                Err(_) => ctx.request_repaint_after(Duration::from_millis(100)),
            }
        }
        let mut open = true;
        let mut start_ai = false;
        let mut submit = false;
        let busy = d.rx.is_some();
        egui::Window::new(crate::i18n::tf("Nouvelle pull request — {}", &[&d.branch]))
            .id(Id::new("dev_pr"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(560.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(crate::i18n::tf("{} →", &[&d.branch]));
                    egui::ComboBox::from_id_salt("pr_base").selected_text(&d.base).show_ui(ui, |ui| {
                        for b in &d.bases {
                            ui.selectable_value(&mut d.base, b.clone(), b);
                        }
                    });
                    ui.checkbox(&mut d.draft, t("Brouillon"));
                });
                ui.add_space(4.0);
                ui.add(egui::TextEdit::singleline(&mut d.title).hint_text(t("Titre")).desired_width(f32::INFINITY));
                ui.add(egui::TextEdit::multiline(&mut d.body).hint_text(t("Description (Markdown)")).desired_rows(10).desired_width(f32::INFINITY));
                ui.horizontal(|ui| {
                    if d.ai.is_some() {
                        ui.spinner();
                        ui.label(t("Rédaction…"));
                    } else if ui.button(crate::i18n::tf("✨ Rédiger avec l'IA ({})", &[&ai_ready])).on_hover_text(t("Envoie la liste des commits et des fichiers modifiés (pas le code) à l'assistant IA")).clicked() {
                        start_ai = true;
                    }
                });
                egui::CollapsingHeader::new(t("Ce qui serait envoyé à l'IA")).id_salt("pr_ctx").show(ui, |ui| {
                    egui::ScrollArea::vertical().max_height(140.0).show(ui, |ui| {
                        ui.label(egui::RichText::new(&d.context).monospace().small());
                    });
                });
                if let Some(e) = &d.error {
                    ui.colored_label(egui::Color32::from_rgb(220, 90, 90), truncate(e, 400));
                }
                ui.separator();
                ui.horizontal(|ui| {
                    let ok = !d.title.trim().is_empty() && !busy && d.ai.is_none();
                    if ui.add_enabled(ok, egui::Button::new(if busy { t("Création…") } else { t("Créer la pull request") })).on_hover_text(t("gh pr create : la PR sera visible par tous ceux qui ont accès au dépôt")).clicked() {
                        submit = true;
                    }
                    if busy {
                        ui.spinner();
                    }
                    if let Some(url) = compare_url(&d.remote_url, &d.base, &d.branch) {
                        if ui.small_button(t("Ouvrir dans le navigateur")).clicked() {
                            open_external(&url);
                        }
                    }
                });
            });
        if start_ai {
            if !self.ai_ready() {
                return;
            }
            let Some(d) = self.dev.pr_dialog.as_mut() else { return };
            let context = if mask { crate::ai::mask_secrets(&d.context).0 } else { d.context.clone() };
            let ep = crate::ai::Endpoint::new(self.config.ai_provider, &self.config.ai_base_url, &self.config.ai_model);
            let actx = crate::ai::Context { shell: String::new(), cwd: Some(d.root.display().to_string()) };
            let system = crate::ai::system_prompt(&actx, crate::i18n::is_english());
            let lang = if crate::i18n::is_english() { "English" } else { "French" };
            let msg = crate::ai::Message {
                role: crate::ai::Role::User,
                content: format!(
                    "Write a pull request for this branch, in {lang}. First line: the title only (max 70 characters, no prefix, no quotes). \
Then a blank line, then a short description in Markdown: what changes and why, as a few bullet points, and how to test if obvious. \
Answer with the title and description ONLY.\n\n{context}"
                ),
            };
            let repaint = self.ctx.clone();
            d.ai_text.clear();
            d.error = None;
            d.ai = Some(crate::ai::start(ep, system, vec![msg], move || repaint.request_repaint()));
        }
        if submit {
            let Some(d) = self.dev.pr_dialog.as_mut() else { return };
            if safe_ref(&d.base) && safe_ref(&d.branch) {
                let mut args = vec!["pr".to_string(), "create".into(), "--base".into(), d.base.clone(), "--head".into(), d.branch.clone(), format!("--title={}", d.title.trim()), format!("--body={}", d.body)];
                if d.draft {
                    args.push("--draft".into());
                }
                let (tx, rx) = mpsc::channel();
                let root = d.root.clone();
                std::thread::spawn(move || {
                    let res = gh_cmd(&root).args(&args).output().map_err(|_| t("gh est introuvable").to_string()).and_then(|o| {
                        let out = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
                        if o.status.success() {
                            Ok(out)
                        } else {
                            Err(out.trim().to_string())
                        }
                    });
                    let _ = tx.send(res);
                });
                d.error = None;
                d.rx = Some(rx);
            }
        }
        if let Some(url) = created {
            self.dev.pr_dialog = None;
            self.dev.pr.at = -1000.0;
            self.toast(crate::i18n::tf("Pull request créée : {}", &[&url]));
            if !url.is_empty() {
                open_external(&url);
            }
            return;
        }
        if !open {
            if let Some(job) = self.dev.pr_dialog.as_ref().and_then(|d| d.ai.as_ref()) {
                job.cancel();
            }
            self.dev.pr_dialog = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remotes() {
        let gh = Some(("github.com".to_string(), "me/app".to_string()));
        assert_eq!(web_repo("git@github.com:me/app.git"), gh);
        assert_eq!(web_repo("https://github.com/me/app"), gh);
        assert_eq!(web_repo("https://user@github.com/me/app.git/"), gh);
        assert_eq!(web_repo("ssh://git@github.com/me/app.git"), gh);
        assert_eq!(web_repo("/srv/git/app.git"), None);
        assert_eq!(compare_url("git@github.com:me/app.git", "main", "feat/x").unwrap(), "https://github.com/me/app/compare/main...feat/x?expand=1");
        assert!(compare_url("git@gitlab.com:g/app.git", "main", "f").unwrap().contains("/-/merge_requests/new?"));
        assert!(compare_url("git@github.com:me/app.git", "main", "-x").is_none());
    }

    #[test]
    fn pr_json() {
        let j = r#"{"number":12,"url":"https://github.com/me/app/pull/12","state":"OPEN","isDraft":false,"reviewDecision":"REVIEW_REQUIRED",
            "statusCheckRollup":[{"status":"COMPLETED","conclusion":"SUCCESS"},{"status":"IN_PROGRESS","conclusion":""},{"state":"FAILURE"}]}"#;
        let p = parse_pr(j).unwrap();
        assert_eq!((p.number, p.passed, p.pending, p.failed), (12, 1, 1, 1));
        assert!(parse_pr("{}").is_none());
    }
}
