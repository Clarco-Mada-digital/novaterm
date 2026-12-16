//! Mode développeur : historique git en graphe interactif, branches et remises (stash).
//!
//! Lecture en arrière-plan (`git log`, `for-each-ref`, `stash list`) ; les actions
//! qui réécrivent l'historique (revert, cherry-pick, checkout détaché) s'ouvrent
//! dans un terminal pour que l'utilisateur voie et contrôle ce qui se passe.

use super::*;

/// Nombre de commits lus d'abord (puis « Plus de commits »).
const PAGE: usize = 400;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum RefKind {
    Head,
    Local,
    Remote,
    Tag,
}

#[derive(Clone, Debug)]
pub(super) struct Commit {
    pub hash: String,
    pub parents: Vec<String>,
    pub author: String,
    pub time: i64,
    pub refs: Vec<(RefKind, String)>,
    pub subject: String,
}

/// Une ligne du graphe : colonne du commit et voies avant / après lui.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Row {
    pub col: usize,
    pub before: Vec<Option<usize>>,
    pub after: Vec<Option<usize>>,
}

#[derive(Default)]
pub(super) struct Graph {
    pub commits: Vec<Commit>,
    pub rows: Vec<Row>,
    /// Identifiant (index) de chaque empreinte rencontrée.
    pub ids: HashMap<String, usize>,
    pub lanes: usize,
    pub head: Option<String>,
    pub more: bool,
}

#[derive(Clone, Debug)]
pub(super) struct Branch {
    pub name: String,
    pub remote: bool,
    pub current: bool,
}

#[derive(Clone, Debug)]
pub(super) struct Stash {
    pub name: String,
    pub message: String,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Detail {
    pub hash: String,
    pub author: String,
    pub email: String,
    pub time: i64,
    pub message: String,
    /// (code A/M/D/R…, chemin, ajouts, suppressions)
    pub files: Vec<(char, String, usize, usize)>,
}

pub(super) struct Loaded {
    pub graph: Graph,
    pub branches: Vec<Branch>,
    pub stashes: Vec<Stash>,
}

/// Fenêtre « Historique » ouverte sur un dépôt.
pub(super) struct History {
    pub root: PathBuf,
    rx: Option<Receiver<Result<Loaded, String>>>,
    data: Option<Loaded>,
    error: Option<String>,
    limit: usize,
    selected: Option<String>,
    detail_rx: Option<Receiver<Result<Detail, String>>>,
    detail: Option<Detail>,
    file_rx: Option<Receiver<(String, Vec<DiffLine>)>>,
    file: Option<(String, Vec<DiffLine>)>,
    filter: String,
    op_rx: Option<Receiver<Result<String, String>>>,
    new_branch: String,
    scroll_to: Option<usize>,
}

impl History {
    pub fn new(root: PathBuf, all: bool) -> Self {
        let mut h = History {
            root,
            rx: None,
            data: None,
            error: None,
            limit: PAGE,
            selected: None,
            detail_rx: None,
            detail: None,
            file_rx: None,
            file: None,
            filter: String::new(),
            op_rx: None,
            new_branch: String::new(),
            scroll_to: None,
        };
        h.reload(all);
        h
    }

    pub fn reload(&mut self, all: bool) {
        let (tx, rx) = mpsc::channel();
        let (root, limit) = (self.root.clone(), self.limit);
        std::thread::spawn(move || {
            let _ = tx.send(load(&root, limit, all));
        });
        self.rx = Some(rx);
    }

    fn select(&mut self, hash: String) {
        if self.selected.as_ref() == Some(&hash) {
            return;
        }
        self.file = None;
        self.file_rx = None;
        self.detail = None;
        let (tx, rx) = mpsc::channel();
        let root = self.root.clone();
        let h = hash.clone();
        std::thread::spawn(move || {
            let _ = tx.send(load_detail(&root, &h));
        });
        self.detail_rx = Some(rx);
        self.selected = Some(hash);
    }

    fn open_file(&mut self, path: String) {
        let Some(hash) = self.selected.clone() else { return };
        let (tx, rx) = mpsc::channel();
        let root = self.root.clone();
        std::thread::spawn(move || {
            let out = git_cmd(&root).args(["show", "--first-parent", "-m", "-M", "--format=", &hash, "--", &path]).output();
            let lines = match out {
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

    fn run(&mut self, args: Vec<String>) {
        if self.op_rx.is_none() {
            self.op_rx = Some(spawn_sync(self.root.clone(), args));
        }
    }
}

/// Analyse de `git log --format=%H%x1f%P%x1f%an%x1f%at%x1f%D%x1f%s%x1e`.
pub(super) fn parse_log(out: &str) -> Vec<Commit> {
    out.split('\x1e')
        .filter_map(|rec| {
            let rec = rec.trim_start_matches('\n');
            if rec.is_empty() {
                return None;
            }
            let f: Vec<&str> = rec.split('\x1f').collect();
            if f.len() < 6 {
                return None;
            }
            let refs = f[4]
                .split(", ")
                .filter(|r| !r.is_empty())
                .filter_map(|r| {
                    if let Some(b) = r.strip_prefix("HEAD -> ") {
                        Some((RefKind::Head, b.to_string()))
                    } else if r == "HEAD" {
                        Some((RefKind::Head, "HEAD".to_string()))
                    } else if let Some(tg) = r.strip_prefix("tag: ") {
                        Some((RefKind::Tag, tg.to_string()))
                    } else if r.ends_with("/HEAD") {
                        None
                    } else if r.contains('/') && !r.starts_with("novaterm/") {
                        Some((RefKind::Remote, r.to_string()))
                    } else {
                        Some((RefKind::Local, r.to_string()))
                    }
                })
                .collect();
            Some(Commit {
                hash: f[0].to_string(),
                parents: f[1].split_whitespace().map(String::from).collect(),
                author: f[2].to_string(),
                time: f[3].parse().unwrap_or(0),
                refs,
                subject: f[5].trim_end().to_string(),
            })
        })
        .collect()
}

/// Place les commits sur des voies (colonnes) : chaque voie attend un commit ;
/// un commit prend la voie qui l'attend, ses parents prennent la suite.
pub(super) fn layout(commits: Vec<Commit>) -> Graph {
    let mut ids: HashMap<String, usize> = HashMap::new();
    let id = |h: &str, ids: &mut HashMap<String, usize>| {
        let n = ids.len();
        *ids.entry(h.to_string()).or_insert(n)
    };
    let mut lanes: Vec<Option<usize>> = Vec::new();
    let mut rows = Vec::with_capacity(commits.len());
    let mut width = 0;
    for c in &commits {
        let me = id(&c.hash, &mut ids);
        let before = lanes.clone();
        let col = match lanes.iter().position(|l| *l == Some(me)) {
            Some(i) => i,
            None => match lanes.iter().position(Option::is_none) {
                Some(i) => i,
                None => {
                    lanes.push(None);
                    lanes.len() - 1
                }
            },
        };
        // Les autres voies qui attendaient ce commit se rejoignent ici.
        for l in lanes.iter_mut() {
            if *l == Some(me) {
                *l = None;
            }
        }
        let parents: Vec<usize> = c.parents.iter().map(|p| id(p, &mut ids)).collect();
        if let Some(first) = parents.first() {
            // Premier parent déjà attendu ailleurs : la voie se termine ici et rejoint l'autre.
            if !lanes.contains(&Some(*first)) {
                lanes[col] = Some(*first);
            }
        }
        for p in parents.iter().skip(1) {
            if !lanes.contains(&Some(*p)) {
                match lanes.iter().position(Option::is_none) {
                    Some(i) => lanes[i] = Some(*p),
                    None => lanes.push(Some(*p)),
                }
            }
        }
        while lanes.last() == Some(&None) {
            lanes.pop();
        }
        width = width.max(lanes.len()).max(col + 1);
        rows.push(Row { col, before, after: lanes.clone() });
    }
    Graph { commits, rows, ids, lanes: width, head: None, more: false }
}

fn load(root: &Path, limit: usize, all: bool) -> Result<Loaded, String> {
    let fmt = "--format=%H%x1f%P%x1f%an%x1f%at%x1f%D%x1f%s%x1e";
    let n = format!("-n{}", limit + 1);
    let mut args = vec!["log", "--date-order", "--no-color", fmt, &n];
    if all {
        args.extend(["--branches", "--remotes", "--tags", "HEAD"]);
    }
    let o = git_cmd(root).args(&args).output().map_err(|_| t("git est introuvable").to_string())?;
    if !o.status.success() {
        let e = String::from_utf8_lossy(&o.stderr).trim().to_string();
        // Dépôt sans commit : historique vide, pas une erreur.
        if e.contains("does not have any commits") || e.contains("bad default revision") || e.contains("unknown revision") {
            return Ok(Loaded { graph: Graph::default(), branches: Vec::new(), stashes: Vec::new() });
        }
        return Err(e);
    }
    let mut commits = parse_log(&String::from_utf8_lossy(&o.stdout));
    let more = commits.len() > limit;
    commits.truncate(limit);
    let mut graph = layout(commits);
    graph.more = more;
    graph.head = git_cmd(root).args(["rev-parse", "HEAD"]).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let branches = git_cmd(root)
        .args(["for-each-ref", "--sort=-committerdate", "--format=%(refname)%1f%(HEAD)", "refs/heads", "refs/remotes"])
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter_map(|l| {
                    let (r, head) = l.split_once('\x1f')?;
                    let (remote, name) = if let Some(n) = r.strip_prefix("refs/heads/") { (false, n) } else { (true, r.strip_prefix("refs/remotes/")?) };
                    (!name.ends_with("/HEAD")).then(|| Branch { name: name.to_string(), remote, current: head == "*" })
                })
                .collect()
        })
        .unwrap_or_default();
    let stashes = git_cmd(root)
        .args(["stash", "list", "--format=%gd%x1f%s"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.split_once('\x1f')).map(|(n, m)| Stash { name: n.to_string(), message: m.to_string() }).collect())
        .unwrap_or_default();
    Ok(Loaded { graph, branches, stashes })
}

fn load_detail(root: &Path, hash: &str) -> Result<Detail, String> {
    let o = git_cmd(root)
        .args(["show", "-s", "--format=%H%x1f%an%x1f%ae%x1f%at%x1f%B", hash])
        .output()
        .map_err(|_| t("git est introuvable").to_string())?;
    if !o.status.success() {
        return Err(String::from_utf8_lossy(&o.stderr).trim().to_string());
    }
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    let f: Vec<&str> = text.splitn(5, '\x1f').collect();
    let mut d = Detail {
        hash: f.first().unwrap_or(&"").to_string(),
        author: f.get(1).unwrap_or(&"").to_string(),
        email: f.get(2).unwrap_or(&"").to_string(),
        time: f.get(3).and_then(|s| s.parse().ok()).unwrap_or(0),
        message: f.get(4).unwrap_or(&"").trim().to_string(),
        files: Vec::new(),
    };
    let ns = git_cmd(root).args(["show", "--first-parent", "-m", "-M", "--format=", "--name-status", "-z", hash]).output();
    let num = git_cmd(root).args(["show", "--first-parent", "-m", "-M", "--format=", "--numstat", "-z", hash]).output();
    if let Ok(ns) = ns {
        let mut parts = ns.stdout.split(|b| *b == 0).filter(|p| !p.is_empty()).map(|p| String::from_utf8_lossy(p).to_string());
        while let Some(status) = parts.next() {
            let code = status.chars().next().unwrap_or('M');
            let mut path = parts.next().unwrap_or_default();
            if matches!(code, 'R' | 'C') {
                path = parts.next().unwrap_or(path);
            }
            d.files.push((code, path, 0, 0));
        }
    }
    if let Ok(num) = num {
        // -z : « ajouts\tsuppr\tchemin\0 », ou pour un renommage « a\tb\t\0ancien\0nouveau\0 ».
        let parts: Vec<String> = num.stdout.split(|b| *b == 0).map(|p| String::from_utf8_lossy(p).to_string()).collect();
        let mut i = 0;
        while i < parts.len() {
            let mut it = parts[i].splitn(3, '\t');
            let (a, r, p) = (it.next().unwrap_or(""), it.next().unwrap_or(""), it.next().unwrap_or(""));
            let path = if p.is_empty() && i + 2 < parts.len() {
                i += 2;
                parts[i].clone()
            } else {
                p.to_string()
            };
            if let Some(f) = d.files.iter_mut().find(|f| f.1 == path) {
                f.2 = a.parse().unwrap_or(0);
                f.3 = r.parse().unwrap_or(0);
            }
            i += 1;
        }
    }
    Ok(d)
}

/// Date lisible : « il y a 3 h » pour la semaine écoulée, sinon « 12/11/2026 ».
fn fmt_date(ts: i64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let ago = (now - ts).max(0);
    if ago < 7 * 86_400 {
        return crate::i18n::tf("il y a {}", &[&fmt_ago(ago as u64)]);
    }
    let (y, m, d) = civil(ts.div_euclid(86_400));
    format!("{d:02}/{m:02}/{y}")
}

/// Jour (depuis 1970) → (année, mois, jour).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn lane_color(theme: &Theme, i: usize) -> Color32 {
    const ORDER: [usize; 6] = [4, 2, 5, 3, 6, 1];
    rgb(theme.ansi[ORDER[i % ORDER.len()] + if i / ORDER.len() % 2 == 1 { 8 } else { 0 }])
}

impl NovaApp {
    /// Fenêtre ouverte : le clavier lui revient (flèches, Échap), pas au terminal.
    pub(in crate::app) fn dev_history_open(&self) -> bool {
        self.dev.history.is_some()
    }

    pub(super) fn dev_open_history(&mut self) {
        let Some(root) = self.dev.git.as_ref().filter(|g| g.error.is_none()).map(|g| g.root.clone()).or_else(|| self.active_space()) else {
            self.toast(t("Aucun projet actif"));
            return;
        };
        if !root.join(".git").exists() {
            self.toast(t("Ce dossier n'est pas un dépôt git"));
            return;
        }
        self.dev.history = Some(History::new(root, self.config.git_log_all));
    }

    pub(super) fn render_history(&mut self, ctx: &egui::Context) {
        let Some(h) = self.dev.history.as_mut() else { return };
        // Résultats des lectures en arrière-plan.
        if let Some(rx) = &h.rx {
            if let Ok(res) = rx.try_recv() {
                h.rx = None;
                match res {
                    Ok(d) => {
                        // Sélection par défaut : le commit courant.
                        if h.selected.is_none() {
                            if let Some(head) = d.graph.head.clone() {
                                h.data = Some(d);
                                h.select(head.clone());
                                h.scroll_to = h.data.as_ref().and_then(|d| d.graph.commits.iter().position(|c| c.hash == head));
                            } else {
                                h.data = Some(d);
                            }
                        } else {
                            h.data = Some(d);
                        }
                        h.error = None;
                    }
                    Err(e) => h.error = Some(e),
                }
            }
        }
        if let Some(rx) = &h.detail_rx {
            if let Ok(res) = rx.try_recv() {
                h.detail_rx = None;
                match res {
                    Ok(d) => h.detail = Some(d),
                    Err(e) => h.error = Some(e),
                }
            }
        }
        if let Some(rx) = &h.file_rx {
            if let Ok(f) = rx.try_recv() {
                h.file_rx = None;
                h.file = Some(f);
            }
        }
        let mut op_done = None;
        if let Some(rx) = &h.op_rx {
            if let Ok(res) = rx.try_recv() {
                h.op_rx = None;
                op_done = Some(res);
            }
        }
        if h.rx.is_some() || h.detail_rx.is_some() || h.file_rx.is_some() || h.op_rx.is_some() {
            ctx.request_repaint_after(Duration::from_millis(60));
        }
        if let Some(res) = op_done {
            match res {
                Ok(out) => self.toast(if out.trim().is_empty() { t("Fait").to_string() } else { truncate(&sync_summary(&out), 120) }),
                Err(e) => self.toast(truncate(&sync_summary(&e), 200)),
            }
            let all = self.config.git_log_all;
            if let Some(h) = self.dev.history.as_mut() {
                h.reload(all);
            }
            self.dev_refresh();
        }

        let theme = self.theme.clone();
        let fg = rgb(theme.foreground);
        let dim = fg.gamma_multiply(0.55);
        let accent = rgb(theme.cursor);
        let mut open = true;
        let mut cmds: Vec<DevCmd> = Vec::new();
        let mut toggle_all = None;
        let mut confirm_drop = None;
        let mut copy = None;
        let screen = ctx.screen_rect();
        let Some(h) = self.dev.history.as_mut() else { return };
        let title = crate::i18n::tf("Historique — {}", &[&display_name(&h.root)]);
        let all = self.config.git_log_all;
        // Données sorties le temps de l'affichage (lues pendant que `h` est modifié).
        let data = h.data.take();
        egui::Window::new(title)
            .id(Id::new("dev_history"))
            .open(&mut open)
            .default_size(Vec2::new((screen.width() * 0.85).min(1300.0), (screen.height() * 0.8).min(860.0)))
            .default_pos(screen.center() - Vec2::new((screen.width() * 0.85).min(1300.0) / 2.0, (screen.height() * 0.8).min(860.0) / 2.0))
            .resizable(true)
            .collapsible(false)
            .show(ctx, |ui| {
                // --- Barre : branche, remises, filtre ---------------------------------
                ui.horizontal(|ui| {
                    let current = data.as_ref().and_then(|d| d.branches.iter().find(|b| b.current)).map(|b| b.name.clone()).unwrap_or_else(|| t("(détaché)").to_string());
                    ui.menu_button(crate::i18n::tf("Branche : {}  ▾", &[&current]), |ui| {
                        ui.set_min_width(240.0);
                        let Some(d) = &data else { return };
                        ui.label(egui::RichText::new(t("Changer de branche")).small().color(dim));
                        egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                            for b in d.branches.iter().filter(|b| !b.remote) {
                                if ui.selectable_label(b.current, &b.name).clicked() && !b.current {
                                    h.op_rx = Some(spawn_sync(h.root.clone(), vec!["switch".into(), b.name.clone()]));
                                    ui.close_menu();
                                }
                            }
                            let remotes: Vec<&Branch> = d.branches.iter().filter(|b| b.remote).collect();
                            if !remotes.is_empty() {
                                ui.separator();
                                ui.label(egui::RichText::new(t("Branches distantes (crée une branche locale qui la suit)")).small().color(dim));
                                for b in remotes {
                                    let local = b.name.split_once('/').map(|(_, n)| n).unwrap_or(&b.name).to_string();
                                    let exists = d.branches.iter().any(|x| !x.remote && x.name == local);
                                    if ui.add_enabled(!exists, egui::Button::new(&b.name).frame(false)).clicked() && safe_ref(&local) && safe_ref(&b.name) {
                                        h.op_rx = Some(spawn_sync(h.root.clone(), vec!["switch".into(), "--track".into(), "-c".into(), local, b.name.clone()]));
                                        ui.close_menu();
                                    }
                                }
                            }
                        });
                    })
                    .response
                    .on_hover_text(t("Si vos changements non commités gênent, git refuse : mettez-les de côté d'abord"));
                    let n_stash = data.as_ref().map(|d| d.stashes.len()).unwrap_or(0);
                    ui.menu_button(crate::i18n::tf("Remises ({})  ▾", &[&n_stash]), |ui| {
                        ui.set_min_width(300.0);
                        if ui.button(t("Mettre de côté mes changements")).on_hover_text("git stash push -u").clicked() {
                            h.run(vec!["stash".into(), "push".into(), "-u".into(), "-m".into(), "NovaTerm".into()]);
                            ui.close_menu();
                        }
                        let Some(d) = &data else { return };
                        if !d.stashes.is_empty() {
                            ui.separator();
                        }
                        for s in &d.stashes {
                            ui.horizontal(|ui| {
                                ui.add(egui::Label::new(egui::RichText::new(format!("{}  {}", s.name, s.message)).small()).truncate());
                                if ui.small_button(t("Reprendre")).on_hover_text(t("git stash pop : réapplique et retire de la liste (gardée en cas de conflit)")).clicked() {
                                    h.op_rx = Some(spawn_sync(h.root.clone(), vec!["stash".into(), "pop".into(), s.name.clone()]));
                                    ui.close_menu();
                                }
                                if ui.small_button("🗑").on_hover_text(t("Supprimer cette remise (demande confirmation)")).clicked() {
                                    confirm_drop = Some((h.root.clone(), s.name.clone(), s.message.clone()));
                                    ui.close_menu();
                                }
                            });
                        }
                    });
                    if ui.selectable_label(all, t("Toutes les branches")).on_hover_text(t("Sinon : seulement l'historique de la branche courante")).clicked() {
                        toggle_all = Some(!all);
                    }
                    ui.add(egui::TextEdit::singleline(&mut h.filter).hint_text(t("Filtrer : message, auteur, empreinte")).desired_width(220.0));
                    if h.rx.is_some() || h.op_rx.is_some() {
                        ui.spinner();
                    } else if ui.small_button("⟳").on_hover_text(t("Relire")).clicked() {
                        h.reload(all);
                    }
                });
                ui.separator();
                if let Some(e) = &h.error {
                    ui.colored_label(rgb(theme.ansi[1]), truncate(e, 300));
                }
                let Some(d) = &data else {
                    ui.spinner();
                    return;
                };
                if d.graph.commits.is_empty() {
                    ui.label(egui::RichText::new(t("Aucun commit pour l'instant.")).color(dim));
                    return;
                }
                // --- Liste (graphe) à gauche, détails à droite ------------------------
                let detail_w = (ui.available_width() * 0.38).clamp(280.0, 520.0);
                let list_w = (ui.available_width() - detail_w - 3.0 * ui.spacing().item_spacing.x - 6.0).max(200.0);
                let q = h.filter.trim().to_lowercase();
                let filtering = !q.is_empty();
                let visible: Vec<usize> = (0..d.graph.commits.len())
                    .filter(|i| {
                        let c = &d.graph.commits[*i];
                        !filtering || c.subject.to_lowercase().contains(&q) || c.author.to_lowercase().contains(&q) || c.hash.starts_with(&q) || c.refs.iter().any(|r| r.1.to_lowercase().contains(&q))
                    })
                    .collect();
                // Flèches haut / bas : commit précédent / suivant.
                let mut nav = 0i32;
                if !ui.ctx().wants_keyboard_input() {
                    ui.input(|i| {
                        if i.key_pressed(Key::ArrowDown) {
                            nav = 1;
                        }
                        if i.key_pressed(Key::ArrowUp) {
                            nav = -1;
                        }
                    });
                }
                let mut select = None;
                if nav != 0 {
                    let cur = h.selected.as_ref().and_then(|s| visible.iter().position(|i| d.graph.commits[*i].hash == *s));
                    let next = match cur {
                        Some(p) => (p as i32 + nav).clamp(0, visible.len() as i32 - 1) as usize,
                        None => 0,
                    };
                    if let Some(i) = visible.get(next) {
                        select = Some(d.graph.commits[*i].hash.clone());
                        h.scroll_to = Some(*i);
                    }
                }
                let row_h = 26.0;
                let lane_w = 14.0;
                let graph_w = if filtering { 18.0 } else { (d.graph.lanes.min(12) as f32 * lane_w + 12.0).max(24.0) };
                let mut more = false;
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(list_w);
                        // Rangées jointives : les voies du graphe se suivent sans coupure.
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let mut area = egui::ScrollArea::vertical().id_salt("hist_list").auto_shrink([false, false]);
                        if let Some(i) = h.scroll_to.take() {
                            if let Some(p) = visible.iter().position(|v| *v == i) {
                                let y = p as f32 * row_h;
                                let view = ui.available_height();
                                area = area.vertical_scroll_offset((y - view / 2.0).max(0.0));
                            }
                        }
                        area.show_rows(ui, row_h, visible.len() + usize::from(d.graph.more), |ui, range| {
                            for k in range {
                                let Some(&i) = visible.get(k) else {
                                    if ui.button(t("Plus de commits…")).clicked() {
                                        more = true;
                                    }
                                    continue;
                                };
                                let c = &d.graph.commits[i];
                                let row = &d.graph.rows[i];
                                let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), Sense::click());
                                let painter = ui.painter_at(rect.expand2(Vec2::new(0.0, row_h)));
                                let selected = h.selected.as_ref() == Some(&c.hash);
                                if selected {
                                    ui.painter().rect_filled(rect, 4.0, accent.gamma_multiply(0.18));
                                } else if resp.hovered() {
                                    ui.painter().rect_filled(rect, 4.0, fg.gamma_multiply(0.06));
                                }
                                let x = |col: usize| rect.left() + 10.0 + col as f32 * lane_w;
                                let cy = rect.center().y;
                                if !filtering {
                                    let clip = ui.painter_at(Rect::from_min_max(rect.min - Vec2::new(0.0, 1.0), Pos2::new(rect.left() + graph_w, rect.max.y + 1.0)));
                                    let me = d.graph.ids.get(&c.hash).copied();
                                    let parents: Vec<usize> = c.parents.iter().filter_map(|p| d.graph.ids.get(p).copied()).collect();
                                    // Moitié haute : voies qui arrivent (vers ce commit ou qui passent).
                                    for (j, l) in row.before.iter().enumerate() {
                                        let Some(l) = l else { continue };
                                        let col = if Some(*l) == me { row.col } else { j };
                                        let s = Stroke::new(1.6_f32, lane_color(&theme, j));
                                        curve(&clip, Pos2::new(x(j), rect.top()), Pos2::new(x(col), cy), s);
                                    }
                                    // Moitié basse : voies qui repartent (depuis ce commit ou qui passent).
                                    for (j, l) in row.after.iter().enumerate() {
                                        let Some(l) = l else { continue };
                                        let passing = row.before.get(j) == Some(&Some(*l)) && Some(*l) != me;
                                        let s = Stroke::new(1.6_f32, lane_color(&theme, j));
                                        if passing {
                                            curve(&clip, Pos2::new(x(j), cy), Pos2::new(x(j), rect.bottom()), s);
                                        }
                                        if parents.contains(l) {
                                            curve(&clip, Pos2::new(x(row.col), cy), Pos2::new(x(j), rect.bottom()), s);
                                        }
                                    }
                                    let col_color = lane_color(&theme, row.col);
                                    let node = Pos2::new(x(row.col), cy);
                                    if d.graph.head.as_ref() == Some(&c.hash) {
                                        clip.circle_filled(node, 6.0, rgb(theme.background));
                                        clip.circle_stroke(node, 6.0, Stroke::new(2.0_f32, col_color));
                                        clip.circle_filled(node, 3.0, col_color);
                                    } else if c.parents.len() > 1 {
                                        clip.circle_filled(node, 4.5, rgb(theme.background));
                                        clip.circle_stroke(node, 4.5, Stroke::new(1.8_f32, col_color));
                                    } else {
                                        clip.circle_filled(node, 4.5, col_color);
                                    }
                                } else {
                                    painter.circle_filled(Pos2::new(rect.left() + 9.0, cy), 4.0, lane_color(&theme, row.col));
                                }
                                // Étiquettes (branches, tags), message, auteur, date.
                                let mut tx = rect.left() + graph_w + 4.0;
                                let date = fmt_date(c.time);
                                let date_g = painter.layout_no_wrap(date, egui::FontId::proportional(11.5), dim);
                                let author_w = (rect.width() * 0.18).clamp(0.0, 160.0);
                                let right = rect.right() - 8.0 - date_g.size().x;
                                painter.galley(Pos2::new(right, cy - date_g.size().y / 2.0), date_g, dim);
                                let author_x = right - 10.0 - author_w;
                                if author_w > 40.0 {
                                    let g = fit_text(ui, c.author.clone(), egui::FontId::proportional(11.5), dim, author_w);
                                    painter.galley(Pos2::new(author_x, cy - g.size().y / 2.0), g, dim);
                                }
                                let text_end = if author_w > 40.0 { author_x - 8.0 } else { right - 8.0 };
                                for (kind, name) in &c.refs {
                                    let (bg, col) = match kind {
                                        RefKind::Head => (accent, rgb(theme.background)),
                                        RefKind::Local => (lane_color(&theme, row.col).gamma_multiply(0.35), fg),
                                        RefKind::Remote => (fg.gamma_multiply(0.08), dim),
                                        RefKind::Tag => (rgb(theme.ansi[3]).gamma_multiply(0.3), fg),
                                    };
                                    let label = if *kind == RefKind::Tag { format!("◆ {name}") } else { name.clone() };
                                    let g = fit_text(ui, label, egui::FontId::proportional(11.0), col, 160.0);
                                    let w = g.size().x + 10.0;
                                    if tx + w > text_end - 40.0 {
                                        break;
                                    }
                                    let r = Rect::from_min_size(Pos2::new(tx, cy - 9.0), Vec2::new(w, 18.0));
                                    painter.rect_filled(r, 9.0, bg);
                                    painter.galley(Pos2::new(tx + 5.0, cy - g.size().y / 2.0), g, col);
                                    tx += w + 4.0;
                                }
                                let g = fit_text(ui, c.subject.clone(), egui::FontId::proportional(13.0), if selected { fg } else { fg.gamma_multiply(0.88) }, text_end - tx);
                                painter.galley(Pos2::new(tx, cy - g.size().y / 2.0), g, fg);
                                if resp.clicked() {
                                    select = Some(c.hash.clone());
                                }
                                resp.context_menu(|ui| {
                                    let short = &c.hash[..c.hash.len().min(8)];
                                    if ui.button(crate::i18n::tf("Copier l'empreinte ({})", &[&short])).clicked() {
                                        copy = Some(c.hash.clone());
                                        ui.close_menu();
                                    }
                                    if ui.button(t("Copier le message")).clicked() {
                                        copy = Some(c.subject.clone());
                                        ui.close_menu();
                                    }
                                    ui.separator();
                                    ui.label(egui::RichText::new(t("Dans un terminal (vous gardez la main) :")).small().color(dim));
                                    let root = h.root.clone();
                                    let cmd = |args: &str| format!("git {args} {}", c.hash);
                                    if ui.button(t("Annuler ce commit (revert)")).clicked() {
                                        cmds.push(DevCmd::RunIn(root.clone(), cmd("revert"), t("Revert").to_string()));
                                        ui.close_menu();
                                    }
                                    if ui.button(t("Appliquer sur la branche courante (cherry-pick)")).clicked() {
                                        cmds.push(DevCmd::RunIn(root.clone(), cmd("cherry-pick"), t("Cherry-pick").to_string()));
                                        ui.close_menu();
                                    }
                                    if ui.button(t("Se placer sur ce commit (détaché)")).clicked() {
                                        cmds.push(DevCmd::RunIn(root.clone(), cmd("switch --detach"), t("Checkout").to_string()));
                                        ui.close_menu();
                                    }
                                });
                            }
                        });
                    });
                    ui.separator();
                    // --- Détails du commit sélectionné ---------------------------------
                    ui.vertical(|ui| {
                        ui.set_width(detail_w);
                        let Some(det) = &h.detail else {
                            if h.detail_rx.is_some() {
                                ui.spinner();
                            } else {
                                ui.label(egui::RichText::new(t("Cliquez sur un commit pour voir son contenu.")).color(dim));
                            }
                            return;
                        };
                        let mut open_file = None;
                        egui::ScrollArea::vertical().id_salt("hist_detail").max_height(if h.file.is_some() { ui.available_height() * 0.45 } else { f32::INFINITY }).auto_shrink([false, true]).show(ui, |ui| {
                            let mut lines = det.message.lines();
                            ui.add(egui::Label::new(egui::RichText::new(lines.next().unwrap_or("")).strong().size(14.0).color(fg)).wrap());
                            let body = lines.collect::<Vec<_>>().join("\n");
                            if !body.trim().is_empty() {
                                ui.add(egui::Label::new(egui::RichText::new(body.trim()).small().color(fg.gamma_multiply(0.8))).wrap());
                            }
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.label(egui::RichText::new(format!("{} <{}>", det.author, det.email)).small().color(dim));
                                ui.label(egui::RichText::new(fmt_date(det.time)).small().color(dim));
                            });
                            ui.horizontal(|ui| {
                                let short = det.hash[..det.hash.len().min(10)].to_string();
                                if ui.add(egui::Button::new(egui::RichText::new(&short).monospace().small()).frame(false)).on_hover_text(t("Copier l'empreinte complète")).clicked() {
                                    copy = Some(det.hash.clone());
                                }
                                if let Some(c) = d.graph.commits.iter().find(|c| c.hash == det.hash) {
                                    for p in &c.parents {
                                        let s = format!("↑ {}", &p[..p.len().min(7)]);
                                        if ui.add(egui::Button::new(egui::RichText::new(s).monospace().small()).frame(false)).on_hover_text(t("Aller au parent")).clicked() {
                                            select = Some(p.clone());
                                            h.scroll_to = d.graph.commits.iter().position(|x| x.hash == *p);
                                        }
                                    }
                                }
                            });
                            // Nouvelle branche à partir de ce commit (sans changer de branche).
                            ui.horizontal(|ui| {
                                let ok = safe_ref(h.new_branch.trim()) && h.op_rx.is_none();
                                ui.add(egui::TextEdit::singleline(&mut h.new_branch).hint_text(t("nouvelle-branche")).desired_width(150.0));
                                if ui.add_enabled(ok, egui::Button::new(t("Créer une branche ici")).small()).on_hover_text(t("git branch <nom> <commit> : vous restez sur la branche courante")).clicked() {
                                    let name = h.new_branch.trim().to_string();
                                    h.op_rx = Some(spawn_sync(h.root.clone(), vec!["branch".into(), name, det.hash.clone()]));
                                    h.new_branch.clear();
                                }
                            });
                            ui.separator();
                            let (ta, tr) = det.files.iter().fold((0, 0), |(a, r), f| (a + f.2, r + f.3));
                            ui.label(egui::RichText::new(crate::i18n::tf("{} fichier(s) · +{} −{}", &[&det.files.len(), &ta, &tr])).small().color(dim));
                            for (code, path, a, r) in &det.files {
                                let sel = h.file.as_ref().is_some_and(|f| f.0 == *path);
                                ui.horizontal(|ui| {
                                    let color = match code {
                                        'A' => rgb(theme.ansi[2]),
                                        'D' => rgb(theme.ansi[1]),
                                        'R' | 'C' => rgb(theme.ansi[4]),
                                        _ => rgb(theme.ansi[3]),
                                    };
                                    ui.label(egui::RichText::new(code.to_string()).monospace().small().color(color));
                                    if self.config.file_icons_everywhere {
                                        self.icons.ui_icon(ui, path, rgb(theme.cursor), rgb(theme.foreground), rgb(theme.background));
                                    }
                                    let name = path.rsplit('/').next().unwrap_or(path);
                                    let resp = ui.add(egui::SelectableLabel::new(sel, egui::RichText::new(name).small()));
                                    if resp.on_hover_text(path).clicked() {
                                        open_file = Some(path.clone());
                                    }
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(egui::RichText::new(format!("−{r}")).small().color(rgb(theme.ansi[1])));
                                        ui.label(egui::RichText::new(format!("+{a}")).small().color(rgb(theme.ansi[2])));
                                    });
                                });
                            }
                        });
                        if let Some(p) = open_file {
                            h.open_file(p);
                        }
                        if let Some((path, lines)) = &h.file {
                            ui.separator();
                            ui.horizontal(|ui| {
                                ui.add(egui::Label::new(egui::RichText::new(path.as_str()).small().monospace().color(dim)).truncate());
                            });
                            show_diff(ui, &theme, lines, "hist_diff", ui.available_height());
                        } else if h.file_rx.is_some() {
                            ui.spinner();
                        }
                    });
                });
                if let Some(s) = select {
                    h.select(s);
                }
                if more {
                    h.limit += PAGE;
                    h.reload(all);
                }
            });
        if let Some(h) = self.dev.history.as_mut() {
            if h.data.is_none() {
                h.data = data;
            }
        }
        if let Some(text) = copy {
            ctx.copy_text(text);
            self.toast(t("Copié"));
        }
        if let Some(v) = toggle_all {
            self.config.git_log_all = v;
            self.config_dirty = true;
            if let Some(h) = self.dev.history.as_mut() {
                h.reload(v);
            }
        }
        if let Some((root, name, msg)) = confirm_drop {
            self.ask_confirm(ConfirmKind::DropStash(root, name, msg), Vec::new());
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) && !ctx.wants_keyboard_input() {
            open = false;
        }
        if !open {
            self.dev.history = None;
        }
        self.dev_apply(cmds);
    }

    /// Après confirmation : supprime une remise.
    pub(in crate::app) fn dev_drop_stash(&mut self, root: PathBuf, name: String) {
        if let Some(h) = self.dev.history.as_mut().filter(|h| h.root == root) {
            h.run(vec!["stash".into(), "drop".into(), name]);
        }
    }
}

/// Segment de voie : courbe douce quand il change de colonne.
fn curve(p: &egui::Painter, a: Pos2, b: Pos2, s: Stroke) {
    if (a.x - b.x).abs() < 0.5 {
        p.line_segment([a, b], s);
    } else {
        let mid = (a.y + b.y) / 2.0;
        let pts = [a, Pos2::new(a.x, mid), Pos2::new(b.x, mid), b];
        p.add(egui::epaint::CubicBezierShape::from_points_stroke(pts, false, Color32::TRANSPARENT, s));
    }
}

/// Diff coloré (lignes numérotées), partagé par la colonne Changements et l'historique.
pub(super) fn show_diff(ui: &mut egui::Ui, theme: &Theme, lines: &[DiffLine], id: &str, max_h: f32) {
    let fg = rgb(theme.foreground);
    let dim = fg.gamma_multiply(0.55);
    let row_h = 17.0;
    let add_bg = rgb(theme.ansi[2]).gamma_multiply(0.14);
    let del_bg = rgb(theme.ansi[1]).gamma_multiply(0.14);
    egui::ScrollArea::both().id_salt(id).max_height(max_h).auto_shrink([false, false]).show_rows(ui, row_h, lines.len(), |ui, range| {
        for l in &lines[range] {
            let (num, text, color, bg) = match l {
                DiffLine::Hunk(h) => (None, h.as_str(), rgb(theme.ansi[6]), Color32::TRANSPARENT),
                DiffLine::Add(n, s) => (*n, s.as_str(), fg, add_bg),
                DiffLine::Del(n, s) => (*n, s.as_str(), fg.gamma_multiply(0.8), del_bg),
                DiffLine::Ctx(n, s) => (*n, s.as_str(), fg.gamma_multiply(0.75), Color32::TRANSPARENT),
            };
            let font = egui::FontId::monospace(12.0);
            let galley = ui.painter().layout_no_wrap(text.replace('\t', "    "), font.clone(), color);
            let w = (galley.size().x + 52.0).max(ui.available_width());
            let (rect, _) = ui.allocate_exact_size(Vec2::new(w, row_h), Sense::hover());
            let painter = ui.painter();
            if bg != Color32::TRANSPARENT {
                painter.rect_filled(rect, 0.0, bg);
            }
            if let Some(n) = num {
                painter.text(Pos2::new(rect.left() + 38.0, rect.center().y), egui::Align2::RIGHT_CENTER, n.to_string(), egui::FontId::monospace(10.5), dim);
            }
            let sign = match l {
                DiffLine::Add(..) => "+",
                DiffLine::Del(..) => "-",
                _ => "",
            };
            painter.text(Pos2::new(rect.left() + 41.0, rect.center().y), egui::Align2::LEFT_CENTER, sign, font, color);
            painter.galley(Pos2::new(rect.left() + 50.0, rect.center().y - galley.size().y / 2.0), galley, color);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(h: &str, parents: &[&str]) -> Commit {
        Commit { hash: h.into(), parents: parents.iter().map(|s| s.to_string()).collect(), author: String::new(), time: 0, refs: Vec::new(), subject: h.into() }
    }

    #[test]
    fn lanes() {
        // e (fusion de d et c) ; d → b ; c → b ; b → a
        let g = layout(vec![c("e", &["d", "c"]), c("d", &["b"]), c("c", &["b"]), c("b", &["a"]), c("a", &[])]);
        let cols: Vec<usize> = g.rows.iter().map(|r| r.col).collect();
        assert_eq!(cols, vec![0, 0, 1, 0, 0]);
        assert_eq!(g.lanes, 2);
        // Après b, une seule voie (les deux branches se sont rejointes).
        assert_eq!(g.rows[3].after.iter().flatten().count(), 1);
        assert!(g.rows[4].after.is_empty());
    }

    #[test]
    fn log_and_dates() {
        let out = "aaa\x1fbbb ccc\x1fAnne\x1f1700000000\x1fHEAD -> main, origin/main, tag: v1\x1fFusion\x1e\nbbb\x1f\x1fBob\x1f1690000000\x1f\x1fInit\x1e";
        let l = parse_log(out);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].parents, vec!["bbb", "ccc"]);
        assert_eq!(l[0].refs, vec![(RefKind::Head, "main".into()), (RefKind::Remote, "origin/main".into()), (RefKind::Tag, "v1".into())]);
        assert!(l[1].parents.is_empty());
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_406), (2025, 11, 14));
    }

    #[test]
    fn real_repo() {
        let dir = std::env::temp_dir().join(format!("novaterm-hist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| assert!(git_cmd(&dir).args(args).output().unwrap().status.success(), "{args:?}");
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "core.autocrlf", "false"]); // Windows : pas de CRLF
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "T"]);
        std::fs::write(dir.join("a"), "1\n").unwrap();
        git(&["add", "a"]);
        git(&["commit", "-q", "-m", "un"]);
        git(&["switch", "-q", "-c", "feat"]);
        std::fs::write(dir.join("b"), "x\n").unwrap();
        git(&["add", "b"]);
        git(&["commit", "-q", "-m", "deux"]);
        git(&["switch", "-q", "main"]);
        std::fs::write(dir.join("a"), "2\n").unwrap();
        git(&["commit", "-q", "-am", "trois"]);
        git(&["merge", "-q", "--no-ff", "-m", "fusion", "feat"]);
        let l = load(&dir, 100, true).unwrap();
        assert_eq!(l.graph.commits.len(), 4);
        assert_eq!(l.graph.lanes, 2);
        assert!(l.branches.iter().any(|b| b.name == "feat" && !b.remote));
        assert!(l.branches.iter().any(|b| b.name == "main" && b.current));
        let head = l.graph.head.clone().unwrap();
        let d = load_detail(&dir, &head).unwrap();
        assert_eq!(d.message, "fusion");
        // Fusion : fichiers apportés par rapport au premier parent.
        assert_eq!(d.files.iter().map(|f| (f.0, f.1.as_str(), f.2)).collect::<Vec<_>>(), vec![('A', "b", 1)]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
