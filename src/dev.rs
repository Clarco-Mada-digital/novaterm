//! Mode développeur (sous-module de `app`) : colonne de gauche « Spaces » et
//! « Agents », colonne de droite « Fichiers » et « Changements » (git).
//!
//! Un Space est un dossier de projet : la racine git du dossier courant d'un
//! onglet, ou ce dossier lui-même hors d'un dépôt. Les Spaces ajoutés à la main
//! restent affichés même sans onglet ouvert.
//!
//! Rien ici ne doit bloquer l'interface : git tourne dans des fils séparés et
//! les dossiers lus sont mis en cache quelques secondes.

use super::*;
use std::collections::HashSet;
use std::path::Path;
use std::sync::mpsc;

use egui::Shape;

use crate::editor::OpenFile;

#[path = "dev_view.rs"]
mod view;
#[path = "git_history.rs"]
mod history;
#[path = "git_pr.rs"]
mod pr;
#[path = "dev_project.rs"]
mod project;
#[path = "dev_review.rs"]
mod review;
#[path = "dev_fanout.rs"]
mod fanout;
#[path = "dev_wall.rs"]
mod wall;
#[path = "dev_git.rs"]
mod git;
use git::GitOp;
use view::{is_image, is_markdown, ImageView};
use crate::highlight;

pub(super) fn editor_id() -> Id {
    Id::new("nova_dev_editor")
}

/// Empreinte rapide du texte (évite d'envoyer un `didChange` identique).
fn text_stamp(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// Début du mot (indice de caractère) qui précède le curseur.
fn word_start(text: &str, cursor: usize) -> usize {
    let byte = text.char_indices().nth(cursor).map(|(b, _)| b).unwrap_or(text.len());
    let mut start = cursor;
    for ch in text[..byte].chars().rev() {
        if ch.is_alphanumeric() || ch == '_' || ch == '$' {
            start -= 1;
        } else {
            break;
        }
    }
    start
}

/// Position LSP (ligne, colonne en unités UTF-16) d'un indice de caractère.
fn lsp_position(text: &str, cursor: usize) -> (u32, u32) {
    let (mut line, mut col) = (0u32, 0u32);
    for (i, ch) in text.chars().enumerate() {
        if i >= cursor {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 0;
        } else {
            col += ch.len_utf16() as u32;
        }
    }
    (line, col)
}

/// Remplace le préfixe tapé par le texte de l'élément et replace le curseur.
fn apply_completion(f: &mut OpenFile, ctx: &egui::Context, popup: &Popup, item: &crate::lsp::Item) {
    if f.readonly {
        return;
    }
    let n = f.text.chars().count();
    let start = popup.start.min(n);
    let end = popup.end.clamp(start, n);
    let byte = |k: usize| f.text.char_indices().nth(k).map(|(b, _)| b).unwrap_or(f.text.len());
    let (a, b) = (byte(start), byte(end));
    if a > b || b > f.text.len() {
        return;
    }
    f.text.replace_range(a..b, &item.insert);
    let new = start + item.insert.chars().count();
    if let Some(mut st) = egui::text_edit::TextEditState::load(ctx, editor_id()) {
        st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(new))));
        st.store(ctx, editor_id());
    }
    ctx.memory_mut(|m| m.request_focus(editor_id()));
}

/// Rafraîchissement du dossier courant / de l'agent de chaque panneau
/// (macOS lance `lsof` / `ps` pour cela : moins souvent).
const SCAN_EVERY: f64 = if cfg!(target_os = "macos") { 2.5 } else { 1.0 };
/// Durée de vie du cache d'un dossier de l'arborescence.
const DIR_TTL: f64 = 3.0;
/// Rafraîchissement de `git status`.
const GIT_EVERY: f64 = 3.0;
/// Au-delà, un dossier n'est pas listé en entier (node_modules…).
const MAX_ENTRIES: usize = 3000;

/// Programmes d'IA en ligne de commande reconnus : (commande, nom affiché).
const KNOWN_AGENTS: &[(&str, &str)] = &[
    ("claude", "Claude Code"),
    ("codex", "Codex"),
    ("opencode", "OpenCode"),
    ("gemini", "Gemini CLI"),
    ("agy", "Antigravity"),
    ("copilot", "GitHub Copilot"),
    ("cursor-agent", "Cursor Agent"),
    ("aider", "Aider"),
    ("qwen", "Qwen Code"),
    ("amp", "Amp"),
    ("goose", "Goose"),
    ("crush", "Crush"),
    ("droid", "Factory Droid"),
    ("kimi", "Kimi"),
    ("auggie", "Augment"),
    ("kilocode", "Kilo Code"),
    ("cline", "Cline"),
];

#[derive(Clone, Debug)]
pub(super) struct AgentDef {
    pub name: String,
    /// Commande tapée dans le terminal pour le lancer.
    pub command: String,
    /// Nom du programme (pour reconnaître un panneau où il tourne).
    pub bin: String,
}

/// Fichiers d'un Space : (racine, [(chemin relatif, en minuscules)]).
type FileIndex = (PathBuf, Vec<(String, String)>);

/// Arborescence aplatie en cache : ((racine, cachés, dossiers ouverts), date, lignes).
type FlatCache = ((PathBuf, bool, usize), f64, Vec<(usize, FsEntry)>);

/// Actions gemini-api proposées sur un fichier.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum GeminiAct {
    /// Code ou texte : rôle, structure, points d'attention.
    Explain,
    /// Image, PDF, audio, vidéo : description / résumé.
    Describe,
    /// Audio ou vidéo → texte (fichier Markdown à côté).
    Transcribe,
}

/// Genre de fichier pour les actions Gemini.
fn media_kind(path: &Path) -> &'static str {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "heic" => "image",
        "pdf" => "pdf",
        "mp3" | "wav" | "m4a" | "ogg" | "flac" | "aac" | "opus" => "audio",
        "mp4" | "mov" | "webm" | "mkv" | "avi" => "video",
        _ => "text",
    }
}

/// Commande gemini-api pour une action sur un fichier (prompt dans la langue de l'interface).
fn gemini_command(act: GeminiAct, file: &Path, model: &str, cmd_shell: bool) -> Option<String> {
    let name = file.file_name()?.to_string_lossy().to_string();
    let q = |s: &str| shell_quote(s, cmd_shell);
    let en = crate::i18n::is_english();
    let m = q(model)?;
    Some(match act {
        GeminiAct::Explain => {
            let ask = if en { "Explain this file: its purpose, its structure, and anything that deserves attention (bugs, risks)." } else { "Explique ce fichier : son rôle, sa structure, et ce qui mérite attention (bugs, risques)." };
            format!("gemini-api analyze -m {m} -i {} {}", q(&name)?, q(ask)?)
        }
        GeminiAct::Describe => {
            let ask = match (media_kind(file), en) {
                ("pdf", true) => "Summarize this document: key points, figures and conclusions.",
                ("pdf", false) => "Résume ce document : points clés, chiffres et conclusions.",
                ("audio" | "video", true) => "Summarize this recording: topics, decisions and action items.",
                ("audio" | "video", false) => "Résume cet enregistrement : sujets, décisions et actions à faire.",
                (_, true) => "Describe this image precisely.",
                (_, false) => "Décris précisément cette image.",
            };
            format!("gemini-api analyze -m {m} -i {} {}", q(&name)?, q(ask)?)
        }
        GeminiAct::Transcribe => {
            let stem = file.file_stem()?.to_string_lossy().to_string();
            format!("gemini-api transcribe -i {} --format md --out {}", q(&name)?, q(&format!("{stem}.transcript.md"))?)
        }
    })
}

#[derive(Clone)]
struct FsEntry {
    path: PathBuf,
    name: String,
    is_dir: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RightTab {
    Files,
    Changes,
}

/// Fichier modifié d'après `git status`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Change {
    /// Chemin relatif à la racine du dépôt.
    pub path: String,
    /// Code court : M, A, D, R, ?, U…
    pub code: char,
    pub staged: bool,
    pub added: usize,
    pub removed: usize,
    /// Ancien nom d'un fichier renommé.
    pub orig: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct GitStatus {
    pub root: PathBuf,
    pub changes: Vec<Change>,
    pub error: Option<String>,
    pub sync: Option<SyncInfo>,
    /// Changements mis de côté (git stash).
    pub stash: usize,
}

/// Position de la branche par rapport au dépôt distant (d'après le dernier
/// échange : rien n'est téléchargé pour la calculer).
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct SyncInfo {
    pub branch: String,
    /// Branche suivie, ex. `origin/main`.
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    /// Dépôt distant à utiliser pour une branche qui n'en suit encore aucune.
    pub remote: Option<String>,
    /// Le dépôt a au moins un commit.
    pub has_commits: bool,
}

impl SyncInfo {
    /// Arguments de `git push` (jamais de force).
    pub fn push_args(&self) -> Option<Vec<String>> {
        if !self.has_commits || !safe_ref(&self.branch) {
            return None;
        }
        if self.upstream.is_some() {
            Some(vec!["push".into()])
        } else {
            let r = self.remote.as_ref().filter(|r| safe_ref(r))?;
            Some(vec!["push".into(), "-u".into(), r.clone(), self.branch.clone()])
        }
    }

    /// Où partent les commits, pour l'affichage.
    pub fn target(&self) -> String {
        self.upstream.clone().unwrap_or_else(|| format!("{}/{}", self.remote.as_deref().unwrap_or("?"), self.branch))
    }
}

/// En-tête `## …` de `git status -b --porcelain=v1`.
pub(super) fn parse_branch_header(h: &str) -> Option<SyncInfo> {
    let h = h.strip_prefix("## ")?;
    let mut info = SyncInfo { has_commits: true, ..Default::default() };
    let (names, track) = match h.find(" [") {
        Some(i) => (&h[..i], h[i + 2..].trim_end_matches(']')),
        None => (h, ""),
    };
    if let Some(b) = names.strip_prefix("No commits yet on ").or_else(|| names.strip_prefix("Initial commit on ")) {
        info.branch = b.to_string();
        info.has_commits = false;
        return Some(info);
    }
    if names.starts_with("HEAD (no branch)") {
        return None; // HEAD détaché : rien à pousser.
    }
    match names.split_once("...") {
        Some((b, u)) => {
            info.branch = b.to_string();
            if track != "gone" {
                info.upstream = Some(u.to_string());
            }
        }
        None => info.branch = names.to_string(),
    }
    for part in track.split(", ") {
        if let Some(n) = part.strip_prefix("ahead ") {
            info.ahead = n.parse().unwrap_or(0);
        } else if let Some(n) = part.strip_prefix("behind ") {
            info.behind = n.parse().unwrap_or(0);
        }
    }
    Some(info)
}

/// Envoi (`push`) ou récupération (`pull --ff-only`) en arrière-plan.
/// Aucune question dans un terminal invisible : un mot de passe demandé fait
/// échouer l'opération (le menu du bouton propose alors un terminal).
fn spawn_sync(root: PathBuf, args: Vec<String>) -> Receiver<Result<String, String>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let res = (|| {
            let mut child = git_cmd(&root)
                .args(&args)
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GCM_INTERACTIVE", "never")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|_| t("git est introuvable").to_string())?;
            // Lecture en parallèle (sinon un gros message bloquerait git).
            let mut out = child.stdout.take();
            let mut err = child.stderr.take();
            let r_out = std::thread::spawn(move || {
                let mut s = String::new();
                if let Some(o) = out.as_mut() {
                    let _ = std::io::Read::read_to_string(o, &mut s);
                }
                s
            });
            let r_err = std::thread::spawn(move || {
                let mut s = String::new();
                if let Some(e) = err.as_mut() {
                    let _ = std::io::Read::read_to_string(e, &mut s);
                }
                s
            });
            let start = std::time::Instant::now();
            let status = loop {
                if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
                    break st;
                }
                if start.elapsed() > Duration::from_secs(120) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(t("Délai dépassé (2 min) : le dépôt distant ne répond pas, ou attend un mot de passe").to_string());
                }
                std::thread::sleep(Duration::from_millis(100));
            };
            let text = format!("{}{}", r_out.join().unwrap_or_default(), r_err.join().unwrap_or_default());
            let text = text.trim().to_string();
            if status.success() {
                Ok(text)
            } else {
                Err(text)
            }
        })();
        let _ = tx.send(res);
    });
    rx
}

/// Résumé lisible de la sortie de push/pull (dernière ligne utile).
fn sync_summary(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty() && !l.starts_with("remote:") && !l.starts_with("hint:") && !l.starts_with("To "))
        .unwrap_or("")
        .to_string()
}

/// Le dépôt distant a refusé faute d'identifiants (ou d'invite possible).
fn needs_login(err: &str) -> bool {
    let e = err.to_ascii_lowercase();
    ["terminal prompts disabled", "could not read username", "could not read password", "permission denied", "authentication failed", "host key verification failed", "délai dépassé", "403"]
        .iter()
        .any(|k| e.contains(k))
}

/// Ligne de diff colorée.
#[derive(Clone, Debug)]
pub(super) enum DiffLine {
    Hunk(String),
    Add(Option<usize>, String),
    Del(Option<usize>, String),
    Ctx(Option<usize>, String),
}

/// Fenêtre « Ajouter un Space ».
/// Sous-dossier proposé : chemin, dépôt git ?
type SubDir = (PathBuf, bool);

/// Suivi de l'état d'un agent (voir `dev_watch_agents`).
pub(super) struct AgentTrack {
    /// Au travail en ce moment (affiché).
    pub(super) working: bool,
    /// Question posée, l'agent étant au repos.
    pub(super) question: Option<crate::agent_prompt::Question>,
    /// Début de la période de travail en cours.
    work_since: Option<std::time::Instant>,
    /// Dernier signe de travail.
    pub(super) last_work: std::time::Instant,
    /// Indicateur « au travail » vu à la dernière lecture de l'écran.
    marker: bool,
    /// L'agent a déjà montré un indicateur : on ne se fie plus qu'à eux.
    has_markers: bool,
    marker_read: std::time::Instant,
    marker_at: std::time::Instant,
    question_read: Option<std::time::Instant>,
}

impl DevState {
    /// Le fichier part-il dans le prochain commit ? Coché par défaut, sauf un fichier
    /// sensible jamais suivi (.env, clé…), décoché tant qu'on ne le coche pas soi-même.
    pub(super) fn commit_included(&self, c: &Change) -> bool {
        self.commit_pick.get(&c.path).copied().unwrap_or(!(c.code == '?' && looks_secret(&c.path)))
    }
}

impl AgentTrack {
    fn new(last_output: std::time::Instant) -> Self {
        let long_ago = std::time::Instant::now() - std::time::Duration::from_secs(1);
        AgentTrack {
            working: false,
            question: None,
            work_since: None,
            last_work: last_output,
            marker: false,
            has_markers: false,
            marker_read: long_ago,
            marker_at: long_ago,
            question_read: None,
        }
    }
}

struct SpacePicker {
    dir: PathBuf,
    path_text: String,
    /// Sous-dossiers de `dir` (chemin, dépôt git ?), relus au plus toutes les 2 s :
    /// pas de lecture du disque à chaque image.
    listing: Option<(PathBuf, std::time::Instant, Vec<SubDir>)>,
}

/// Actions du mode développeur proposées dans la palette.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum DevPal {
    History,
    Wall,
    Fanout,
    Compare,
    Workspace,
    CreateProjectFile,
}

impl DevPal {
    /// (action, libellé, mots-clés de recherche)
    const ALL: &'static [(DevPal, &'static str, &'static str)] = &[
        (DevPal::History, "Historique git (graphe)", "historique git graphe commits branches log history stash remise"),
        (DevPal::Wall, "Mur d'agents", "mur agents grille aperçu tous wall dashboard"),
        (DevPal::Fanout, "Une demande à plusieurs agents", "agents plusieurs comparer demande fanout claude codex gemini"),
        (DevPal::Compare, "Comparer les agents", "agents comparer résultats copies"),
        (DevPal::Workspace, "Ouvrir l'espace de travail du projet", "workspace espace travail projet novaterm.toml onglets"),
        (DevPal::CreateProjectFile, "Créer .novaterm.toml", "workspace espace travail projet novaterm.toml fichier créer"),
    ];
}

/// Actions décidées pendant le rendu, appliquées ensuite (emprunts).
enum DevCmd {
    ActivateSpace(PathBuf),
    NewTerminal(PathBuf),
    /// Terminal sur cet ordinateur, même si une machine distante est choisie.
    NewLocalTerminal(PathBuf),
    /// Choisir la machine des nouveaux terminaux ("" : cet ordinateur).
    UseMachine(String),
    /// Rédiger le message de commit avec l'assistant IA.
    AiCommitMsg(PathBuf),
    /// Action gemini-api sur un fichier, dans un nouveau terminal.
    Gemini(GeminiAct, PathBuf),
    LaunchAgent(PathBuf, AgentDef),
    /// Lancer un agent dans une copie isolée du dépôt (git worktree).
    LaunchAgentIsolated(PathBuf, AgentDef),
    /// Nouveau terminal qui lance une commande : (dossier, commande, titre).
    RunIn(PathBuf, String, String),
    /// Supprimer une copie isolée (worktree) et sa branche si elle est fusionnée.
    RemoveWorktree(PathBuf),
    HideAgent(String),
    PinSpace(PathBuf),
    UnpinSpace(PathBuf),
    OpenFolder(PathBuf),
    FocusPane(u64),
    /// Réponse rapide à la question d'un agent : touches envoyées à son terminal.
    AnswerAgent(u64, String),
    /// Fenêtre de l'historique git (graphe).
    OpenHistory,
    /// Reprendre un agent de la session restaurée (None : tous).
    Resume(Option<u64>, crate::config::ResumeChoice),
    DismissResume,
    /// Espace de travail du projet (`.novaterm.toml`), ou modèle à créer.
    OpenWorkspace(PathBuf),
    CreateProjectFile(PathBuf),
    /// Revoir le travail d'une copie isolée (puis fusionner ou jeter).
    Review(PathBuf),
    /// Une demande à plusieurs agents (fenêtre), comparaison des résultats.
    Fanout,
    Compare,
    /// Ouvrir / fermer le mur d'agents.
    Wall,
    /// Créer une pull request pour la branche (fenêtre, ou page web sans `gh`).
    CreatePr(PathBuf, SyncInfo),
    OpenFile(PathBuf),
    /// Ouvre le fichier dans l'éditeur de la colonne de droite.
    ViewFile(PathBuf),
    /// Retour à l'arborescence.
    CloseFile,
    SaveFile,
    /// Navigation demandée malgré des changements non enregistrés : Some(true) = enregistrer d'abord.
    ResolvePending(Option<bool>),
    ReloadFile,
    InsertPath(PathBuf),
    CopyPath(PathBuf),
    CdTo(PathBuf),
    AddSpaceDialog,
    Settings,
    SelectChange(String),
    /// Annuler les modifications d'un fichier (après confirmation).
    Discard(PathBuf, String, char),
    /// Cocher / décocher un fichier pour le commit.
    Pick(String, bool),
    /// Commit (puis envoi si true).
    Commit(bool),
    /// Branche, stash, récupération… (voir dev_git.rs).
    Git(GitOp),
    /// Envoyer les commits (après confirmation si réglé ainsi).
    Push,
    /// Récupérer les commits distants (avance rapide seulement).
    Pull,
    RefreshGit,
    Palette,
    /// Enregistrement automatique (sans effet si rien n'a changé).
    AutoSave,
}

pub(super) struct DevState {
    /// Panneau → (space, agent détecté).
    pub(super) pane_space: HashMap<u64, PathBuf>,
    pub(super) pane_agent: HashMap<u64, String>,
    /// Programme au premier plan (s'il ne s'agit pas du shell).
    pane_fg: HashMap<u64, String>,
    /// Panneaux déjà examinés (un panneau sans dossier connu ne relance pas l'analyse).
    scanned: HashSet<u64>,
    last_scan: f64,
    expanded: HashSet<PathBuf>,
    dir_cache: HashMap<PathBuf, (Vec<FsEntry>, f64)>,
    selected_file: Option<PathBuf>,
    agents: Vec<AgentDef>,
    agents_rx: Option<Receiver<Vec<AgentDef>>>,
    /// Date de la dernière recherche des agents installés.
    agents_at: f64,
    /// Hôtes de ~/.ssh/config (relus à l'ouverture du menu des machines).
    ssh_hosts: Vec<String>,
    ssh_hosts_at: Option<f64>,
    agents_extra_sig: Option<String>,
    picker: Option<SpacePicker>,
    // --- git ---
    git: Option<GitStatus>,
    git_rx: Option<Receiver<GitStatus>>,
    pub(super) git_at: f64,
    selected_change: Option<String>,
    diff: Option<(String, Vec<DiffLine>)>,
    diff_rx: Option<Receiver<(String, Vec<DiffLine>)>>,
    commit_msg: String,
    commit_rx: Option<Receiver<Result<String, String>>>,
    /// Modifier le dernier commit au lieu d'en créer un.
    commit_amend: bool,
    /// Envoyer les commits une fois le commit fait.
    push_after_commit: bool,
    /// Fichiers cochés / décochés pour le commit (le reste : valeur par défaut).
    commit_pick: HashMap<String, bool>,
    /// Opération git en cours (branche, stash, récupération…).
    git_op: Option<(GitOp, Receiver<Result<String, String>>)>,
    branches: Vec<git::Branch>,
    branches_rx: Option<Receiver<Vec<git::Branch>>>,
    branch_filter: String,
    /// Dernière récupération automatique (git fetch) ; en cours sans message ?
    fetch_at: f64,
    fetch_quiet: bool,
    /// Changement de branche refusé (changements locaux) : branche visée.
    switch_blocked: Option<String>,
    /// Envoi ou récupération en cours : (envoi ?, résultat).
    sync_rx: Option<(bool, Receiver<Result<String, String>>)>,
    /// Message de commit en cours de rédaction par l'assistant IA.
    commit_ai: Option<crate::ai::Job>,
    /// `gemini-api` installé (cherché une fois).
    gemini_api: Option<bool>,
    /// Tâches du projet actif : (racine, date de lecture, tâches).
    tasks: Option<(PathBuf, f64, Vec<crate::tasks::Task>)>,
    /// État de chaque agent (travail, question, repos).
    agent_track: HashMap<u64, AgentTrack>,
    /// Agents de la session restaurée à reprendre : (panneau, programme).
    resume: Vec<(u64, String)>,
    branch_cache: HashMap<PathBuf, (Option<String>, f64)>,
    // --- éditeur ---
    open_file: Option<OpenFile>,
    /// Fichier qui n'a pas pu être ouvert : (chemin, raison).
    open_error: Option<(PathBuf, String)>,
    /// Image affichée dans la colonne de droite (à la place de l'éditeur).
    image: Option<ImageView>,
    /// Fenêtre « Historique » (graphe git).
    history: Option<history::History>,
    /// `gh` (GitHub CLI) installé (cherché une fois).
    gh: Option<bool>,
    pr: pr::PrWatch,
    pr_dialog: Option<pr::PrDialog>,
    project: Option<project::ProjectCache>,
    ws_launched: Option<(PathBuf, f64)>,
    /// Fenêtre de revue d'une copie isolée.
    review: Option<review::Review>,
    fanout_form: Option<fanout::FanoutForm>,
    /// Dernière demande envoyée à plusieurs agents, et sa fenêtre de comparaison.
    fanout: Option<fanout::Fanout>,
    fanout_compare: bool,
    /// Mur d'agents (aperçu de tous les agents).
    wall: Option<wall::Wall>,
    md_cache: egui_commonmark::CommonMarkCache,
    /// Navigation en attente (fichier modifié non enregistré) : None dedans = retour à la liste.
    pending_nav: Option<Option<PathBuf>>,
    hl_cache: Option<(u64, egui::text::LayoutJob)>,
    /// Ligatures de l'éditeur : (index du caractère, glyphe, couleur).
    lig_overlay: Vec<(usize, crate::ligatures::LigGlyph, Color32)>,
    /// L'éditeur avait le focus à la frame précédente (enregistrement en le quittant).
    editor_had_focus: bool,
    /// L'éditeur a été dessiné à cette frame.
    editor_drawn: bool,
    last_edit: f64,
    /// Fichiers du Space actif pour la recherche : (racine, chemins relatifs).
    /// (racine, [(chemin relatif, même chemin en minuscules)]).
    file_index: Option<FileIndex>,
    file_index_rx: Option<Receiver<FileIndex>>,
    flat_cache: Option<FlatCache>,
    // --- assistance du langage (LSP) ---
    /// Serveur du fichier ouvert : un seul à la fois, et seulement si demandé.
    lsp: Option<crate::lsp::Session>,
    /// Fichier pour lequel aucun serveur n'est installé (on ne réessaie pas).
    lsp_unavailable: Option<PathBuf>,
    /// Empreinte du texte déjà transmis au serveur.
    lsp_sent: u64,
    /// Diagnostics convertis en indices de caractères du texte affiché.
    lsp_marks: Vec<crate::lsp::Mark>,
    /// Demande de complétion en attente : (numéro, début, fin en caractères).
    lsp_pending: Option<(u64, usize, usize)>,
    lsp_seq: u64,
    /// Envoi de la complétion prévu à cette date.
    lsp_due: Option<f64>,
    /// Le serveur n'a pas pu démarrer ou s'est arrêté.
    lsp_error: Option<String>,
    completion: Option<Popup>,
    /// Position du curseur (indice de caractère) à la dernière frame.
    cursor_char: usize,
}

/// Liste de complétion affichée sous le curseur.
struct Popup {
    items: Vec<crate::lsp::Item>,
    sel: usize,
    /// Intervalle remplacé par l'élément choisi (indices de caractères).
    start: usize,
    end: usize,
    /// Position à l'écran du coin supérieur gauche (calculée au dessin).
    anchor: Option<Pos2>,
}

impl DevState {
    pub(super) fn new() -> Self {
        DevState {
            pane_space: HashMap::new(),
            pane_agent: HashMap::new(),
            pane_fg: HashMap::new(),
            scanned: HashSet::new(),
            last_scan: -10.0,
            expanded: HashSet::new(),
            dir_cache: HashMap::new(),
            selected_file: None,
            agents: Vec::new(),
            agents_rx: None,
            agents_at: 0.0,
            ssh_hosts: Vec::new(),
            ssh_hosts_at: None,
            agents_extra_sig: None,
            picker: None,
            git: None,
            git_rx: None,
            git_at: -10.0,
            selected_change: None,
            diff: None,
            diff_rx: None,
            commit_msg: String::new(),
            commit_rx: None,
            commit_amend: false,
            push_after_commit: false,
            git_op: None,
            commit_pick: HashMap::new(),
            branches: Vec::new(),
            branches_rx: None,
            branch_filter: String::new(),
            fetch_at: 0.0,
            fetch_quiet: false,
            switch_blocked: None,
            sync_rx: None,
            commit_ai: None,
            gemini_api: None,
            agent_track: HashMap::new(),
            resume: Vec::new(),
            tasks: None,
            branch_cache: HashMap::new(),
            open_file: None,
            open_error: None,
            image: None,
            history: None,
            gh: None,
            pr: Default::default(),
            pr_dialog: None,
            project: None,
            ws_launched: None,
            review: None,
            fanout_form: None,
            fanout: None,
            fanout_compare: false,
            wall: None,
            md_cache: Default::default(),
            pending_nav: None,
            hl_cache: None,
            lig_overlay: Vec::new(),
            editor_had_focus: false,
            editor_drawn: false,
            last_edit: 0.0,
            file_index: None,
            file_index_rx: None,
            flat_cache: None,
            lsp: None,
            lsp_unavailable: None,
            lsp_sent: 0,
            lsp_marks: Vec::new(),
            lsp_pending: None,
            lsp_seq: 0,
            lsp_due: None,
            lsp_error: None,
            completion: None,
            cursor_char: 0,
        }
    }

    fn list_dir(&mut self, dir: &Path, time: f64, hidden: bool) -> Vec<FsEntry> {
        if let Some((entries, at)) = self.dir_cache.get(dir) {
            if time - at < DIR_TTL {
                return entries.clone();
            }
        }
        let entries = read_dir_sorted(dir, hidden);
        self.dir_cache.insert(dir.to_path_buf(), (entries.clone(), time));
        entries
    }

    /// Lignes visibles de l'arborescence : (profondeur, entrée).
    fn flatten(&mut self, root: &Path, time: f64, hidden: bool) -> Vec<(usize, FsEntry)> {
        // Recalculé au plus deux fois par seconde (ou après un clic sur un dossier).
        let key = (root.to_path_buf(), hidden, self.expanded.len());
        if let Some((k, at, rows)) = &self.flat_cache {
            if *k == key && time - at < 0.5 {
                return rows.clone();
            }
        }
        let rows = self.flatten_now(root, time, hidden);
        self.flat_cache = Some((key, time, rows.clone()));
        rows
    }

    fn flatten_now(&mut self, root: &Path, time: f64, hidden: bool) -> Vec<(usize, FsEntry)> {
        let mut out = Vec::new();
        let mut stack: Vec<(usize, FsEntry)> = self.list_dir(root, time, hidden).into_iter().rev().map(|e| (0, e)).collect();
        while let Some((depth, e)) = stack.pop() {
            if e.is_dir && self.expanded.contains(&e.path) && depth < 32 {
                let children = self.list_dir(&e.path, time, hidden);
                stack.extend(children.into_iter().rev().map(|c| (depth + 1, c)));
            }
            out.push((depth, e));
            if out.len() > 50_000 {
                break;
            }
        }
        out
    }

    fn branch(&mut self, root: &Path, time: f64) -> Option<String> {
        if let Some((b, at)) = self.branch_cache.get(root) {
            if time - at < 2.0 {
                return b.clone();
            }
        }
        let b = git_branch(root);
        self.branch_cache.insert(root.to_path_buf(), (b.clone(), time));
        b
    }
}

fn read_dir_sorted(dir: &Path, hidden: bool) -> Vec<FsEntry> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut entries: Vec<FsEntry> = rd
        .flatten()
        .take(MAX_ENTRIES)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if name == ".git" || (!hidden && name.starts_with('.')) {
                return None;
            }
            let path = e.path();
            // `metadata` suit les liens symboliques (un lien vers un dossier est un dossier).
            let is_dir = std::fs::metadata(&path).map(|m| m.is_dir()).unwrap_or(false);
            Some(FsEntry { path, name, is_dir })
        })
        .collect();
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    entries
}

/// Racine git d'un dossier (le dossier lui-même hors dépôt).
pub(super) fn space_of(dir: &Path) -> PathBuf {
    let home = dirs::home_dir();
    for d in dir.ancestors() {
        if d.join(".git").exists() {
            // Le dossier personnel versionné (dotfiles) ne doit pas tout avaler.
            if home.as_deref() == Some(d) && dir != d {
                break;
            }
            return d.to_path_buf();
        }
        if home.as_deref() == Some(d) {
            break;
        }
    }
    dir.to_path_buf()
}

/// Branche courante, lue directement dans `.git/HEAD` (sans lancer git).
fn git_branch(root: &Path) -> Option<String> {
    let dotgit = root.join(".git");
    let gitdir = if dotgit.is_file() {
        let txt = std::fs::read_to_string(&dotgit).ok()?;
        let p = PathBuf::from(txt.trim().strip_prefix("gitdir:")?.trim());
        if p.is_absolute() { p } else { root.join(p) }
    } else if dotgit.is_dir() {
        dotgit
    } else {
        return None;
    };
    let head = std::fs::read_to_string(gitdir.join("HEAD")).ok()?;
    let head = head.trim();
    match head.strip_prefix("ref: refs/heads/") {
        Some(b) => Some(b.to_string()),
        None => Some(head.chars().take(7).collect()),
    }
}

fn display_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.display().to_string())
}

/// Chemin avec « ~ » pour le dossier personnel.
pub(super) fn tilde(path: &Path) -> String {
    // Mode présentation : seulement le nom du dossier (ni utilisateur ni arborescence).
    if platform::HIDE_PATHS.load(std::sync::atomic::Ordering::Relaxed) {
        return display_name(path);
    }
    if let Some(home) = dirs::home_dir() {
        if let Ok(rest) = path.strip_prefix(&home) {
            let r = rest.display().to_string();
            return if r.is_empty() { "~".into() } else { format!("~/{r}") };
        }
    }
    path.display().to_string()
}

/// Texte sur une ligne, raccourci par « … » s'il dépasse `max_w` (jamais de chevauchement).
fn fit_text(ui: &egui::Ui, text: impl Into<String>, font: egui::FontId, color: Color32, max_w: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.into(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_w.max(1.0));
    ui.fonts(|f| f.layout_job(job))
}

/// Bouton plat dessiné : trois commits et une branche (icône « historique »).
fn graph_button(ui: &mut egui::Ui, fg: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
    let col = if resp.hovered() { fg } else { fg.gamma_multiply(0.7) };
    if resp.hovered() {
        ui.painter().rect_filled(rect, 4.0, fg.gamma_multiply(0.08));
    }
    let p = ui.painter();
    let s = Stroke::new(1.4_f32, col);
    let (x0, x1) = (rect.left() + 7.0, rect.left() + 13.5);
    let (y0, y1, y2) = (rect.top() + 4.5, rect.center().y, rect.bottom() - 4.5);
    p.line_segment([Pos2::new(x0, y0), Pos2::new(x0, y2)], s);
    p.add(egui::epaint::CubicBezierShape::from_points_stroke([Pos2::new(x0, y2 - 2.0), Pos2::new(x0, y1), Pos2::new(x1, y1 + 1.0), Pos2::new(x1, y1)], false, Color32::TRANSPARENT, s));
    for c in [Pos2::new(x0, y0), Pos2::new(x0, y2)] {
        p.circle_filled(c, 2.2, col);
    }
    p.circle_stroke(Pos2::new(x1, y1), 2.2, s);
    resp
}

/// Nom de programme sans surprise (vient du fichier de session).
fn safe_bin(b: &str) -> bool {
    !b.is_empty() && b.len() <= 64 && !b.starts_with('-') && b.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// Commandes de reprise d'un agent : (dernière conversation, liste à choisir).
/// Options vérifiées sur chaque outil ; sans option connue, None (simple relance).
/// `custom` : lignes « agent last = commande » / « agent pick = commande » des réglages.
pub(super) fn resume_commands(bin: &str, custom: &str) -> (Option<String>, Option<String>) {
    let (mut last, mut pick): (Option<String>, Option<String>) = match bin {
        "claude" => (Some("claude --continue".into()), Some("claude --resume".into())),
        "codex" => (Some("codex resume --last".into()), Some("codex resume".into())),
        "opencode" => (Some("opencode --continue".into()), None),
        "agy" => (Some("agy --continue".into()), None),
        _ => (None, None),
    };
    for line in custom.lines() {
        let Some((key, cmd)) = line.split_once('=') else { continue };
        let mut k = key.split_whitespace();
        let (Some(b), Some(kind), None) = (k.next(), k.next(), k.next()) else { continue };
        let cmd = cmd.trim();
        if b != bin || cmd.is_empty() || cmd.chars().any(|c| c.is_control()) {
            continue;
        }
        match kind {
            "last" => last = Some(cmd.to_string()),
            "pick" => pick = Some(cmd.to_string()),
            _ => {}
        }
    }
    (last, pick)
}

/// Commande à lancer pour un choix de reprise (repli : nouvelle conversation).
pub(super) fn resume_command(bin: &str, choice: crate::config::ResumeChoice, custom: &str) -> String {
    let (last, pick) = resume_commands(bin, custom);
    match choice {
        crate::config::ResumeChoice::Last => last,
        crate::config::ResumeChoice::Pick => pick,
        crate::config::ResumeChoice::New => None,
    }
    .unwrap_or_else(|| bin.to_string())
}

/// Bouton plat dessiné : quatre tuiles (mur d'agents).
fn wall_button(ui: &mut egui::Ui, fg: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
    let col = if resp.hovered() { fg } else { fg.gamma_multiply(0.7) };
    if resp.hovered() {
        ui.painter().rect_filled(rect, 4.0, fg.gamma_multiply(0.08));
    }
    let r = rect.shrink(4.0);
    let h = r.width() / 2.0 - 1.0;
    for (dx, dy) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
        let min = r.min + Vec2::new(dx * (h + 2.0), dy * (h + 2.0));
        ui.painter().rect_stroke(Rect::from_min_size(min, Vec2::splat(h)), 1.5, Stroke::new(1.2_f32, col), egui::StrokeKind::Inside);
    }
    resp
}

/// Petit arc qui tourne : « au travail », sans texte.
fn paint_spinner(painter: &egui::Painter, center: Pos2, r: f32, color: Color32, time: f64) {
    let start = (time * 5.0) as f32;
    let pts: Vec<Pos2> = (0..=16).map(|i| start + i as f32 / 16.0 * std::f32::consts::PI * 1.5).map(|a| center + Vec2::new(a.cos(), a.sin()) * r).collect();
    painter.add(egui::Shape::line(pts, Stroke::new(1.6_f32, color)));
}

fn fmt_ago(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        _ => format!("{}j", secs / 86_400),
    }
}

/// Couleur stable d'un Space (pastille).
fn space_color(theme: &Theme, path: &Path) -> Color32 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut h);
    let palette = [2usize, 3, 4, 5, 6, 10, 11, 12, 13, 14];
    rgb(theme.ansi[palette[(h.finish() % palette.len() as u64) as usize]])
}

/// Chemin prêt à taper dans un shell (guillemets si besoin). `cmd` : le shell
/// est cmd.exe (sinon PowerShell sous Windows, sh/bash/zsh/fish ailleurs).
///
/// None si le chemin contient un caractère de contrôle : un retour à la ligne
/// dans un nom de fichier piégé validerait la ligne et lancerait la suite.
fn shell_quote(s: &str, cmd: bool) -> Option<String> {
    if s.chars().any(|c| c.is_control()) {
        return None;
    }
    // cmd : un guillemet fermerait la chaîne, et rien ne l'échappe de façon sûre.
    if cfg!(windows) && cmd && s.contains('"') {
        return None;
    }
    Some(if s.chars().all(|c| c.is_alphanumeric() || "/._-+~:@,=".contains(c) || (cfg!(windows) && c == '\\')) {
        s.to_string()
    } else if cfg!(windows) && cmd {
        // Les noms de fichiers Windows ne peuvent pas contenir de guillemet.
        format!("\"{s}\"")
    } else {
        // Apostrophes : aucune substitution ($(), `…`) ni en sh ni en PowerShell.
        // PowerShell traite aussi ‘ ’ ‚ ‛ comme des apostrophes : on les double toutes.
        let escaped = if cfg!(windows) {
            s.chars().fold(String::with_capacity(s.len() + 8), |mut o, c| {
                o.push(c);
                if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
                    o.push(c);
                }
                o
            })
        } else {
            s.replace('\'', "'\\''")
        };
        format!("'{escaped}'")
    })
}

/// Les lettres de `q` apparaissent-elles dans l'ordre dans `s` (« mrs » → main.rs) ?
fn subsequence(q: &str, s: &str) -> bool {
    let mut it = s.chars();
    q.chars().filter(|c| !c.is_whitespace()).all(|c| it.any(|x| x == c))
}

/// Dossiers jamais indexés (dépendances, résultats de compilation).
const SKIP_DIRS: &[&str] = &[".git", "node_modules", "target", "dist", "build", ".next", ".nuxt", "__pycache__", ".venv", "venv", ".tox", "vendor", ".gradle", ".idea", ".cache", "coverage", ".pytest_cache", ".mypy_cache", "Pods"];

/// Fichiers d'un projet (chemins relatifs, « / »), au plus 30 000.
fn index_files(root: &Path, hidden: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if (!hidden && name.starts_with('.')) || SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            // Pas de suivi des liens symboliques : pas de boucle possible.
            let Ok(ft) = e.file_type() else { continue };
            let path = e.path();
            if ft.is_dir() {
                if stack.len() < 10_000 {
                    stack.push(path);
                }
            } else if let Ok(rel) = path.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
                if out.len() >= 30_000 {
                    return out;
                }
            }
        }
    }
    out.sort();
    out
}

// ---------------------------------------------------------------------------
// Agents
// ---------------------------------------------------------------------------

/// Dossiers où les installeurs d'outils d'IA déposent souvent leurs commandes,
/// absents du PATH d'une session graphique lancée depuis le menu.
fn extra_bin_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(h) = dirs::home_dir() {
        for d in [".local/bin", ".npm-global/bin", ".bun/bin", ".cargo/bin", ".opencode/bin", ".claude/local", ".deno/bin", ".volta/bin", "bin", ".yarn/bin", ".amp/bin"] {
            v.push(h.join(d));
        }
        if let Ok(rd) = std::fs::read_dir(h.join(".nvm/versions/node")) {
            for e in rd.flatten() {
                v.push(e.path().join("bin"));
            }
        }
    }
    if cfg!(windows) {
        if let Some(d) = std::env::var_os("APPDATA") {
            v.push(PathBuf::from(d).join("npm"));
        }
    } else {
        v.push(PathBuf::from("/usr/local/bin"));
        v.push(PathBuf::from("/opt/homebrew/bin"));
    }
    v
}

fn find_bin(name: &str, extra: &[PathBuf]) -> bool {
    if platform::which(name).is_some() {
        return true;
    }
    let exts: &[&str] = if cfg!(windows) { &[".exe", ".cmd", ".bat", ".ps1", ""] } else { &[""] };
    extra.iter().any(|d| exts.iter().any(|e| d.join(format!("{name}{e}")).is_file()))
}

/// Agents supplémentaires de la configuration : « Nom = commande » par ligne.
pub(super) fn parse_extra_agents(text: &str) -> Vec<AgentDef> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let (name, cmd) = match l.split_once('=') {
                Some((n, c)) => (n.trim().to_string(), c.trim().to_string()),
                None => (l.to_string(), l.to_string()),
            };
            let bin = program_of(&cmd)?;
            (!cmd.is_empty()).then_some(AgentDef { name: if name.is_empty() { bin.clone() } else { name }, command: cmd, bin })
        })
        .collect()
}

/// Nom du programme d'une ligne de commande (« npx @x/codex --y » → « codex »).
pub(super) fn program_of(cmd: &str) -> Option<String> {
    let mut words = cmd.split_whitespace().filter(|w| !w.contains('=') || w.starts_with('-'));
    let mut first = words.next()?;
    let base = |w: &str| {
        let w = w.rsplit(['/', '\\']).next().unwrap_or(w).to_ascii_lowercase();
        let w = w.split('@').next().unwrap_or(&w).to_string();
        w.trim_end_matches(".exe").trim_end_matches(".cmd").trim_end_matches(".ps1").to_string()
    };
    while matches!(base(first).as_str(), "npx" | "bunx" | "pnpx" | "uvx" | "pipx" | "sudo" | "env" | "time" | "exec" | "node" | "bun" | "deno") {
        match words.find(|w| !w.starts_with('-')) {
            Some(w) => first = w,
            None => break,
        }
    }
    let b = base(first);
    (!b.is_empty()).then_some(b)
}

/// Détection des agents installés (fil séparé : lecture de nombreux dossiers).
fn detect_agents(extra_text: String) -> Receiver<Vec<AgentDef>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let dirs = extra_bin_dirs();
        let mut found: Vec<AgentDef> = KNOWN_AGENTS
            .iter()
            .filter(|(bin, _)| find_bin(bin, &dirs))
            .map(|(bin, name)| AgentDef { name: name.to_string(), command: bin.to_string(), bin: bin.to_string() })
            .collect();
        for a in parse_extra_agents(&extra_text) {
            if let Some(existing) = found.iter_mut().find(|f| f.bin == a.bin) {
                *existing = a;
            } else {
                found.push(a);
            }
        }
        let _ = tx.send(found);
    });
    rx
}

// ---------------------------------------------------------------------------
// git (fils séparés)
// ---------------------------------------------------------------------------

fn git_cmd(root: &Path) -> std::process::Command {
    let mut c = platform::hidden_command("git");
    c.current_dir(root).env("GIT_OPTIONAL_LOCKS", "0").env("LC_ALL", "C");
    c
}

/// Analyse de `git status --porcelain=v1 -z`.
pub(super) fn parse_status(out: &[u8]) -> Vec<Change> {
    let mut changes = Vec::new();
    let mut parts = out.split(|b| *b == 0).filter(|p| !p.is_empty());
    while let Some(p) = parts.next() {
        if p.len() < 4 {
            continue;
        }
        let (x, y) = (p[0] as char, p[1] as char);
        let path = String::from_utf8_lossy(&p[3..]).to_string();
        let orig = if x == 'R' || x == 'C' { parts.next().map(|o| String::from_utf8_lossy(o).to_string()) } else { None };
        let (code, staged) = match (x, y) {
            ('?', '?') => ('?', false),
            ('U', _) | (_, 'U') | ('A', 'A') | ('D', 'D') => ('U', false),
            (x, ' ') => (x, true),
            (_, y) => (y, x != ' '),
        };
        changes.push(Change { path, code, staged, added: 0, removed: 0, orig: orig.filter(|_| x == 'R') });
    }
    changes
}

/// `git diff --numstat` : ajouts / suppressions par fichier.
fn parse_numstat(out: &str, changes: &mut [Change]) {
    for line in out.lines() {
        let mut it = line.splitn(3, '\t');
        let (Some(a), Some(r), Some(p)) = (it.next(), it.next(), it.next()) else { continue };
        // Renommage : « ancien => nouveau » ou « dir/{a => b} ».
        let p = p.rsplit(" => ").next().unwrap_or(p).replace(['{', '}'], "");
        if let Some(c) = changes.iter_mut().find(|c| c.path == p || c.path.ends_with(&p)) {
            c.added += a.parse().unwrap_or(0);
            c.removed += r.parse().unwrap_or(0);
        }
    }
}

/// Lignes d'un nouveau fichier : (date de modification, taille, lignes).
type LineCount = (std::time::SystemTime, u64, usize);

fn spawn_git_status(root: PathBuf) -> Receiver<GitStatus> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut st = GitStatus { root: root.clone(), ..Default::default() };
        match git_cmd(&root).args(["status", "-b", "--porcelain=v1", "-z", "--untracked-files=all"]).output() {
            Ok(o) if o.status.success() => {
                // Première entrée : la branche (« ## main...origin/main [ahead 1] »).
                let mut body = &o.stdout[..];
                if body.starts_with(b"## ") {
                    let end = body.iter().position(|b| *b == 0).unwrap_or(body.len());
                    st.sync = parse_branch_header(&String::from_utf8_lossy(&body[..end]));
                    body = &body[(end + 1).min(body.len())..];
                }
                if let Some(s) = st.sync.as_mut().filter(|s| s.upstream.is_none()) {
                    if let Ok(r) = git_cmd(&root).arg("remote").output() {
                        let names = String::from_utf8_lossy(&r.stdout);
                        let names: Vec<&str> = names.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
                        s.remote = names.iter().find(|n| **n == "origin").or(names.first()).map(|n| n.to_string());
                    }
                }
                st.changes = parse_status(body);
                st.stash = git::stash_count(&root);
                for args in [&["diff", "--numstat"][..], &["diff", "--cached", "--numstat"][..]] {
                    if let Ok(o) = git_cmd(&root).args(args).output() {
                        parse_numstat(&String::from_utf8_lossy(&o.stdout), &mut st.changes);
                    }
                }
                // Lignes des nouveaux fichiers : seulement les petits, et pas des milliers.
                // Gardées en mémoire tant que le fichier ne change pas (le statut est
                // relu toutes les quelques secondes).
                static LINES: std::sync::Mutex<Option<HashMap<PathBuf, LineCount>>> = std::sync::Mutex::new(None);
                let mut cache = LINES.lock().unwrap_or_else(|e| e.into_inner());
                let cache = cache.get_or_insert_with(HashMap::new);
                if cache.len() > 5000 {
                    cache.clear();
                }
                for c in st.changes.iter_mut().filter(|c| c.code == '?').take(300) {
                    let p = root.join(&c.path);
                    let Ok(m) = std::fs::metadata(&p) else { continue };
                    if m.len() > 512 * 1024 {
                        continue;
                    }
                    let mtime = m.modified().unwrap_or(std::time::UNIX_EPOCH);
                    match cache.get(&p) {
                        Some((t, len, n)) if *t == mtime && *len == m.len() => c.added = *n,
                        _ => {
                            if let Ok(text) = std::fs::read_to_string(&p) {
                                c.added = text.lines().count();
                                cache.insert(p, (mtime, m.len(), c.added));
                            }
                        }
                    }
                }
            }
            Ok(o) => st.error = Some(String::from_utf8_lossy(&o.stderr).trim().to_string()),
            Err(_) => st.error = Some(t("git est introuvable").to_string()),
        }
        let _ = tx.send(st);
    });
    rx
}

pub(super) fn parse_diff(text: &str) -> Vec<DiffLine> {
    let mut out = Vec::new();
    let (mut old, mut new) = (0usize, 0usize);
    let mut in_hunk = false;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("@@") {
            // @@ -a,b +c,d @@ contexte
            let mut it = rest.split_whitespace();
            old = it.next().and_then(|s| s.trim_start_matches('-').split(',').next()?.parse().ok()).unwrap_or(1);
            new = it.next().and_then(|s| s.trim_start_matches('+').split(',').next()?.parse().ok()).unwrap_or(1);
            out.push(DiffLine::Hunk(line.to_string()));
            in_hunk = true;
        } else if !in_hunk {
            continue;
        } else if let Some(l) = line.strip_prefix('+') {
            out.push(DiffLine::Add(Some(new), l.to_string()));
            new += 1;
        } else if let Some(l) = line.strip_prefix('-') {
            out.push(DiffLine::Del(Some(old), l.to_string()));
            old += 1;
        } else if line.starts_with('\\') {
            continue;
        } else {
            out.push(DiffLine::Ctx(Some(new), line.strip_prefix(' ').unwrap_or(line).to_string()));
            old += 1;
            new += 1;
        }
        if out.len() > 20_000 {
            break;
        }
    }
    out
}

fn spawn_git_diff(root: PathBuf, change: Change) -> Receiver<(String, Vec<DiffLine>)> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let too_big = std::fs::metadata(root.join(&change.path)).is_ok_and(|m| m.len() > 4 * 1024 * 1024);
        let lines = if change.code == '?' && too_big {
            vec![DiffLine::Hunk(t("Fichier trop gros pour être affiché").to_string())]
        } else if change.code == '?' {
            match std::fs::read(root.join(&change.path)) {
                Ok(b) if b.contains(&0) => vec![DiffLine::Hunk(t("Fichier binaire").to_string())],
                Ok(b) => String::from_utf8_lossy(&b).lines().take(5000).enumerate().map(|(i, l)| DiffLine::Add(Some(i + 1), l.to_string())).collect(),
                Err(e) => vec![DiffLine::Hunk(e.to_string())],
            }
        } else {
            let mut text = String::new();
            for cached in [false, true] {
                let mut c = git_cmd(&root);
                c.args(["diff", "--no-color", "--no-ext-diff"]);
                if cached {
                    c.arg("--cached");
                }
                c.arg("--").arg(&change.path);
                if let Ok(o) = c.output() {
                    text.push_str(&String::from_utf8_lossy(&o.stdout));
                }
            }
            let lines = parse_diff(&text);
            if lines.is_empty() {
                vec![DiffLine::Hunk(t("Aucune différence textuelle").to_string())]
            } else {
                lines
            }
        };
        let _ = tx.send((change.path, lines));
    });
    rx
}

/// Commit : les fichiers déjà indexés s'il y en a, sinon tous les changements.
/// Nom de fichier qui contient probablement des secrets.
pub(super) fn looks_secret(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path).to_ascii_lowercase();
    let exts = [".pem", ".key", ".p12", ".pfx", ".jks", ".keystore", ".kdbx", ".ppk"];
    (name.starts_with(".env") && !name.ends_with(".example") && !name.ends_with(".sample") && !name.ends_with(".template"))
        || exts.iter().any(|e| name.ends_with(e))
        || matches!(name.as_str(), "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa" | ".npmrc" | ".pypirc" | ".netrc" | "credentials" | "credentials.json" | "secrets.json" | "service-account.json")
}

/// Nom de branche ou d'étiquette sans surprise pour git et pour le shell.
fn safe_ref(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('-') && !s.contains("..") && s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c))
}

/// Copie isolée du dépôt de `dir` pour un agent : `<projet>.worktrees/<agent>-<n>`
/// à côté du projet, sur une nouvelle branche `novaterm/<agent>-<n>`.
/// Les agents travaillent ainsi en parallèle sans se marcher dessus.
pub(super) fn create_worktree(dir: &Path, agent: &str) -> Result<(PathBuf, String), String> {
    let out = |args: &[&str], at: &Path| -> Result<String, String> {
        let o = git_cmd(at).args(args).output().map_err(|_| t("git est introuvable").to_string())?;
        if o.status.success() {
            Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
        } else {
            Err(String::from_utf8_lossy(&o.stderr).trim().to_string())
        }
    };
    let root = PathBuf::from(out(&["rev-parse", "--show-toplevel"], dir).map_err(|_| t("Ce dossier n'est pas un dépôt git").to_string())?);
    out(&["rev-parse", "--verify", "-q", "HEAD"], &root).map_err(|_| t("Le dépôt n'a encore aucun commit").to_string())?;
    let repo = root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "projet".into());
    let base = root.parent().unwrap_or(&root).join(format!("{repo}.worktrees"));
    let tag: String = agent.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    let tag = if tag.trim_matches('-').is_empty() { "agent".to_string() } else { tag.trim_matches('-').to_string() };
    for n in 1..1000 {
        let path = base.join(format!("{tag}-{n}"));
        let branch = format!("novaterm/{tag}-{n}");
        if path.exists() || out(&["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")], &root).is_ok() {
            continue;
        }
        std::fs::create_dir_all(&base).map_err(|e| e.to_string())?;
        out(&["worktree", "add", "-q", "-b", &branch, &path.display().to_string()], &root)?;
        return Ok((path, branch));
    }
    Err(t("Trop de copies isolées : supprimez-en quelques-unes").to_string())
}

/// Copie isolée (worktree) : (dépôt principal, branche). None pour un dépôt ordinaire.
pub(super) fn worktree_info(root: &Path) -> Option<(PathBuf, String)> {
    if !root.join(".git").is_file() {
        return None;
    }
    let get = |args: &[&str]| git_cmd(root).args(args).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let common = PathBuf::from(get(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?);
    let main = common.parent()?.to_path_buf();
    let branch = get(&["rev-parse", "--abbrev-ref", "HEAD"]).filter(|b| safe_ref(b))?;
    Some((main, branch))
}

/// Supprime une copie isolée. git refuse si elle contient du travail non commité
/// ou des fichiers nouveaux ; la branche n'est supprimée que si elle est fusionnée.
pub(super) fn remove_worktree(root: &Path) -> Result<String, String> {
    let (main, branch) = worktree_info(root).ok_or_else(|| t("Ce n'est pas une copie isolée").to_string())?;
    let o = git_cmd(&main).args(["worktree", "remove", &root.display().to_string()]).output().map_err(|_| t("git est introuvable").to_string())?;
    if !o.status.success() {
        return Err(crate::i18n::tf("Copie non supprimée (travail non commité ?) : {}", &[&String::from_utf8_lossy(&o.stderr).trim()]));
    }
    let b = git_cmd(&main).args(["branch", "-d", &branch]).output();
    Ok(if b.is_ok_and(|o| o.status.success()) {
        crate::i18n::tf("Copie supprimée, branche {} aussi (déjà fusionnée)", &[&branch])
    } else {
        crate::i18n::tf("Copie supprimée ; branche {} gardée (pas encore fusionnée)", &[&branch])
    })
}

/// Chemin relatif sûr (ni absolu, ni « .. ») : il vient de `git status`, mais on
/// s'assure qu'une suppression reste dans le dépôt.
pub(super) fn inside_repo(path: &str) -> bool {
    let p = Path::new(path);
    !path.is_empty() && p.is_relative() && p.components().all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// Annule les modifications d'un fichier. Fichier nouveau : supprimé.
pub(super) fn discard_change(root: &Path, path: &str, code: char) -> Result<(), String> {
    if !inside_repo(path.trim_end_matches('/')) {
        return Err(t("Chemin refusé").to_string());
    }
    let run = |args: &[&str]| -> Result<(), String> {
        let o = git_cmd(root).args(args).output().map_err(|_| t("git est introuvable").to_string())?;
        if o.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&o.stderr).trim().to_string())
        }
    };
    match code {
        '?' => {
            let abs = root.join(path.trim_end_matches('/'));
            let meta = std::fs::symlink_metadata(&abs).map_err(|e| e.to_string())?;
            if meta.is_dir() { std::fs::remove_dir_all(&abs) } else { std::fs::remove_file(&abs) }.map_err(|e| e.to_string())
        }
        'A' => run(&["rm", "-f", "-q", "--", path]),
        'R' | 'C' | 'U' => Err(t("Renommage ou conflit : à régler dans le terminal (git)").to_string()),
        _ => run(&["checkout", "HEAD", "--", path]),
    }
}

/// Commit. `files` : (fichiers à inclure, fichiers à laisser de côté) ; None : l'index
/// tel quel (rien n'est ajouté).
fn spawn_commit(root: PathBuf, message: String, files: Option<(Vec<String>, Vec<String>)>, amend: bool) -> Receiver<Result<String, String>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let run = |args: &[&str]| -> Result<String, String> {
            let o = git_cmd(&root).args(args).output().map_err(|_| t("git est introuvable").to_string())?;
            let out = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            if o.status.success() {
                Ok(out)
            } else {
                Err(out.trim().to_string())
            }
        };
        let res = (|| {
            if let Some((include, exclude)) = &files {
                // Par paquets : une très longue liste ne dépasse pas la taille d'une commande.
                for chunk in exclude.chunks(200) {
                    let mut args = vec!["reset", "-q", "--"];
                    args.extend(chunk.iter().map(String::as_str));
                    // Dépôt sans commit : rien n'était indexé de toute façon.
                    let _ = run(&args);
                }
                for chunk in include.chunks(200) {
                    let mut args = vec!["add", "-A", "--"];
                    args.extend(chunk.iter().map(String::as_str));
                    run(&args)?;
                }
            }
            let out = if amend { run(&["commit", "--amend", "-m", &message])? } else { run(&["commit", "-m", &message])? };
            Ok(out.lines().next().unwrap_or("").to_string())
        })();
        let _ = tx.send(res);
    });
    rx
}

// ---------------------------------------------------------------------------
// Intégration à l'application
// ---------------------------------------------------------------------------

impl NovaApp {
    /// Space de l'onglet `i` (dossier courant de son panneau actif).
    pub(super) fn tab_space(&self, i: usize) -> Option<&PathBuf> {
        let tab = self.tabs.get(i)?;
        self.dev.pane_space.get(&tab.focused).or_else(|| tab.tree.leaves().iter().find_map(|l| self.dev.pane_space.get(l)))
    }

    pub(super) fn active_space(&self) -> Option<PathBuf> {
        self.tab_space(self.active).cloned()
    }

    /// L'onglet est-il affiché dans la barre (filtre par Space) ?
    pub(super) fn dev_tab_visible(&self, i: usize) -> bool {
        if !self.config.dev_mode || !self.config.dev_filter_tabs {
            return true;
        }
        match (self.tab_space(i), self.active_space()) {
            (Some(a), Some(b)) => *a == b,
            _ => true,
        }
    }

    /// Met à jour les Spaces et agents des panneaux (toutes les secondes).
    pub(super) fn dev_scan(&mut self, time: f64) {
        if !self.config.dev_mode {
            return;
        }
        if self.dev.agents_extra_sig.as_deref() != Some(self.config.dev_agents_extra.as_str()) {
            self.dev.agents_extra_sig = Some(self.config.dev_agents_extra.clone());
            self.dev.agents_rx = Some(detect_agents(self.config.dev_agents_extra.clone()));
            self.dev.agents_at = time;
        }
        if let Some(rx) = &self.dev.file_index_rx {
            if let Ok(idx) = rx.try_recv() {
                self.dev.file_index = Some(idx);
                self.dev.file_index_rx = None;
            }
        }
        if let Some(rx) = &self.dev.agents_rx {
            if let Ok(a) = rx.try_recv() {
                self.dev.agents = a;
                self.dev.agents_rx = None;
            }
        }
        self.dev_watch_agents();
        let missing = self.tabs.iter().any(|t| !self.dev.scanned.contains(&t.focused));
        if time - self.dev.last_scan < SCAN_EVERY && !missing {
            return;
        }
        self.dev.last_scan = time;
        let known: Vec<String> = self
            .dev
            .agents
            .iter()
            .map(|a| a.bin.clone())
            .chain(KNOWN_AGENTS.iter().map(|(b, _)| b.to_string()))
            .collect();
        let mut spaces = HashMap::new();
        let mut agents = HashMap::new();
        let mut fgs = HashMap::new();
        for (id, pane) in &self.panes {
            if let Some(cwd) = pane.cwd() {
                spaces.insert(*id, space_of(&cwd));
            } else if let Some(old) = self.dev.pane_space.get(id) {
                spaces.insert(*id, old.clone());
            }
            if pane.exited {
                continue;
            }
            // Commande en cours (intégration shell), sinon programme au premier plan.
            let running = pane.running.and_then(|b| pane.block(b)).and_then(|b| program_of(&b.command));
            let fg_name = pane.foreground_process();
            if let Some(f) = &fg_name {
                fgs.insert(*id, f.clone());
            }
            let fg = fg_name.map(|p| p.to_ascii_lowercase());
            let hit = [running, fg].into_iter().flatten().find(|p| known.iter().any(|k| k == p));
            if let Some(bin) = hit {
                agents.insert(*id, bin);
            }
        }
        self.dev.pane_space = spaces;
        self.dev.pane_agent = agents;
        self.dev.pane_fg = fgs;
        self.dev.scanned = self.panes.keys().copied().collect();
    }

    /// Suit l'état de chaque agent : au travail, attend une réponse, au repos.
    /// Notification quand il finit ou pose une question, si on ne le regarde pas.
    ///
    /// Signes de travail, du plus sûr au moins sûr :
    /// 1. l'indicateur de l'agent (« esc to interrupt », titre animé…) ;
    /// 2. pour un agent qui n'en montre jamais : une sortie continue, hors écho de la
    ///    frappe et redessins provoqués par un clic ou un changement de focus.
    fn dev_watch_agents(&mut self) {
        let focused_window = self.ctx.input(|i| i.focused);
        let visible: Vec<u64> = self.tabs.get(self.active).map(|t| t.tree.leaves()).unwrap_or_default();
        let agents: Vec<(u64, String)> = self.dev.pane_agent.iter().map(|(k, v)| (*k, v.clone())).collect();
        self.dev.agent_track.retain(|id, _| agents.iter().any(|(a, _)| a == id));
        let now = std::time::Instant::now();
        let mut done = Vec::new();
        let mut asking = Vec::new();
        for (id, bin) in agents {
            let Some(p) = self.panes.get(&id) else { continue };
            let tr = self.dev.agent_track.entry(id).or_insert_with(|| AgentTrack::new(p.last_output));
            let quiet = p.last_output.elapsed().as_secs_f32();
            // Indicateur relu quand l'écran a changé (au plus ~3 fois par seconde).
            if p.last_output != tr.marker_read && tr.marker_at.elapsed().as_secs_f32() >= 0.3 {
                tr.marker_read = p.last_output;
                tr.marker_at = now;
                tr.marker = crate::agent_prompt::working(&p.near_cursor_text(14), &p.title);
                tr.has_markers |= tr.marker;
            }
            // Sortie juste après une entrée (écho, redessin) : pas du travail.
            let active = tr.marker || (!tr.has_markers && p.last_own_output.elapsed().as_secs_f32() < 1.5);
            if active {
                tr.work_since.get_or_insert(now);
                tr.last_work = now;
                tr.question = None;
                tr.question_read = None;
            }
            tr.working = active;
            // Au repos : l'écran pose-t-il une question ? (relu seulement s'il a changé)
            if !active && quiet >= 0.8 && tr.question_read != Some(p.last_output) {
                tr.question_read = Some(p.last_output);
                let q = if self.config.dev_agent_questions { crate::agent_prompt::detect(&p.screen_text()) } else { None };
                if q.is_some() && tr.question.is_none() {
                    asking.push((id, bin.clone(), q.as_ref().map(|q| q.text.clone()).unwrap_or_default()));
                }
                tr.question = q;
            }
            // Fin d'une vraie période de travail (assez longue), sans question.
            let settle = if tr.has_markers { 1.5 } else { 3.0 };
            if !active && tr.last_work.elapsed().as_secs_f32() >= settle {
                if let Some(since) = tr.work_since.take() {
                    let min_work = if tr.has_markers { 3.0 } else { 8.0 };
                    if tr.last_work.duration_since(since).as_secs_f32() >= min_work && tr.question.is_none() {
                        done.push((id, bin));
                    }
                }
            }
        }
        // Une question : on prévient (et la fin de travail n'est pas annoncée deux fois).
        // Une question : on prévient (et la fin de travail n'est pas annoncée deux fois).
        for (id, bin, question) in asking {
            done.retain(|(d, _)| *d != id);
            if let Some(tr) = self.dev.agent_track.get_mut(&id) {
                tr.work_since = None;
            }
            // L'onglet montre « ? » tant que la question est là (voir la barre d'onglets).
            if focused_window && visible.contains(&id) {
                continue;
            }
            if !self.config.dev_agent_notify {
                continue;
            }
            let title = crate::i18n::tf("{} attend votre réponse", &[&self.agent_name(&bin)]);
            let body = truncate(&question, 120);
            if !focused_window {
                platform::notify(&title, &body);
                if self.config.notify_sound {
                    platform::play_sound();
                }
            }
            self.toast(format!("{title} · {body}"));
        }
        for (id, bin) in done {
            let seen = focused_window && visible.contains(&id);
            if seen {
                continue;
            }
            if let Some(tab) = self.tabs.iter_mut().find(|t| t.tree.contains(id)) {
                tab.activity = Some(Some(true));
            }
            if !self.config.dev_agent_notify {
                continue;
            }
            let name = self.agent_name(&bin);
            let space = self.dev.pane_space.get(&id).map(|s| display_name(s)).unwrap_or_default();
            let title = crate::i18n::tf("{} a terminé", &[&name]);
            let body = space;
            if !focused_window {
                platform::notify(&title, &body);
                if self.config.notify_sound {
                    platform::play_sound();
                }
            }
            self.toast(format!("{title} · {body}"));
        }
    }

    /// Agent au travail (indicateur, ou sortie récente pour un simple terminal).
    pub(super) fn dev_pane_busy(&self, id: u64) -> bool {
        match self.dev.agent_track.get(&id) {
            Some(t) => t.working,
            None => self.panes.get(&id).is_some_and(|p| p.running.is_some() || p.last_output.elapsed().as_secs_f32() < 1.5),
        }
    }

    /// Aucun agent suivi (rien à vérifier par onglet).
    pub(super) fn dev_no_agents(&self) -> bool {
        self.dev.agent_track.is_empty()
    }

    pub(super) fn dev_pane_asking(&self, id: u64) -> bool {
        self.dev.agent_track.get(&id).is_some_and(|t| !t.working && t.question.is_some())
    }

    pub(super) fn dev_pane_question(&self, id: u64) -> Option<crate::agent_prompt::Question> {
        self.dev.agent_track.get(&id).filter(|t| !t.working).and_then(|t| t.question.clone())
    }

    /// Agent qui tourne dans un panneau (pour la sauvegarde de session).
    pub(super) fn dev_agent_of(&self, id: u64) -> Option<String> {
        self.dev.pane_agent.get(&id).filter(|b| safe_bin(b)).cloned()
    }

    /// Panneau restauré où tournait un agent : reprise proposée ou automatique.
    pub(super) fn dev_offer_resume(&mut self, id: u64, bin: &str) {
        if !safe_bin(bin) {
            return;
        }
        match self.config.dev_resume_agents {
            crate::config::ResumeAgents::Off => {}
            crate::config::ResumeAgents::Ask => self.dev.resume.push((id, bin.to_string())),
            crate::config::ResumeAgents::Auto => self.dev_resume(id, bin, self.config.dev_resume_choice),
        }
    }

    /// Relance l'agent dans son panneau, en reprenant sa dernière conversation si possible.
    fn dev_resume(&mut self, id: u64, bin: &str, choice: crate::config::ResumeChoice) {
        // Seulement un programme réellement installé (le fichier de session n'est pas une commande).
        if !safe_bin(bin) || platform::which(bin).is_none() {
            return;
        }
        if let Some(p) = self.panes.get_mut(&id) {
            p.write_input(format!("{}\r", resume_command(bin, choice, &self.config.dev_resume_custom)).as_bytes());
        }
    }

    /// Nom court d'un panneau : agent, programme en cours, sinon le shell.
    pub(super) fn dev_pane_label(&self, id: u64) -> String {
        if let Some(bin) = self.dev.pane_agent.get(&id) {
            return self.agent_name(bin);
        }
        if let Some(f) = self.dev.pane_fg.get(&id) {
            return f.clone();
        }
        let shell = if self.config.shell.trim().is_empty() { platform::default_shell() } else { self.config.shell.clone() };
        program_of(&shell).unwrap_or_else(|| "shell".into())
    }

    /// Liste des Spaces : ceux ajoutés à la main, puis ceux des onglets ouverts.
    fn dev_spaces(&self) -> Vec<(PathBuf, bool)> {
        let mut out: Vec<(PathBuf, bool)> = self.config.dev_spaces.iter().map(|s| (PathBuf::from(s), true)).collect();
        for i in 0..self.tabs.len() {
            if let Some(s) = self.tab_space(i) {
                if !out.iter().any(|(p, _)| p == s) {
                    out.push((s.clone(), false));
                }
            }
        }
        out
    }

    /// Bouton « colonne de gauche » (barre de titre ou d'onglets). true = cliqué.
    pub(super) fn dev_left_toggle(&self, ui: &mut egui::Ui, fg: Color32) -> bool {
        let tip = crate::i18n::tf("Afficher / masquer la colonne de gauche ({})", &[&self.bindings.first_shortcut(Action::ToggleDevLeft)]);
        top_toggle(ui, TopIcon::Sidebar, "", self.config.dev_left, fg).on_hover_text(tip).clicked()
    }

    /// Boutons Fichiers / Changements (dans un layout de droite à gauche).
    /// Some(true) = Changements cliqué, Some(false) = Fichiers.
    pub(super) fn dev_right_toggles(&self, ui: &mut egui::Ui, fg: Color32, compact: bool) -> Option<bool> {
        let shown = self.config.dev_right;
        let changes = self.config.dev_right_changes;
        let n = self.dev_change_count();
        let (files_label, changes_label) = if compact {
            (String::new(), if n > 0 { n.to_string() } else { String::new() })
        } else {
            (t("Fichiers").to_string(), if n > 0 { format!("{}  {n}", t("Changements")) } else { t("Changements").to_string() })
        };
        let shortcut = self.bindings.first_shortcut(Action::ToggleDevRight);
        let mut out = None;
        if top_toggle(ui, TopIcon::Changes, &changes_label, shown && changes, fg)
            .on_hover_text(crate::i18n::tf("Changements git — cliquer à nouveau pour masquer ({})", &[&shortcut]))
            .clicked()
        {
            out = Some(true);
        }
        if top_toggle(ui, TopIcon::Files, &files_label, shown && !changes, fg)
            .on_hover_text(crate::i18n::tf("Fichiers du projet — cliquer à nouveau pour masquer ({})", &[&shortcut]))
            .clicked()
        {
            out = Some(false);
        }
        out
    }

    /// Bouton déjà actif : masque la colonne ; sinon l'affiche sur cette vue.
    pub(super) fn dev_right_click(&mut self, changes: bool) {
        if self.config.dev_right && self.config.dev_right_changes == changes {
            self.config.dev_right = false;
        } else {
            self.config.dev_right = true;
            self.config.dev_right_changes = changes;
        }
        self.config_dirty = true;
    }

    /// Lance l'indexation des fichiers du Space actif (pour la palette).
    pub(super) fn dev_index_files(&mut self) {
        self.has_gemini_api();
        if !self.config.dev_mode || self.dev.file_index_rx.is_some() {
            return;
        }
        let Some(root) = self.active_space() else { return };
        let hidden = self.config.dev_show_hidden;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let files = index_files(&root, hidden).into_iter().map(|f| { let lower = f.to_lowercase(); (f, lower) }).collect();
            let _ = tx.send((root, files));
        });
        self.dev.file_index_rx = Some(rx);
    }

    pub(super) fn dev_palette_run(&mut self, a: DevPal) {
        match a {
            DevPal::History => self.dev_open_history(),
            DevPal::Fanout => self.dev_open_fanout(),
            DevPal::Wall => self.dev_toggle_wall(),
            DevPal::Compare => self.dev.fanout_compare = self.dev.fanout.is_some(),
            DevPal::Workspace | DevPal::CreateProjectFile => {
                let Some(root) = self.active_space() else {
                    self.toast(t("Aucun projet actif"));
                    return;
                };
                if a == DevPal::Workspace {
                    self.dev_open_workspace(root);
                } else {
                    self.dev_create_project_file(root);
                }
            }
        }
    }

    /// Éléments de la palette propres au mode développeur.
    pub(super) fn dev_palette_items(&self, query: &str) -> Vec<(PaletteItem, String, String)> {
        let q = query.trim().to_lowercase();
        let mut out = Vec::new();
        for (a, label, keys) in DevPal::ALL {
            if fuzzy_match(&q, &format!("{} {keys}", t(label).to_lowercase())) {
                out.push((PaletteItem::Dev(*a), t(label).to_string(), t("Mode développeur").to_string()));
            }
        }
        for (path, _) in self.dev_spaces() {
            let name = display_name(&path);
            if fuzzy_match(&q, &format!("{name} space projet")) {
                out.push((PaletteItem::Space(path.clone()), crate::i18n::tf("◆ Space : {}", &[&name]), tilde(&path)));
            }
        }
        let space = self.active_space();
        if let Some((root, files)) = self.dev.file_index.as_ref().filter(|(r, _)| Some(r) == space.as_ref()) {
            let mut hits: Vec<(u8, &String)> = files
                .iter()
                .filter_map(|(f, lower)| {
                    let name = lower.rsplit('/').next().unwrap_or(lower);
                    // Nom exact, début du nom, dans le nom, dans le chemin.
                    let rank = if name == q {
                        0
                    } else if name.starts_with(&q) {
                        1
                    } else if name.contains(&q) {
                        2
                    } else if fuzzy_match(&q, lower) || subsequence(&q, name) {
                        3
                    } else {
                        return None;
                    };
                    Some((rank, f))
                })
                .collect();
            hits.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.len().cmp(&b.1.len())));
            for (_, f) in hits.into_iter().take(40) {
                let name = f.rsplit('/').next().unwrap_or(f);
                out.push((PaletteItem::File(root.join(f)), name.to_string(), truncate(f, 48)));
            }
        }
        if let Some((_, _, tasks)) = &self.dev.tasks {
            for task in tasks.iter().filter(|t| t.name.to_lowercase().contains(&q) || t.command.contains(&q)).take(8) {
                out.push((PaletteItem::Run(task.command.clone()), format!("▶ {}", task.name), task.command.clone()));
            }
        }
        out.push((PaletteItem::Run(query.trim().to_string()), crate::i18n::tf("›_ Lancer : {}", &[&truncate(query.trim(), 50)]), t("dans le terminal").to_string()));
        if self.dev.gemini_api == Some(true) {
            let cmd_shell = self.shell_is_cmd();
            if let (Some(qq), Some(m)) = (shell_quote(query.trim(), cmd_shell), shell_quote(&self.gemini_model(), cmd_shell)) {
                out.push((PaletteItem::Run(format!("gemini-api generate -m {m} {qq}")), crate::i18n::tf("✦ Demander à Gemini : {}", &[&truncate(query.trim(), 44)]), t("gemini-api, dans le terminal").to_string()));
                out.push((PaletteItem::Run(format!("gemini-api image {qq}")), crate::i18n::tf("✦ Image Gemini : {}", &[&truncate(query.trim(), 44)]), t("fichier créé dans le dossier courant").to_string()));
            }
        }
        out
    }

    pub(super) fn dev_open_path(&mut self, p: PathBuf) {
        if self.config.dev_open_inline {
            self.dev_apply(vec![DevCmd::ViewFile(p)]);
        } else {
            self.dev_apply(vec![DevCmd::OpenFile(p)]);
        }
    }

    pub(super) fn dev_activate_space(&mut self, p: PathBuf) {
        self.dev_apply(vec![DevCmd::ActivateSpace(p)]);
    }

    /// Nombre de fichiers modifiés du Space actif (0 si inconnu).
    pub(super) fn dev_change_count(&self) -> usize {
        let space = self.active_space();
        self.dev.git.as_ref().filter(|g| Some(&g.root) == space.as_ref()).map(|g| g.changes.len()).unwrap_or(0)
    }

    pub(super) fn agent_name(&self, bin: &str) -> String {
        self.dev
            .agents
            .iter()
            .find(|a| a.bin == bin)
            .map(|a| a.name.clone())
            .or_else(|| KNOWN_AGENTS.iter().find(|(b, _)| *b == bin).map(|(_, n)| n.to_string()))
            .unwrap_or_else(|| bin.to_string())
    }

    fn panel_fill(&self) -> Color32 {
        let s = surface_color(&self.theme);
        let a = (self.config.dev_panel_opacity.clamp(0.0, 1.0) * self.config.opacity.clamp(0.15, 1.0) * 255.0) as u8;
        Color32::from_rgba_unmultiplied(s.r(), s.g(), s.b(), a)
    }

    /// Ouvre un onglet dans `dir` et y lance éventuellement une commande.
    fn dev_open_tab(&mut self, dir: PathBuf, command: Option<&str>, title: Option<String>) {
        let dir = Some(dir).filter(|d| d.is_dir()).or_else(|| self.start_cwd());
        if let Some(id) = self.spawn_pane(dir.clone()) {
            let mut tab = Tab::new(id);
            tab.title = title;
            self.tabs.push(tab);
            self.active = self.tabs.len() - 1;
            if let Some(d) = dir {
                self.dev.pane_space.insert(id, space_of(&d));
            }
            if let Some(cmd) = command {
                if let Some(p) = self.panes.get_mut(&id) {
                    p.write_input(format!("{cmd}\r").as_bytes());
                }
            }
        }
    }

    /// Modèle pour les commandes gemini-api : celui de l'assistant s'il utilise
    /// gemini-api, sinon un modèle de l'offre gratuite.
    pub(super) fn gemini_model(&self) -> String {
        let m = self.config.ai_model.trim();
        if self.config.ai_provider == crate::ai::Provider::GeminiCli && !m.is_empty() {
            m.to_string()
        } else {
            crate::ai::Provider::GeminiCli.default_model().to_string()
        }
    }

    pub(super) fn has_gemini_api(&mut self) -> bool {
        *self.dev.gemini_api.get_or_insert_with(|| crate::ai::gemini_api_bin().is_some())
    }

    /// Message de commit rédigé par l'assistant IA (service choisi dans les paramètres).
    fn dev_ai_commit(&mut self, root: PathBuf) {
        if !self.ai_ready() {
            return;
        }
        let run = |args: &[&str]| git_cmd(&root).args(args).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
        let mut diff = run(&["diff", "--cached", "--no-color"]);
        if diff.trim().is_empty() {
            diff = run(&["diff", "HEAD", "--no-color"]);
        }
        if diff.trim().is_empty() {
            // Seulement des fichiers nouveaux : leur liste suffit.
            diff = run(&["status", "--short"]);
        }
        if diff.len() > 20_000 {
            let cut = (20_000..diff.len()).find(|i| diff.is_char_boundary(*i)).unwrap_or(diff.len());
            diff.truncate(cut);
            diff.push_str("\n[…]\n");
        }
        if self.config.ai_confirm {
            // L'utilisateur veut voir ce qui part : on passe par le panneau de l'assistant.
            self.ai_open(crate::ai::Task::CommitMessage { diff });
            return;
        }
        let diff = if self.config.ai_mask_secrets { crate::ai::mask_secrets(&diff).0 } else { diff };
        let ep = crate::ai::Endpoint::new(self.config.ai_provider, &self.config.ai_base_url, &self.config.ai_model);
        let ctx = crate::ai::Context { shell: String::new(), cwd: Some(root.display().to_string()) };
        let system = crate::ai::system_prompt(&ctx, crate::i18n::is_english());
        let msg = crate::ai::Message { role: crate::ai::Role::User, content: crate::ai::commit_message_request(&diff) };
        let repaint = self.ctx.clone();
        self.dev.commit_msg.clear();
        self.dev.commit_ai = Some(crate::ai::start(ep, system, vec![msg], move || repaint.request_repaint()));
    }

    /// Reçoit le message de commit en cours de rédaction.
    fn dev_poll_commit_ai(&mut self) {
        let Some(job) = &self.dev.commit_ai else { return };
        let mut done = None;
        while let Ok(ev) = job.rx.try_recv() {
            match ev {
                crate::ai::Event::Chunk(c) => self.dev.commit_msg.push_str(&c),
                crate::ai::Event::Done => done = Some(None),
                crate::ai::Event::Error(e) => done = Some(Some(e)),
            }
        }
        if let Some(err) = done {
            self.dev.commit_ai = None;
            self.dev.commit_msg = crate::ai::strip_fences(&self.dev.commit_msg);
            if let Some(e) = err {
                self.toast(e);
            }
        }
    }

    /// Relecture de git et des dossiers (après une modification).
    pub(super) fn dev_refresh(&mut self) {
        self.dev.git_at = -10.0;
        self.dev.dir_cache.clear();
        self.dev.flat_cache = None;
    }

    /// Lance l'envoi (déjà confirmé). Les arguments sont recalculés ici.
    pub(super) fn dev_push(&mut self, root: PathBuf, sync: &SyncInfo) {
        if self.dev.sync_rx.is_some() {
            return;
        }
        if let Some(args) = sync.push_args() {
            self.dev.sync_rx = Some((true, spawn_sync(root, args)));
        }
    }

    /// « Commit et pousser » : l'envoi suit le commit (avec confirmation si réglé ainsi).
    fn dev_after_commit_push(&mut self) {
        let Some(st) = &self.dev.git else { return };
        let Some(sync) = st.sync.clone() else { return };
        let root = st.root.clone();
        if sync.push_args().is_none() {
            self.toast(t("Aucun dépôt distant : ajoutez-en un (git remote add origin <adresse>)"));
        } else if self.config.dev_push_confirm {
            self.ask_confirm(ConfirmKind::Push(root, sync), Vec::new());
        } else {
            self.dev_push(root, &sync);
        }
    }

    fn ask_discard(&mut self, root: PathBuf, path: String, code: char) {
        self.ask_confirm(ConfirmKind::Discard(root, path, code), Vec::new());
    }

    /// Nouveau terminal sur la machine choisie (ssh), sinon sur cet ordinateur.
    fn dev_new_terminal(&mut self, dir: PathBuf) {
        let m = self.config.ssh_current.clone();
        match (!m.is_empty()).then(|| crate::ssh::command(&m, self.config.ssh_tmux)).flatten() {
            Some(cmd) => self.dev_open_tab(dir, Some(&cmd), Some(m)),
            None => self.dev_open_tab(dir, None, None),
        }
    }

    /// Machines proposées : celles ajoutées, puis celles de ~/.ssh/config.
    fn dev_machines(&self) -> Vec<String> {
        let mut out: Vec<String> = self.config.ssh_machines.iter().filter(|m| crate::ssh::valid(m)).cloned().collect();
        if self.config.ssh_config_hosts {
            for h in &self.dev.ssh_hosts {
                if !out.contains(h) {
                    out.push(h.clone());
                }
            }
        }
        out
    }

    fn shell_is_cmd(&self) -> bool {
        let shell = if self.config.shell.trim().is_empty() { platform::default_shell() } else { self.config.shell.clone() };
        program_of(&shell).is_some_and(|p| p == "cmd")
    }

    /// Dossier où ouvrir un nouvel onglet en mode développeur.
    pub(super) fn dev_new_tab_dir(&self) -> Option<PathBuf> {
        self.focused_id().and_then(|id| self.panes.get(&id)).and_then(|p| p.cwd()).or_else(|| self.active_space())
    }

    fn dev_apply(&mut self, cmds: Vec<DevCmd>) {
        for c in cmds {
            match c {
                DevCmd::ActivateSpace(dir) => {
                    // Onglet le plus récent de ce Space, sinon un nouveau terminal.
                    match (0..self.tabs.len()).rev().find(|i| self.tab_space(*i) == Some(&dir)) {
                        Some(i) => self.set_active(i),
                        None => self.dev_open_tab(dir, None, None),
                    }
                    self.dev.selected_change = None;
                    self.dev.diff = None;
                }
                DevCmd::NewTerminal(dir) => self.dev_new_terminal(dir),
                DevCmd::AiCommitMsg(root) => self.dev_ai_commit(root),
                DevCmd::Gemini(act, file) => {
                    let dir = file.parent().map(PathBuf::from).unwrap_or_default();
                    match gemini_command(act, &file, &self.gemini_model(), self.shell_is_cmd()) {
                        Some(cmd) => self.dev_open_tab(dir, Some(&cmd), Some("✦ Gemini".into())),
                        None => self.toast(t("Nom de fichier avec des caractères de contrôle : non inséré")),
                    }
                }
                DevCmd::NewLocalTerminal(dir) => self.dev_open_tab(dir, None, None),
                DevCmd::UseMachine(m) => {
                    if self.config.ssh_current != m {
                        self.config.ssh_current = m.clone();
                        self.config_dirty = true;
                    }
                    if !m.is_empty() {
                        let dir = self.dev_new_tab_dir().or_else(dirs::home_dir).unwrap_or_default();
                        self.dev_new_terminal(dir);
                    }
                }
                DevCmd::LaunchAgent(dir, a) => {
                    let name = a.name.clone();
                    self.dev_open_tab(dir, Some(&a.command), Some(name.clone()));
                    self.toast(crate::i18n::tf("{} lancé", &[&name]));
                }
                DevCmd::LaunchAgentIsolated(dir, a) => match create_worktree(&dir, &a.bin) {
                    Ok((path, branch)) => {
                        self.dev_open_tab(path, Some(&a.command), Some(format!("{} ⎇", a.name)));
                        self.toast(crate::i18n::tf("{} travaille dans une copie isolée (branche {})", &[&a.name, &branch]));
                    }
                    Err(e) => self.toast(e),
                },
                DevCmd::RunIn(dir, cmd, title) => self.dev_open_tab(dir, Some(&cmd), Some(title)),
                DevCmd::RemoveWorktree(root) => {
                    match remove_worktree(&root) {
                        Ok(msg) => self.toast(msg),
                        Err(e) => self.toast(e),
                    }
                    self.dev_refresh();
                }
                DevCmd::HideAgent(bin) => {
                    if !self.config.dev_agents_hidden.contains(&bin) {
                        self.config.dev_agents_hidden.push(bin);
                        self.config_dirty = true;
                    }
                }
                DevCmd::PinSpace(p) => {
                    let s = p.display().to_string();
                    if !self.config.dev_spaces.contains(&s) {
                        self.config.dev_spaces.push(s);
                        self.config_dirty = true;
                        self.toast(crate::i18n::tf("Space « {} » ajouté", &[&display_name(&p)]));
                    }
                }
                DevCmd::UnpinSpace(p) => {
                    let s = p.display().to_string();
                    self.config.dev_spaces.retain(|x| *x != s);
                    self.config_dirty = true;
                }
                DevCmd::OpenFolder(p) => open_external(&p.display().to_string()),
                DevCmd::FocusPane(id) => {
                    if let Some(i) = self.tabs.iter().position(|t| t.tree.leaves().contains(&id)) {
                        self.set_active(i);
                        self.set_focus(id);
                    }
                }
                DevCmd::OpenFile(p) => self.open_target(Target::File { path: p, line: None, col: None }),
                DevCmd::ViewFile(p) => self.dev_navigate(Some(p)),
                DevCmd::OpenHistory => self.dev_open_history(),
                DevCmd::Resume(which, choice) => {
                    let all = std::mem::take(&mut self.dev.resume);
                    for (id, bin) in all {
                        if which.is_none_or(|w| w == id) {
                            self.dev_resume(id, &bin, choice);
                        } else {
                            self.dev.resume.push((id, bin));
                        }
                    }
                }
                DevCmd::DismissResume => self.dev.resume.clear(),
                DevCmd::OpenWorkspace(root) => self.dev_open_workspace(root),
                DevCmd::CreateProjectFile(root) => self.dev_create_project_file(root),
                DevCmd::Review(wt) => self.dev_open_review(wt),
                DevCmd::Fanout => self.dev_open_fanout(),
                DevCmd::Wall => self.dev_toggle_wall(),
                DevCmd::Compare => self.dev.fanout_compare = self.dev.fanout.is_some(),
                DevCmd::CreatePr(root, sync) => self.dev_open_pr(root, sync),
                DevCmd::AnswerAgent(id, keys) => {
                    // La question doit être toujours là (pas de touche envoyée « à l'aveugle »).
                    if let Some(tr) = self.dev.agent_track.get_mut(&id).filter(|tr| tr.question.as_ref().is_some_and(|q| q.choices.iter().any(|c| c.keys == keys))) {
                        if let Some(p) = self.panes.get_mut(&id) {
                            p.write_input(keys.as_bytes());
                            // Relu seulement quand l'agent aura de nouveau écrit.
                            tr.question = None;
                            tr.question_read = Some(p.last_output);
                        }
                    }
                }
                DevCmd::CloseFile => self.dev_navigate(None),
                DevCmd::SaveFile => self.dev_save_file(),
                DevCmd::AutoSave => self.dev_save_if_dirty(),
                DevCmd::ReloadFile => {
                    if let Some(f) = &mut self.dev.open_file {
                        if let Err(e) = f.reload() {
                            self.toast(e);
                        }
                    }
                }
                DevCmd::ResolvePending(choice) => {
                    let Some(target) = self.dev.pending_nav.take() else { continue };
                    match choice {
                        None => {}
                        Some(save) => {
                            if save {
                                self.dev_save_file();
                                if self.dev.open_file.as_ref().is_some_and(|f| f.dirty()) {
                                    continue; // échec de l'enregistrement : on reste
                                }
                            }
                            self.dev.open_file = None;
                            self.dev_navigate(target);
                        }
                    }
                }
                DevCmd::InsertPath(p) => {
                    if let Some(id) = self.focused_id() {
                        let base = self.panes.get(&id).and_then(|pane| pane.cwd());
                        let rel = base.as_deref().and_then(|b| p.strip_prefix(b).ok()).filter(|r| !r.as_os_str().is_empty());
                        match shell_quote(&rel.unwrap_or(&p).display().to_string(), self.shell_is_cmd()) {
                            Some(text) => {
                                if let Some(pane) = self.panes.get_mut(&id) {
                                    pane.write_input(format!("{text} ").as_bytes());
                                }
                                self.clear_egui_focus();
                            }
                            None => self.toast(t("Nom de fichier avec des caractères de contrôle : non inséré")),
                        }
                    }
                }
                DevCmd::CopyPath(p) => {
                    self.ctx.copy_text(p.display().to_string());
                    self.toast(t("Chemin copié"));
                }
                DevCmd::CdTo(dir) => {
                    if let Some(id) = self.focused_id() {
                        match shell_quote(&dir.display().to_string(), self.shell_is_cmd()) {
                            Some(q) => self.insert_command(id, &format!("cd {q}"), true),
                            None => self.toast(t("Nom de fichier avec des caractères de contrôle : non inséré")),
                        }
                    }
                }
                DevCmd::AddSpaceDialog => {
                    let start = self.active_space().and_then(|s| s.parent().map(PathBuf::from)).or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("/"));
                    self.dev.picker = Some(SpacePicker { path_text: start.display().to_string(), dir: start, listing: None });
                }
                DevCmd::Settings => {
                    // Directement sur la page du mode développeur (agents, éditeur…).
                    self.settings_ui.page = settings::Page::Dev;
                    self.settings_open = true;
                }
                DevCmd::Discard(root, path, code) => self.ask_discard(root, path, code),
                DevCmd::SelectChange(path) => {
                    self.dev.selected_change = Some(path.clone());
                    if let Some(st) = &self.dev.git {
                        if let Some(c) = st.changes.iter().find(|c| c.path == path) {
                            self.dev.diff_rx = Some(spawn_git_diff(st.root.clone(), c.clone()));
                        }
                    }
                }
                DevCmd::Palette => self.open_palette(PaletteMode::All),
                DevCmd::RefreshGit => {
                    self.dev.git_at = -10.0;
                    self.dev.dir_cache.clear();
                    self.dev.flat_cache = None;
                }
                DevCmd::Commit(push) => {
                    let msg = self.dev.commit_msg.trim().to_string();
                    let Some(st) = &self.dev.git else { continue };
                    if msg.is_empty() {
                        self.toast(t("Écrivez d'abord un message de commit"));
                        continue;
                    }
                    let amend = self.dev.commit_amend;
                    if (st.changes.is_empty() && !amend) || self.dev.commit_rx.is_some() {
                        continue;
                    }
                    // Fichiers cochés : inclus ; décochés : laissés de côté (même s'ils étaient indexés).
                    let (mut include, mut exclude) = (Vec::new(), Vec::new());
                    for c in &st.changes {
                        let list = if self.dev.commit_included(c) { &mut include } else { &mut exclude };
                        list.push(c.path.clone());
                        list.extend(c.orig.clone());
                    }
                    if include.is_empty() && !amend {
                        self.toast(t("Cochez au moins un fichier à commiter"));
                        continue;
                    }
                    self.dev.push_after_commit = push;
                    self.dev.commit_rx = Some(spawn_commit(st.root.clone(), msg, Some((include, exclude)), amend));
                }
                DevCmd::Git(op) => self.dev_git_op(op),
                DevCmd::Pick(path, on) => {
                    self.dev.commit_pick.insert(path, on);
                }
                DevCmd::Push => {
                    let Some(st) = &self.dev.git else { continue };
                    let Some(sync) = st.sync.clone() else { continue };
                    if sync.push_args().is_none() {
                        self.toast(t("Aucun dépôt distant : ajoutez-en un (git remote add origin <adresse>)"));
                    } else if self.config.dev_push_confirm {
                        let root = st.root.clone();
                        self.ask_confirm(ConfirmKind::Push(root, sync), Vec::new());
                    } else {
                        let root = st.root.clone();
                        self.dev_push(root, &sync);
                    }
                }
                DevCmd::Pull => {
                    let Some(st) = &self.dev.git else { continue };
                    if self.dev.sync_rx.is_none() && st.sync.as_ref().is_some_and(|s| s.upstream.is_some()) {
                        let root = st.root.clone();
                        self.dev.sync_rx = Some((false, spawn_sync(root, vec!["pull".into(), "--ff-only".into()])));
                    }
                }
            }
        }
    }

    /// Ouvre un fichier dans l'éditeur (None = retour à l'arborescence), en
    /// protégeant les modifications non enregistrées.
    fn dev_navigate(&mut self, target: Option<PathBuf>) {
        // Enregistrement automatique actif : changer de fichier enregistre le précédent.
        if self.config.editor_autosave != crate::config::AutoSave::Off && self.dev.open_file.as_ref().is_some_and(|f| Some(&f.path) != target.as_ref()) {
            self.dev_save_if_dirty();
        }
        if self.dev.open_file.as_ref().is_some_and(|f| f.dirty() && Some(&f.path) != target.as_ref()) {
            self.dev.pending_nav = Some(target);
            return;
        }
        self.dev.open_error = None;
        self.dev.hl_cache = None;
        match target {
            None => {
                self.dev.open_file = None;
                self.dev.image = None;
            }
            Some(p) => {
                if self.dev.open_file.as_ref().is_some_and(|f| f.path == p) || self.dev.image.as_ref().is_some_and(|i| i.path == p) {
                    return;
                }
                self.dev.image = None;
                if is_image(&p) {
                    self.dev.selected_file = Some(p.clone());
                    self.config.dev_right_changes = false;
                    self.config.dev_right = true;
                    self.config_dirty = true;
                    self.dev.open_file = None;
                    self.dev.image = Some(ImageView::open(&p));
                    return;
                }
                self.dev.selected_file = Some(p.clone());
                self.config.dev_right_changes = false;
                self.config.dev_right = true;
                self.config_dirty = true;
                match OpenFile::open(&p) {
                    Ok(f) => self.dev.open_file = Some(f),
                    Err(e) => {
                        self.dev.open_file = None;
                        self.dev.open_error = Some((p, e));
                    }
                }
            }
        }
    }

    /// Enregistrement automatique : discret, et seulement s'il y a des changements.
    pub(super) fn dev_save_if_dirty(&mut self) {
        if self.dev.open_file.as_ref().is_some_and(|f| f.dirty() && !f.readonly) {
            self.dev_save(false);
        }
    }

    fn dev_save_file(&mut self) {
        self.dev_save(true);
    }

    fn dev_save(&mut self, notify: bool) {
        let Some(f) = &mut self.dev.open_file else { return };
        // Nettoyage sans toucher au texte quand rien n'a changé (pas de « modifié » fantôme).
        if f.dirty() {
            f.tidy(self.config.editor_trim_trailing, self.config.editor_final_newline);
        }
        let name = display_name(&f.path);
        match f.save() {
            Ok(()) => {
                if let Some(s) = self.dev.lsp.as_ref() {
                    if s.path() == f.path {
                        s.save();
                    }
                }
                if notify {
                    self.toast(crate::i18n::tf("{} enregistré", &[&name]));
                }
                self.dev.git_at = -10.0;
            }
            Err(e) => self.toast(crate::i18n::tf("Enregistrement impossible : {}", &[&e])),
        }
    }

    /// Arrête le serveur de langage (fichier fermé, réglage coupé, vue fermée).
    fn dev_lsp_kill(&mut self) {
        self.dev.lsp = None;
        self.dev.lsp_marks.clear();
        self.dev.lsp_pending = None;
        self.dev.lsp_due = None;
        self.dev.completion = None;
    }

    /// Démarre (ou arrête) le serveur selon le fichier ouvert et le réglage.
    /// Rien n'est lancé si l'assistance est désactivée ou si le langage n'est
    /// pas couvert : un simple terminal ne démarre aucun processus.
    fn dev_lsp_sync(&mut self, space: Option<&Path>) {
        if !self.config.editor_lsp || !self.config.dev_right || self.config.dev_right_changes {
            self.dev_lsp_kill();
            self.dev.lsp_unavailable = None;
            self.dev.lsp_error = None;
            return;
        }
        let Some(f) = self.dev.open_file.as_ref() else {
            self.dev_lsp_kill();
            self.dev.lsp_unavailable = None;
            return;
        };
        let (path, ext, len) = (f.path.clone(), f.ext.clone(), f.text.len());
        if self.dev.lsp.as_ref().is_some_and(|s| s.path() == path.as_path()) {
            return;
        }
        self.dev_lsp_kill();
        if !crate::lsp::supports(&ext) || len > crate::lsp::MAX_TEXT || self.dev.lsp_unavailable.as_ref() == Some(&path) {
            self.dev.lsp_unavailable = Some(path);
            return;
        }
        let root = space.map(Path::to_path_buf).or_else(|| path.parent().map(Path::to_path_buf)).unwrap_or_else(|| path.clone());
        let text = self.dev.open_file.as_ref().map(|f| f.text.clone()).unwrap_or_default();
        match crate::lsp::Session::start(&root, &path, text.clone()) {
            Ok(Some(s)) => {
                self.dev.lsp_sent = text_stamp(&text);
                self.dev.lsp = Some(s);
                self.dev.lsp_error = None;
            }
            Ok(None) => self.dev.lsp_unavailable = Some(path),
            Err(e) => {
                self.dev.lsp_unavailable = Some(path);
                self.dev.lsp_error = Some(e);
            }
        }
    }

    /// Envoie le texte au serveur et récupère diagnostics et complétions.
    fn dev_lsp_poll(&mut self, ctx: &egui::Context, time: f64) {
        if self.dev.lsp.is_none() {
            self.dev.lsp_due = None;
            return;
        }
        let ready = self.dev.lsp.as_ref().is_some_and(|s| s.is_ready());
        let events = self.dev.lsp.as_mut().map(|s| s.poll()).unwrap_or_default();
        // Modifications : synchronisation complète, après une courte accalmie.
        if ready && time - self.dev.last_edit >= 0.30 {
            self.dev_lsp_flush();
        }
        if let Some(due) = self.dev.lsp_due {
            if time >= due {
                self.dev.lsp_due = None;
                // La complétion doit porter sur le texte affiché : on envoie
                // d'abord la modification encore en attente.
                self.dev_lsp_flush();
                self.dev_lsp_completion(false);
            } else {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64((due - time).max(0.01)));
            }
        }
        for ev in events {
            match ev {
                crate::lsp::Event::Diagnostics(_, d) => {
                    let same = match (&self.dev.open_file, &self.dev.lsp) {
                        (Some(f), Some(s)) => f.path == s.path(),
                        _ => false,
                    };
                    if same {
                        if let Some(f) = &self.dev.open_file {
                            self.dev.lsp_marks = crate::lsp::char_marks(&f.text, &d);
                        }
                    }
                }
                crate::lsp::Event::Completion(seq, items) => {
                    let Some((pending, start, end)) = self.dev.lsp_pending.take() else { continue };
                    if pending != seq || end != self.dev.cursor_char {
                        continue;
                    }
                    let Some(f) = self.dev.open_file.as_ref() else { continue };
                    let prefix: String = f.text.chars().skip(start).take(end.saturating_sub(start)).collect();
                    let filtered: Vec<_> = items.into_iter().filter(|i| i.matches(&prefix)).take(50).collect();
                    self.dev.completion = (!filtered.is_empty()).then_some(Popup { items: filtered, sel: 0, start, end, anchor: None });
                }
                crate::lsp::Event::Closed(msg) => {
                    self.dev.lsp = None;
                    self.dev.lsp_marks.clear();
                    self.dev.lsp_pending = None;
                    self.dev.completion = None;
                    self.dev.lsp_error = Some(if msg.is_empty() { t("Serveur de langage arrêté").to_string() } else { msg });
                }
                _ => {}
            }
        }
        if self.dev.lsp.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }
    }

    /// Envoie le texte courant au serveur s'il a changé (et si c'est bien le
    /// fichier de la session).
    fn dev_lsp_flush(&mut self) {
        let same = match (&self.dev.open_file, &self.dev.lsp) {
            (Some(f), Some(s)) => f.path == s.path(),
            _ => false,
        };
        if !same {
            return;
        }
        let Some(f) = &self.dev.open_file else { return };
        let stamp = text_stamp(&f.text);
        if stamp == self.dev.lsp_sent {
            return;
        }
        let text = f.text.clone();
        if let Some(s) = self.dev.lsp.as_mut() {
            s.change(&text);
        }
        self.dev.lsp_sent = stamp;
    }

    /// Demande la complétion au serveur (position du curseur de la dernière frame).
    fn dev_lsp_completion(&mut self, force: bool) {
        if !self.dev.lsp.as_ref().is_some_and(|s| s.is_ready()) {
            return;
        }
        let Some(f) = self.dev.open_file.as_ref() else { return };
        if f.readonly {
            return;
        }
        let cursor = self.dev.cursor_char.min(f.text.chars().count());
        let start = word_start(&f.text, cursor);
        if !force {
            let prev = f.text.chars().nth(cursor.wrapping_sub(1));
            let after_dot = matches!(prev, Some('.') | Some(':') | Some('>'));
            if start == cursor && !after_dot {
                return;
            }
        }
        let (line, character) = lsp_position(&f.text, cursor);
        self.dev.lsp_seq += 1;
        let seq = self.dev.lsp_seq;
        self.dev.lsp_pending = Some((seq, start, cursor));
        if let Some(s) = self.dev.lsp.as_mut() {
            s.completion(line, character, seq);
        }
    }

    /// git : relance `status` régulièrement, récupère les résultats des fils.
    fn dev_poll_git(&mut self, time: f64, root: Option<&Path>) {
        self.dev_poll_commit_ai();
        if let Some(rx) = &self.dev.git_rx {
            if let Ok(st) = rx.try_recv() {
                // Le fichier sélectionné a disparu (commité, annulé) : on oublie son diff.
                if let Some(sel) = &self.dev.selected_change {
                    if !st.changes.iter().any(|c| &c.path == sel) {
                        self.dev.selected_change = None;
                        self.dev.diff = None;
                    } else if self.dev.git.as_ref().map(|g| &g.changes) != Some(&st.changes) {
                        if let Some(c) = st.changes.iter().find(|c| &c.path == sel) {
                            self.dev.diff_rx = Some(spawn_git_diff(st.root.clone(), c.clone()));
                        }
                    }
                }
                // Choix des fichiers disparus (commités, annulés) : oubliés.
                self.dev.commit_pick.retain(|p, _| st.changes.iter().any(|c| &c.path == p));
                self.dev.git = Some(st);
                self.dev.git_rx = None;
            }
        }
        if let Some(rx) = &self.dev.diff_rx {
            if let Ok(d) = rx.try_recv() {
                self.dev.diff = Some(d);
                self.dev.diff_rx = None;
            }
        }
        self.dev_poll_git_op();
        if let Some(rx) = &self.dev.commit_rx {
            if let Ok(res) = rx.try_recv() {
                self.dev.commit_rx = None;
                match res {
                    Ok(summary) => {
                        self.dev.commit_msg.clear();
                        self.dev.commit_amend = false;
                        self.toast(crate::i18n::tf("Commit créé : {}", &[&truncate(&summary, 60)]));
                        if std::mem::take(&mut self.dev.push_after_commit) {
                            self.dev_after_commit_push();
                        }
                    }
                    Err(e) => {
                        self.dev.push_after_commit = false;
                        self.toast(crate::i18n::tf("Commit impossible : {}", &[&truncate(&e, 160)]));
                    }
                }
                self.dev.git_at = -10.0;
            }
        }
        if let Some((push, rx)) = &self.dev.sync_rx {
            if let Ok(res) = rx.try_recv() {
                let push = *push;
                self.dev.sync_rx = None;
                match res {
                    Ok(out) => {
                        self.dev.pr.at = -1000.0;
                        let s = sync_summary(&out);
                        let msg = if push { t("Commits envoyés") } else { t("Branche à jour") };
                        self.toast(if s.is_empty() { msg.to_string() } else { format!("{msg} : {}", truncate(&s, 80)) });
                    }
                    Err(e) => {
                        let what = if push { t("Envoi impossible") } else { t("Récupération impossible") };
                        let hint = if needs_login(&e) { t(" — clic droit sur le bouton : le faire dans un terminal") } else { "" };
                        self.toast(format!("{what} : {}{hint}", truncate(&sync_summary(&e), 160)));
                    }
                }
                self.dev.git_at = -10.0;
            }
        }
        let Some(root) = root else { return };
        // Récupération automatique (si réglée), seulement avec une branche suivie.
        let every = self.config.dev_git_autofetch as f64 * 60.0;
        if every > 0.0 && time - self.dev.fetch_at > every && self.dev.git_op.is_none() && self.dev.sync_rx.is_none() {
            if let Some(st) = self.dev.git.as_ref().filter(|g| g.root == root && g.sync.as_ref().is_some_and(|s| s.upstream.is_some())) {
                self.dev.fetch_at = time;
                self.dev.fetch_quiet = true;
                self.dev.git_op = Some((GitOp::Fetch, spawn_sync(st.root.clone(), vec!["fetch".into(), "--prune".into()])));
            }
        }
        let other_root = self.dev.git.as_ref().is_some_and(|g| g.root != root);
        if other_root {
            self.dev.git = None;
            self.dev.selected_change = None;
            self.dev.diff = None;
        }
        // Fenêtre en arrière-plan : moins souvent (rien ne s'affiche de toute façon).
        let every = if self.ctx.input(|i| i.focused) { GIT_EVERY } else { GIT_EVERY * 5.0 };
        if self.dev.git_rx.is_none() && (other_root || self.dev.git.is_none() || time - self.dev.git_at > every) {
            self.dev.git_at = time;
            if root.join(".git").exists() {
                self.dev.git_rx = Some(spawn_git_status(root.to_path_buf()));
            } else {
                self.dev.git = Some(GitStatus { root: root.to_path_buf(), changes: Vec::new(), error: Some(t("Ce dossier n'est pas un dépôt git").to_string()), ..Default::default() });
            }
        }
    }

    /// Les deux colonnes (avant la barre d'onglets : elles prennent toute la hauteur).
    pub(super) fn render_dev_panels(&mut self, ctx: &egui::Context, time: f64) {
        if !self.config.dev_mode {
            self.dev_lsp_kill();
            return;
        }
        let space = self.active_space();
        // L'assistance du langage ne tourne que pour l'éditeur affiché.
        self.dev_lsp_sync(space.as_deref());
        self.dev_lsp_poll(ctx, time);
        // Le statut sert aussi à colorer l'arborescence : on le lit dès que la colonne est là.
        let need_git = self.config.dev_right;
        self.dev_poll_git(time, if need_git { space.as_deref() } else { None });
        // Résultat attendu d'un fil git : on regarde souvent. Sinon, un seul réveil,
        // à la prochaine relecture du statut (pas d'images inutiles au repos).
        let pending = self.dev.git_rx.is_some() || self.dev.commit_rx.is_some() || self.dev.sync_rx.is_some() || self.dev.git_op.is_some() || self.dev.branches_rx.is_some() || self.dev.diff_rx.is_some();
        if pending {
            ctx.request_repaint_after(Duration::from_millis(120));
        } else if need_git {
            let every = if ctx.input(|i| i.focused) { GIT_EVERY } else { GIT_EVERY * 5.0 };
            let due = (self.dev.git_at + every - time).max(0.05);
            ctx.request_repaint_after(Duration::from_secs_f64(due + 0.01));
        }
        let mut cmds = Vec::new();
        if self.config.dev_left {
            self.render_dev_left(ctx, time, space.as_deref(), &mut cmds);
        }
        if self.config.dev_right {
            self.render_dev_right(ctx, time, space.as_deref(), &mut cmds);
        }
        self.render_space_picker(ctx, &mut cmds);
        self.render_history(ctx);
        self.render_pr_dialog(ctx);
        self.render_review(ctx);
        self.render_fanout(ctx, time);
        self.render_wall(ctx, time);
        // Éditeur masqué (autre vue, colonne fermée) : c'est aussi le quitter.
        if !std::mem::take(&mut self.dev.editor_drawn) && std::mem::take(&mut self.dev.editor_had_focus) && self.config.editor_autosave == crate::config::AutoSave::FocusLost {
            cmds.push(DevCmd::AutoSave);
        }
        self.dev_apply(cmds);
    }

    fn render_dev_left(&mut self, ctx: &egui::Context, time: f64, space: Option<&Path>, cmds: &mut Vec<DevCmd>) {
        let fg = rgb(self.theme.foreground);
        let dim = fg.gamma_multiply(0.55);
        let accent = rgb(self.theme.cursor);
        let radius = self.window_radius();
        let spaces = self.dev_spaces();
        let agent_defs: Vec<AgentDef> = self.dev.agents.iter().filter(|a| !self.config.dev_agents_hidden.contains(&a.bin)).cloned().collect();
        // Panneaux où tourne un agent : (id, nom, space, actif, depuis).
        let mut running: Vec<(u64, String, String, bool, u64)> = self
            .dev
            .pane_agent
            .iter()
            .filter_map(|(id, bin)| {
                let p = self.panes.get(id)?;
                let tr = self.dev.agent_track.get(id);
                let since = tr.map(|t| t.last_work).unwrap_or(p.last_output).elapsed().as_secs();
                let busy = tr.map_or(p.last_output.elapsed().as_secs_f32() < 1.5, |t| t.working);
                let sp = self.dev.pane_space.get(id).map(|s| display_name(s)).unwrap_or_default();
                Some((*id, self.agent_name(bin), sp, busy, since))
            })
            .collect();
        // Terminaux ouverts par un agent (MCP) : tests, serveurs, sous-agents…
        for (id, caller) in &self.agent_ctl.opened {
            if self.dev.pane_agent.contains_key(id) {
                continue;
            }
            let Some(p) = self.panes.get(id) else { continue };
            let title = self.tabs.iter().find(|t| t.tree.contains(*id)).and_then(|t| t.title.clone()).unwrap_or_else(|| format!("◆ {}", t("Agent")));
            let by = caller.and_then(|c| self.dev.pane_agent.get(&c)).map(|b| format!(" ({})", self.agent_name(b))).unwrap_or_default();
            let busy = p.running.is_some() || p.last_output.elapsed().as_secs_f32() < 1.5;
            let sp = self.dev.pane_space.get(id).map(|s| display_name(s)).unwrap_or_default();
            running.push((*id, format!("{title}{by}"), sp, busy, p.last_output.elapsed().as_secs()));
        }
        // Ordre fixe (ordre de lancement) : une ligne ne bouge pas quand un agent
        // se met au travail, on peut cliquer sans vérifier.
        running.sort_by_key(|r| r.0);
        if running.iter().any(|r| r.3) {
            ctx.request_repaint_after(Duration::from_millis(500));
        } else if !running.is_empty() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        let focused = self.focused_id();
        let ask_color = rgb(self.theme.ansi[3]);
        let fanout_active = self.dev.fanout.is_some();
        let new_dir = self.dev_new_tab_dir();
        let palette_key = self.bindings.first_shortcut(Action::CommandPalette);
        let mut left_dy = 0.0;
        let mut rescan = false;
        let mut machines_open = false;
        if self.dev.ssh_hosts_at.is_none() && self.config.ssh_config_hosts {
            self.dev.ssh_hosts = crate::ssh::config_hosts();
            self.dev.ssh_hosts_at = Some(time);
        }
        let machines = self.dev_machines();
        // Fichier de projet du Space actif : (nom, erreur éventuelle).
        let project: Option<(PathBuf, Result<String, String>)> = space.and_then(|root| {
            let r = self.dev_project(root, time)?.as_ref().map(|(f, _)| f.name.clone().unwrap_or_else(|| display_name(root))).map_err(|e| e.clone());
            Some((root.to_path_buf(), r))
        });
        let resp = egui::SidePanel::left("dev_left")
            .resizable(true)
            .default_width(self.config.dev_left_width)
            .width_range(150.0..=520.0)
            .frame(
                egui::Frame::NONE
                    .fill(self.panel_fill())
                    .inner_margin(egui::Margin::symmetric(8, 8))
                    .corner_radius(CornerRadius { nw: 0, ne: 0, sw: radius, se: 0 }),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                // « Rechercher ou lancer » : ouvre la palette (fichiers, Spaces, commandes).
                let (rect, sr) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 28.0), Sense::click());
                ui.painter().rect(rect, 7.0, fg.gamma_multiply(if sr.hovered() { 0.09 } else { 0.05 }), Stroke::new(1.0_f32, fg.gamma_multiply(0.08)), egui::StrokeKind::Inside);
                let c = Pos2::new(rect.left() + 13.0, rect.center().y);
                ui.painter().circle_stroke(c - Vec2::new(1.0, 1.0), 4.0, Stroke::new(1.2_f32, dim));
                ui.painter().line_segment([c + Vec2::new(2.0, 2.0), c + Vec2::new(5.0, 5.0)], Stroke::new(1.2_f32, dim));
                // Raccourci à droite s'il reste de la place, sinon seulement le texte (raccourci par « … »).
                let key = ui.painter().layout_no_wrap(palette_key.clone(), egui::FontId::proportional(11.0), dim.gamma_multiply(0.8));
                let room = rect.width() - 26.0 - 8.0;
                let show_key = !palette_key.is_empty() && room - key.size().x - 10.0 >= 90.0;
                let text_w = if show_key { room - key.size().x - 10.0 } else { room };
                let g = fit_text(ui, t("Rechercher ou lancer"), egui::FontId::proportional(12.5), dim, text_w);
                ui.painter().galley(Pos2::new(rect.left() + 26.0, rect.center().y - g.size().y / 2.0), g, dim);
                if show_key {
                    let pos = Pos2::new(rect.right() - 8.0 - key.size().x, rect.center().y - key.size().y / 2.0);
                    ui.painter().galley(pos, key, dim);
                }
                if sr.on_hover_text(t("Fichiers du projet, Spaces, actions ou commande à lancer")).clicked() {
                    cmds.push(DevCmd::Palette);
                }
                ui.add_space(6.0);
                if let Some((root, p)) = &project {
                    match p {
                        Ok(name) => {
                            ui.horizontal(|ui| {
                                let g = fit_text(ui, format!("◆ {name}"), egui::FontId::proportional(12.0), fg.gamma_multiply(0.85), ui.available_width() - 70.0);
                                ui.label(g).on_hover_text(t("Ce projet décrit son espace de travail (.novaterm.toml)"));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.small_button(t("Ouvrir")).on_hover_text(t("Onglets, commandes et agents du projet (demande votre accord la première fois)")).clicked() {
                                        cmds.push(DevCmd::OpenWorkspace(root.clone()));
                                    }
                                });
                            });
                        }
                        Err(e) => {
                            ui.add(egui::Label::new(egui::RichText::new(crate::i18n::tf("⚠ .novaterm.toml : {}", &[e])).small().color(rgb(self.theme.ansi[3]))).wrap());
                        }
                    }
                    ui.add_space(4.0);
                }
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(t("SPACES")).small().strong().color(dim));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if flat_button(ui, "+", fg).on_hover_text(t("Ajouter un Space (un dossier de projet)")).clicked() {
                            cmds.push(DevCmd::AddSpaceDialog);
                        }
                    });
                });
                let left_span = (ui.available_height() - 40.0).max(120.0);
                let spaces_h = (left_span * self.config.dev_left_split.clamp(0.15, 0.85)).max(50.0);
                egui::ScrollArea::vertical()
                    .id_salt("dev_spaces")
                    .max_height(spaces_h)
                    .min_scrolled_height(spaces_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if spaces.is_empty() {
                            ui.label(egui::RichText::new(t("Aucun Space")).small().color(dim));
                        }
                        for (path, pinned) in &spaces {
                            let active = space == Some(path.as_path());
                            let n_tabs = (0..self.tabs.len()).filter(|i| self.tab_space(*i) == Some(path)).count();
                            let missing = !path.is_dir();
                            let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 26.0), Sense::click());
                            let painter = ui.painter();
                            if active {
                                painter.rect_filled(rect, 6.0, fg.gamma_multiply(0.10));
                            } else if resp.hovered() {
                                painter.rect_filled(rect, 6.0, fg.gamma_multiply(0.05));
                            }
                            let dot = space_color(&self.theme, path);
                            painter.circle_filled(Pos2::new(rect.left() + 12.0, rect.center().y), 3.5, if missing { dim } else { dot });
                            let name = display_name(path);
                            let text_color = if active { fg } else { fg.gamma_multiply(0.8) };
                            let galley = fit_text(ui, name, egui::FontId::proportional(13.5), text_color, rect.width() - 24.0 - 30.0);
                            ui.painter().galley(Pos2::new(rect.left() + 24.0, rect.center().y - galley.size().y / 2.0), galley, text_color);
                            let right = if n_tabs > 0 { n_tabs.to_string() } else if *pinned { "·".into() } else { String::new() };
                            ui.painter().text(Pos2::new(rect.right() - 8.0, rect.center().y), egui::Align2::RIGHT_CENTER, right, egui::FontId::proportional(11.5), dim);
                            if resp.clicked() && !missing {
                                cmds.push(DevCmd::ActivateSpace(path.clone()));
                            }
                            let resp = resp.on_hover_text(tilde(path));
                            resp.context_menu(|ui| {
                                if ui.button(t("Nouveau terminal ici")).clicked() {
                                    cmds.push(DevCmd::NewTerminal(path.clone()));
                                    ui.close_menu();
                                }
                                if !agent_defs.is_empty() {
                                    ui.menu_button(t("Lancer un agent"), |ui| {
                                        for a in &agent_defs {
                                            if ui.button(&a.name).clicked() {
                                                cmds.push(DevCmd::LaunchAgent(path.clone(), a.clone()));
                                                ui.close_menu();
                                            }
                                        }
                                    });
                                }
                                if !agent_defs.is_empty() {
                                    ui.menu_button(t("Lancer un agent dans une copie isolée"), |ui| {
                                        for a in &agent_defs {
                                            if ui.button(&a.name).on_hover_text(t("Nouvelle branche et nouveau dossier (git worktree) : l'agent ne touche pas à votre copie de travail")).clicked() {
                                                cmds.push(DevCmd::LaunchAgentIsolated(path.clone(), a.clone()));
                                                ui.close_menu();
                                            }
                                        }
                                    });
                                }
                                if let Some((main, branch)) = worktree_info(path) {
                                    ui.separator();
                                    ui.label(egui::RichText::new(crate::i18n::tf("Copie isolée · branche {}", &[&branch])).small().weak());
                                    if ui.button(t("Revoir le travail…")).on_hover_text(t("Commits et fichiers changés, puis fusionner (conflits compris) ou jeter")).clicked() {
                                        cmds.push(DevCmd::Review(path.clone()));
                                        ui.close_menu();
                                    }
                                    if ui.button(crate::i18n::tf("Fusionner dans {} (terminal)", &[&display_name(&main)])).on_hover_text(t("Ouvre un terminal dans le projet principal avec « git merge » : vous voyez tout, conflits compris")).clicked() {
                                        cmds.push(DevCmd::RunIn(main.clone(), format!("git merge --no-ff {branch}"), t("Fusion").to_string()));
                                        ui.close_menu();
                                    }
                                    if ui.button(t("Supprimer cette copie")).on_hover_text(t("Refusé par git s'il reste du travail non commité ; la branche est gardée si elle n'est pas fusionnée")).clicked() {
                                        cmds.push(DevCmd::RemoveWorktree(path.clone()));
                                        cmds.push(DevCmd::UnpinSpace(path.clone()));
                                        ui.close_menu();
                                    }
                                    ui.separator();
                                }
                                if path.join(crate::project_file::FILE_NAME).is_file() {
                                    if ui.button(t("Ouvrir l'espace de travail (.novaterm.toml)")).on_hover_text(t("Onglets, commandes et agents décrits par le projet (demande votre accord)")).clicked() {
                                        cmds.push(DevCmd::OpenWorkspace(path.clone()));
                                        ui.close_menu();
                                    }
                                } else if ui.button(t("Créer .novaterm.toml…")).on_hover_text(t("Décrire l'espace de travail de ce projet, à partager avec l'équipe")).clicked() {
                                    cmds.push(DevCmd::CreateProjectFile(path.clone()));
                                    ui.close_menu();
                                }
                                if ui.button(t("Ouvrir le dossier")).clicked() {
                                    cmds.push(DevCmd::OpenFolder(path.clone()));
                                    ui.close_menu();
                                }
                                if ui.button(t("Copier le chemin")).clicked() {
                                    cmds.push(DevCmd::CopyPath(path.clone()));
                                    ui.close_menu();
                                }
                                ui.separator();
                                if *pinned {
                                    if ui.button(t("Retirer de la liste")).clicked() {
                                        cmds.push(DevCmd::UnpinSpace(path.clone()));
                                        ui.close_menu();
                                    }
                                } else if ui.button(t("Garder dans la liste")).clicked() {
                                    cmds.push(DevCmd::PinSpace(path.clone()));
                                    ui.close_menu();
                                }
                            });
                        }
                    });
                let dy = split_handle(ui, fg);
                if dy != 0.0 {
                    left_dy = dy / left_span;
                }
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(format!("{}  {}", t("AGENTS"), running.len())).small().strong().color(dim));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if !running.is_empty() && wall_button(ui, fg).on_hover_text(t("Mur d'agents : l'écran de tous les agents d'un coup d'œil")).clicked() {
                            cmds.push(DevCmd::Wall);
                        }
                        ui.menu_button(egui::RichText::new("+").color(fg), |ui| {
                            rescan = true;
                            agent_menu(ui, &agent_defs, new_dir.as_ref(), cmds);
                            ui.separator();
                            if ui.button(t("Une demande à plusieurs agents…")).on_hover_text(t("Chacun dans sa copie isolée, puis comparez et gardez le meilleur")).clicked() {
                                cmds.push(DevCmd::Fanout);
                                ui.close_menu();
                            }
                            if fanout_active && ui.button(t("Comparer les agents")).clicked() {
                                cmds.push(DevCmd::Compare);
                                ui.close_menu();
                            }
                        })
                        .response
                        .on_hover_text(t("Lancer un agent d'IA dans ce Space"));
                    });
                });
                let machine_h = 34.0;
                egui::ScrollArea::vertical()
                    .id_salt("dev_agents")
                    .max_height((ui.available_height() - machine_h).max(40.0))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                    // Agents de la dernière session : un clic pour les reprendre.
                    let offers: Vec<(u64, String)> = self.dev.resume.iter().filter(|(id, _)| self.panes.contains_key(id)).cloned().collect();
                    if !offers.is_empty() {
                        egui::Frame::NONE.fill(accent.gamma_multiply(0.10)).corner_radius(6).inner_margin(6).show(ui, |ui| {
                            ui.label(egui::RichText::new(t("Agents de la dernière session")).small().strong().color(fg));
                            for (id, bin) in &offers {
                                ui.horizontal(|ui| {
                                    let sp = self.dev.pane_space.get(id).map(|s| display_name(s)).unwrap_or_default();
                                    let name = if sp.is_empty() { self.agent_name(bin) } else { format!("{} · {sp}", self.agent_name(bin)) };
                                    let g = fit_text(ui, name, egui::FontId::proportional(12.0), fg, ui.available_width() - 80.0);
                                    ui.label(g);
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        // ▾ : les autres façons de reprendre (selon ce que l'agent sait faire).
                                        let custom = &self.config.dev_resume_custom;
                                        let (last, pick) = resume_commands(bin, custom);
                                        ui.menu_button("▾", |ui| {
                                            use crate::config::ResumeChoice as R;
                                            for (c, cmd) in [(R::Last, last.clone()), (R::Pick, pick.clone()), (R::New, Some(bin.clone()))] {
                                                let Some(cmd) = cmd else { continue };
                                                if ui.button(c.label()).on_hover_text(&cmd).clicked() {
                                                    cmds.push(DevCmd::Resume(Some(*id), c));
                                                    ui.close_menu();
                                                }
                                            }
                                        });
                                        let def = self.config.dev_resume_choice;
                                        let cmd = resume_command(bin, def, custom);
                                        if ui.small_button(t("Reprendre")).on_hover_text(crate::i18n::tf("{} : {}", &[&def.label(), &cmd])).clicked() {
                                            cmds.push(DevCmd::Resume(Some(*id), def));
                                        }
                                    });
                                });
                            }
                            ui.horizontal(|ui| {
                                if offers.len() > 1 && ui.small_button(t("Tout reprendre")).on_hover_text(self.config.dev_resume_choice.label()).clicked() {
                                    cmds.push(DevCmd::Resume(None, self.config.dev_resume_choice));
                                }
                                if ui.small_button(t("Ignorer")).clicked() {
                                    cmds.push(DevCmd::DismissResume);
                                }
                            });
                        });
                        ui.add_space(4.0);
                    }
                    if running.is_empty() {
                        let msg = if agent_defs.is_empty() {
                            if self.dev.agents_rx.is_some() { t("Recherche des agents installés…") } else { t("Aucun agent d'IA trouvé sur cet ordinateur (Paramètres → Mode développeur pour en ajouter).") }
                        } else {
                            t("Aucun agent lancé. « + » pour en démarrer un.")
                        };
                        ui.add(egui::Label::new(egui::RichText::new(msg).small().color(dim)).wrap());
                    }
                    for (id, name, sp, busy, since) in &running {
                        let question = self.dev.agent_track.get(id).and_then(|t| t.question.clone()).filter(|_| !*busy);
                        let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 26.0), Sense::click());
                        let painter = ui.painter();
                        if question.is_some() {
                            painter.rect_filled(rect, 6.0, ask_color.gamma_multiply(if focused == Some(*id) { 0.22 } else { 0.12 }));
                        } else if focused == Some(*id) {
                            painter.rect_filled(rect, 6.0, fg.gamma_multiply(0.10));
                        } else if resp.hovered() {
                            painter.rect_filled(rect, 6.0, fg.gamma_multiply(0.05));
                        }
                        let c = Pos2::new(rect.left() + 12.0, rect.center().y);
                        if question.is_some() {
                            painter.circle_filled(c, 4.0, ask_color);
                        } else if *busy {
                            let pulse = 0.55 + 0.45 * ((time * 4.0).sin() as f32).abs();
                            painter.circle_filled(c, 4.0, rgb(self.theme.ansi[2]).gamma_multiply(pulse));
                        } else {
                            painter.circle_stroke(c, 3.5, Stroke::new(1.2_f32, dim));
                        }
                        // État à droite : un symbole qui tourne au travail, la durée d'inactivité
                        // sinon (cachée si la colonne est trop étroite).
                        let status_w = if question.is_some() {
                            let c = Pos2::new(rect.right() - 14.0, rect.center().y);
                            painter.circle_filled(c, 7.0, ask_color);
                            painter.text(c, egui::Align2::CENTER_CENTER, "?", egui::FontId::proportional(11.0), rgb(self.theme.background));
                            24.0
                        } else if *busy {
                            paint_spinner(painter, Pos2::new(rect.right() - 14.0, rect.center().y), 5.0, accent, time);
                            22.0
                        } else if rect.width() >= 150.0 {
                            let g = painter.layout_no_wrap(fmt_ago(*since), egui::FontId::proportional(11.0), dim);
                            let w = g.size().x;
                            painter.galley(Pos2::new(rect.right() - 8.0 - w, rect.center().y - g.size().y / 2.0), g, dim);
                            w + 8.0
                        } else {
                            0.0
                        };
                        let label = if sp.is_empty() { name.clone() } else { format!("{name}  ·  {sp}") };
                        let g = fit_text(ui, label, egui::FontId::proportional(13.0), fg.gamma_multiply(0.9), rect.width() - 24.0 - status_w - 8.0);
                        ui.painter().galley(Pos2::new(rect.left() + 24.0, rect.center().y - g.size().y / 2.0), g, fg);
                        let tip = if let Some(q) = &question {
                            crate::i18n::tf("{} attend votre réponse : {}", &[name, &q.text])
                        } else if *busy {
                            crate::i18n::tf("{} — au travail", &[name])
                        } else {
                            crate::i18n::tf("{} — inactif depuis {} : attend peut-être votre réponse", &[name, &fmt_ago(*since)])
                        };
                        if resp.on_hover_text(tip).clicked() {
                            cmds.push(DevCmd::FocusPane(*id));
                        }
                        // La question et les réponses rapides, sous la ligne de l'agent.
                        if let Some(q) = &question {
                            ui.indent(("agent_q", *id), |ui| {
                                let g = fit_text(ui, q.text.clone(), egui::FontId::proportional(11.5), fg.gamma_multiply(0.85), ui.available_width() - 4.0);
                                ui.label(g).on_hover_text(&q.text);
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(4.0, 3.0);
                                    for ch in q.choices.iter().take(4) {
                                        let label = truncate(&ch.label, 22);
                                        let hint = crate::i18n::tf("Répondre « {} » (envoie {})", &[&ch.label, &ch.keys.trim_end_matches('\r')]);
                                        if ui.add(egui::Button::new(egui::RichText::new(label).small())).on_hover_text(hint).clicked() {
                                            cmds.push(DevCmd::AnswerAgent(*id, ch.keys.clone()));
                                        }
                                    }
                                    if ui.add(egui::Button::new(egui::RichText::new(t("Voir")).small())).on_hover_text(t("Aller au terminal de l'agent pour répondre")).clicked() {
                                        cmds.push(DevCmd::FocusPane(*id));
                                    }
                                });
                            });
                            ui.add_space(4.0);
                        }
                    }
                });
                // Machine des nouveaux terminaux.
                ui.separator();
                let current = if self.config.ssh_current.is_empty() { t("Cet ordinateur").to_string() } else { self.config.ssh_current.clone() };
                let menu = ui.menu_button(egui::RichText::new(format!("{}  {current}  ▾", if self.config.ssh_current.is_empty() { "▣" } else { "⇄" })).small().color(fg), |ui| {
                    machines_open = true;
                    if ui.selectable_label(self.config.ssh_current.is_empty(), t("Cet ordinateur")).clicked() {
                        cmds.push(DevCmd::UseMachine(String::new()));
                        ui.close_menu();
                    }
                    for m in &machines {
                        if ui.selectable_label(self.config.ssh_current == *m, m).on_hover_text(t("Ouvrir un terminal sur cette machine (ssh)")).clicked() {
                            cmds.push(DevCmd::UseMachine(m.clone()));
                            ui.close_menu();
                        }
                    }
                    ui.separator();
                    if ui.button(t("Ajouter une machine…")).clicked() {
                        cmds.push(DevCmd::Settings);
                        ui.close_menu();
                    }
                });
                menu.response.on_hover_text(t("Machine des nouveaux terminaux : cet ordinateur ou une machine distante (ssh)"));
            });
        if machines_open && self.dev.ssh_hosts_at.is_none_or(|at| time - at > 5.0) {
            self.dev.ssh_hosts = crate::ssh::config_hosts();
            self.dev.ssh_hosts_at = Some(time);
        }
        if rescan {
            self.dev_rescan_agents();
        }
        if left_dy != 0.0 {
            self.config.dev_left_split = (self.config.dev_left_split + left_dy).clamp(0.15, 0.85);
            self.config_dirty = true;
        }
        let w = resp.response.rect.width();
        if (w - self.config.dev_left_width).abs() > 1.0 && !ctx.input(|i| i.pointer.any_down()) {
            self.config.dev_left_width = w.round();
            self.config_dirty = true;
        }
    }

    fn render_dev_right(&mut self, ctx: &egui::Context, time: f64, space: Option<&Path>, cmds: &mut Vec<DevCmd>) {
        let fg = rgb(self.theme.foreground);
        let dim = fg.gamma_multiply(0.55);
        let radius = self.window_radius();
        let fill = self.panel_fill();
        let mut tab = if self.config.dev_right_changes { RightTab::Changes } else { RightTab::Files };
        // Boutons Fichiers / Changements déjà dans la barre de titre ou celle des onglets ?
        let tab_bar = self.title_bar_visible() || self.tab_bar_visible();
        let n_changes = self.dev.git.as_ref().filter(|g| Some(g.root.as_path()) == space).map(|g| g.changes.len());
        let resp = egui::SidePanel::right("dev_right")
            .resizable(true)
            .default_width(self.config.dev_right_width)
            .width_range(180.0..=900.0)
            .frame(
                egui::Frame::NONE
                    .fill(fill)
                    .inner_margin(egui::Margin::symmetric(8, 8))
                    .corner_radius(CornerRadius { nw: 0, ne: 0, sw: 0, se: radius }),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.horizontal(|ui| {
                    let label = match n_changes {
                        Some(n) if n > 0 => format!("{}  {n}", t("Changements")),
                        _ => t("Changements").to_string(),
                    };
                    if tab_bar {
                        // Les boutons Fichiers / Changements sont dans la barre du haut.
                        let title = if tab == RightTab::Files { t("Fichiers").to_string() } else { label };
                        ui.label(egui::RichText::new(title).strong().color(fg));
                    } else {
                        ui.selectable_value(&mut tab, RightTab::Files, t("Fichiers"));
                        ui.selectable_value(&mut tab, RightTab::Changes, label);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if flat_button(ui, "⟳", fg).on_hover_text(t("Actualiser")).clicked() {
                            cmds.push(DevCmd::RefreshGit);
                            self.dev.tasks = None;
                        }
                        if space.is_some_and(|r| r.join(".git").exists()) && graph_button(ui, fg).on_hover_text(t("Historique git : graphe des commits et des branches")).clicked() {
                            cmds.push(DevCmd::OpenHistory);
                        }
                        if let Some(root) = space {
                            let stale = self.dev.tasks.as_ref().is_none_or(|(r, at, _)| r != root || time - at > 10.0);
                            if stale {
                                let mut tasks = self.dev_project_tasks(root, time);
                                tasks.extend(crate::tasks::detect(root));
                                self.dev.tasks = Some((root.to_path_buf(), time, tasks));
                            }
                            let tasks = self.dev.tasks.as_ref().map(|t| t.2.clone()).unwrap_or_default();
                            if !tasks.is_empty() {
                                ui.menu_button(egui::RichText::new("▶").color(fg), |ui| {
                                    ui.label(egui::RichText::new(t("Tâches du projet (nouveau terminal)")).small().weak());
                                    let mut last = "";
                                    for task in &tasks {
                                        if task.source != last {
                                            ui.label(egui::RichText::new(task.source).small().strong());
                                            last = task.source;
                                        }
                                        if ui.button(format!("▶  {}", task.name)).on_hover_text(&task.command).clicked() {
                                            cmds.push(DevCmd::RunIn(root.to_path_buf(), task.command.clone(), format!("▶ {}", task.name)));
                                            ui.close_menu();
                                        }
                                    }
                                })
                                .response
                                .on_hover_text(t("Lancer une tâche du projet (test, build, dev…)"));
                            }
                        }
                        if tab == RightTab::Files && self.dev.open_file.is_none() && self.dev.open_error.is_none() && self.dev.image.is_none() {
                            let eye = if self.config.dev_show_hidden { "◉" } else { "○" };
                            if flat_button(ui, eye, fg).on_hover_text(t("Afficher / masquer les fichiers cachés")).clicked() {
                                self.config.dev_show_hidden = !self.config.dev_show_hidden;
                                self.dev.dir_cache.clear();
                                self.config_dirty = true;
                            }
                        }
                    });
                });
                let Some(root) = space else {
                    ui.label(egui::RichText::new(t("Dossier courant inconnu")).small().color(dim));
                    return;
                };
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(egui::RichText::new(display_name(root)).strong().color(fg)).truncate()).on_hover_text(tilde(root));
                    if let Some(b) = self.dev.branch(root, time) {
                        // Avec git lu pour ce dossier : la branche ouvre son menu.
                        if self.dev.git.as_ref().is_some_and(|g| g.root == root && g.error.is_none()) {
                            self.branch_chip(ui, root, &b, cmds);
                        } else {
                            branch_label(ui, &b, dim);
                        }
                    }
                });
                ui.separator();
                match tab {
                    RightTab::Files if self.dev.image.is_some() => self.render_image_view(ui, time, cmds),
                    RightTab::Files if self.dev.open_file.is_some() || self.dev.open_error.is_some() => self.render_editor(ui, time, cmds),
                    RightTab::Files => self.render_files(ui, time, root, cmds),
                    RightTab::Changes => self.render_changes(ui, cmds),
                }
            });
        let changes = tab == RightTab::Changes;
        if changes != self.config.dev_right_changes {
            self.config.dev_right_changes = changes;
            self.config_dirty = true;
        }
        let w = resp.response.rect.width();
        if (w - self.config.dev_right_width).abs() > 1.0 && !ctx.input(|i| i.pointer.any_down()) {
            self.config.dev_right_width = w.round();
            self.config_dirty = true;
        }
    }

    fn render_files(&mut self, ui: &mut egui::Ui, time: f64, root: &Path, cmds: &mut Vec<DevCmd>) {
        let gemini = self.has_gemini_api();
        let fg = rgb(self.theme.foreground);
        let dim = fg.gamma_multiply(0.55);
        let rows = self.dev.flatten(root, time, self.config.dev_show_hidden);
        let (accent, bg) = (rgb(self.theme.cursor), rgb(self.theme.background));
        // Couleur git des fichiers (si le statut de ce dépôt est connu).
        let mut git_marks: HashMap<PathBuf, char> = HashMap::new();
        if let Some(g) = self.dev.git.as_ref().filter(|g| g.root == root) {
            for c in &g.changes {
                git_marks.insert(g.root.join(&c.path), c.code);
            }
        }
        let mark_color = |code: char| match code {
            '?' | 'A' => rgb(self.theme.ansi[2]),
            'D' | 'U' => rgb(self.theme.ansi[1]),
            _ => rgb(self.theme.ansi[3]),
        };
        if rows.is_empty() {
            ui.label(egui::RichText::new(t("Dossier vide ou illisible")).small().color(dim));
            return;
        }
        let row_h = 22.0;
        let mut toggle: Option<PathBuf> = None;
        egui::ScrollArea::vertical().id_salt(("dev_files", root)).auto_shrink([false, false]).show_rows(ui, row_h, rows.len(), |ui, range| {
            for (depth, e) in &rows[range] {
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), Sense::click());
                let painter = ui.painter();
                let selected = self.dev.selected_file.as_ref() == Some(&e.path);
                if selected {
                    painter.rect_filled(rect, 4.0, fg.gamma_multiply(0.10));
                } else if resp.hovered() {
                    painter.rect_filled(rect, 4.0, fg.gamma_multiply(0.05));
                }
                let x = rect.left() + 4.0 + *depth as f32 * 14.0;
                let cy = rect.center().y;
                if e.is_dir {
                    let open = self.dev.expanded.contains(&e.path);
                    painter.text(Pos2::new(x + 5.0, cy), egui::Align2::CENTER_CENTER, if open { "▾" } else { "▸" }, egui::FontId::proportional(11.0), dim);
                }
                let open = e.is_dir && self.dev.expanded.contains(&e.path);
                let parent = e.path.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy());
                let icon = Rect::from_center_size(Pos2::new(x + 20.0, cy), Vec2::splat(16.0));
                self.icons.paint(painter, icon, &e.name, parent.as_deref(), e.is_dir, open, accent, fg, bg);
                let color = git_marks.get(&e.path).map(|c| mark_color(*c)).unwrap_or(if e.is_dir { fg } else { fg.gamma_multiply(0.85) });
                let clip = Rect::from_min_max(rect.min, Pos2::new(rect.right() - 4.0, rect.max.y));
                painter.with_clip_rect(clip).text(Pos2::new(x + 32.0, cy), egui::Align2::LEFT_CENTER, &e.name, egui::FontId::proportional(13.0), color);
                if resp.clicked() {
                    if e.is_dir {
                        toggle = Some(e.path.clone());
                    } else if self.config.dev_open_inline {
                        cmds.push(DevCmd::ViewFile(e.path.clone()));
                    } else {
                        cmds.push(DevCmd::OpenFile(e.path.clone()));
                    }
                }
                let tip = if e.is_dir { t("Clic : ouvrir / fermer · clic droit : options") } else { t("Clic : ouvrir ici · clic droit : éditeur externe, insérer le chemin…") };
                let resp = resp.on_hover_text_at_pointer(tip);
                resp.context_menu(|ui| {
                    if !e.is_dir && ui.button(t("Ouvrir ici (modifier)")).clicked() {
                        cmds.push(DevCmd::ViewFile(e.path.clone()));
                        ui.close_menu();
                    }
                    if !e.is_dir && ui.button(t("Ouvrir dans l'éditeur externe")).clicked() {
                        cmds.push(DevCmd::OpenFile(e.path.clone()));
                        ui.close_menu();
                    }
                    if ui.button(t("Insérer le chemin dans le terminal")).clicked() {
                        cmds.push(DevCmd::InsertPath(e.path.clone()));
                        ui.close_menu();
                    }
                    if ui.button(t("Copier le chemin")).clicked() {
                        cmds.push(DevCmd::CopyPath(e.path.clone()));
                        ui.close_menu();
                    }
                    if !e.is_dir && gemini {
                        ui.separator();
                        let kind = media_kind(&e.path);
                        let acts: &[(GeminiAct, &str)] = match kind {
                            "text" => &[(GeminiAct::Explain, "✦ Gemini : expliquer ce fichier")],
                            "image" => &[(GeminiAct::Describe, "✦ Gemini : décrire l'image")],
                            "pdf" => &[(GeminiAct::Describe, "✦ Gemini : résumer le document")],
                            _ => &[(GeminiAct::Describe, "✦ Gemini : résumer l'enregistrement"), (GeminiAct::Transcribe, "✦ Gemini : transcrire (Markdown)")],
                        };
                        for (act, label) in acts {
                            if ui.button(t(label)).on_hover_text(t("Dans un nouveau terminal, avec gemini-api (le fichier est envoyé à Google)")).clicked() {
                                cmds.push(DevCmd::Gemini(*act, e.path.clone()));
                                ui.close_menu();
                            }
                        }
                    }
                    let dir = if e.is_dir { e.path.clone() } else { e.path.parent().map(PathBuf::from).unwrap_or_else(|| root.to_path_buf()) };
                    ui.separator();
                    if ui.button(t("Aller dans ce dossier (cd)")).clicked() {
                        cmds.push(DevCmd::CdTo(dir.clone()));
                        ui.close_menu();
                    }
                    if ui.button(t("Nouveau terminal ici")).clicked() {
                        cmds.push(DevCmd::NewTerminal(dir.clone()));
                        ui.close_menu();
                    }
                    if ui.button(t("Ouvrir le dossier")).clicked() {
                        cmds.push(DevCmd::OpenFolder(dir));
                        ui.close_menu();
                    }
                });
            }
        });
        if let Some(p) = toggle {
            if !self.dev.expanded.remove(&p) {
                self.dev.expanded.insert(p);
            }
            self.dev.flat_cache = None;
        }
    }

    fn render_editor(&mut self, ui: &mut egui::Ui, time: f64, cmds: &mut Vec<DevCmd>) {
        let fg = rgb(self.theme.foreground);
        let dim = fg.gamma_multiply(0.55);
        let warn = rgb(self.theme.ansi[3]);
        if let Some((path, err)) = &self.dev.open_error {
            ui.horizontal(|ui| {
                if flat_button(ui, "←", fg).on_hover_text(t("Retour aux fichiers")).clicked() {
                    cmds.push(DevCmd::CloseFile);
                }
                ui.add(egui::Label::new(egui::RichText::new(display_name(path)).strong().color(fg)).truncate());
            });
            ui.add_space(6.0);
            ui.add(egui::Label::new(egui::RichText::new(err).small().color(dim)).wrap());
            if ui.button(t("Ouvrir dans l'éditeur externe")).clicked() {
                cmds.push(DevCmd::OpenFile(path.clone()));
            }
            return;
        }
        let auto_reload = self.config.editor_auto_reload;
        let reloaded = self.dev.open_file.as_mut().is_some_and(|f| f.check_disk(time, auto_reload));
        if reloaded {
            self.dev.hl_cache = None;
        }
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        let Some(f) = &self.dev.open_file else { return };
        let dirty = f.dirty();
        let (path, readonly, disk_changed) = (f.path.clone(), f.readonly, f.disk_changed);
        let save_key = if cfg!(target_os = "macos") { "Cmd+S" } else { "Ctrl+S" };
        let markdown = is_markdown(&path);
        ui.horizontal(|ui| {
            if flat_button(ui, "←", fg).on_hover_text(t("Retour aux fichiers")).clicked() {
                cmds.push(DevCmd::CloseFile);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if flat_button(ui, "↗", fg).on_hover_text(t("Ouvrir dans l'éditeur externe")).clicked() {
                    cmds.push(DevCmd::OpenFile(path.clone()));
                }
                if markdown {
                    // Lecture (mise en forme) ou édition ; le choix est retenu.
                    let read = self.config.editor_md_read;
                    if ui.selectable_label(read, t("Lecture")).on_hover_text(t("Voir le document mis en forme")).clicked() && !read {
                        self.config.editor_md_read = true;
                        self.config_dirty = true;
                    }
                    if ui.selectable_label(!read, t("Éditer")).on_hover_text(t("Modifier le texte Markdown")).clicked() && read {
                        self.config.editor_md_read = false;
                        self.config_dirty = true;
                    }
                }
                if !readonly
                    && ui
                        .add_enabled(dirty, egui::Button::new(t("Enregistrer")).small())
                        .on_hover_text(save_key)
                        .clicked()
                {
                    cmds.push(DevCmd::SaveFile);
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let (icon, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                    self.icons.paint(ui.painter(), icon, &display_name(&path), None, false, false, rgb(self.theme.cursor), fg, rgb(self.theme.background));
                    let mut name = egui::RichText::new(display_name(&path)).strong().color(fg);
                    if dirty {
                        name = egui::RichText::new(format!("● {}", display_name(&path))).strong().color(warn);
                    }
                    ui.add(egui::Label::new(name).truncate()).on_hover_text(tilde(&path));
                });
            });
        });
        if let Some(s) = &self.dev.lsp {
            let errors = self.dev.lsp_marks.iter().filter(|m| m.severity == 1).count();
            let warnings = self.dev.lsp_marks.iter().filter(|m| m.severity == 2).count();
            let mut txt = format!("◆ {}", s.name());
            if !s.is_ready() {
                txt.push_str(t(" — démarrage…"));
            }
            if errors > 0 {
                txt.push_str(&format!(" · {errors} ✖"));
            }
            if warnings > 0 {
                txt.push_str(&format!(" · {warnings} ⚠"));
            }
            ui.label(egui::RichText::new(txt).small().color(if errors > 0 { warn } else { dim }));
        } else if let Some(e) = &self.dev.lsp_error {
            ui.label(egui::RichText::new(format!("◆ {}", truncate(e, 90))).small().color(warn));
        }
        if readonly {
            ui.label(egui::RichText::new(t("Lecture seule (droits ou encodage non UTF-8)")).small().color(warn));
        }
        if disk_changed {
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new(t("Modifié ailleurs (par un agent ?)")).small().color(warn));
                if ui.small_button(t("Recharger")).clicked() {
                    cmds.push(DevCmd::ReloadFile);
                }
            });
        }
        if self.dev.pending_nav.is_some() {
            egui::Frame::NONE.fill(warn.gamma_multiply(0.15)).corner_radius(6).inner_margin(6).show(ui, |ui| {
                ui.label(egui::RichText::new(t("Modifications non enregistrées")).small().strong().color(fg));
                ui.horizontal(|ui| {
                    if ui.small_button(t("Enregistrer")).clicked() {
                        cmds.push(DevCmd::ResolvePending(Some(true)));
                    }
                    if ui.small_button(t("Ne pas enregistrer")).clicked() {
                        cmds.push(DevCmd::ResolvePending(Some(false)));
                    }
                    if ui.small_button(t("Annuler")).clicked() {
                        cmds.push(DevCmd::ResolvePending(None));
                    }
                });
            });
        }
        ui.add_space(2.0);
        if markdown && self.config.editor_md_read {
            self.render_markdown(ui, cmds);
            return;
        }

        // Complétion : les touches sont traitées avant le champ de texte, qui
        // consommerait sinon Entrée, Tab et les flèches.
        let popup_open = self.dev.completion.is_some();
        let (mut nav, mut accept, mut cancel, mut manual) = (0i32, false, false, false);
        if ui.ctx().memory(|m| m.has_focus(editor_id())) {
            ui.input_mut(|i| {
                if i.consume_key(egui::Modifiers::CTRL, Key::Space) {
                    manual = true;
                }
                if popup_open {
                    if i.consume_key(egui::Modifiers::NONE, Key::ArrowDown) {
                        nav += 1;
                    }
                    if i.consume_key(egui::Modifiers::NONE, Key::ArrowUp) {
                        nav -= 1;
                    }
                    if i.consume_key(egui::Modifiers::NONE, Key::Enter) || i.consume_key(egui::Modifiers::NONE, Key::Tab) {
                        accept = true;
                    }
                    if i.consume_key(egui::Modifiers::NONE, Key::Escape) {
                        cancel = true;
                    }
                }
            });
        }
        if nav != 0 {
            if let Some(p) = self.dev.completion.as_mut() {
                let n = p.items.len().max(1) as i32;
                p.sel = (p.sel as i32 + nav).rem_euclid(n) as usize;
            }
        }
        if cancel {
            self.dev.completion = None;
        }
        if manual {
            self.dev.lsp_due = Some(time);
        }

        let size = self.config.editor_font_size.clamp(8.0, 40.0);
        let font = egui::FontId::new(size, egui::FontFamily::Name(crate::fonts::EDITOR_FAMILY.into()));
        let pal = highlight::Palette {
            text: fg.gamma_multiply(0.92),
            keyword: rgb(self.theme.ansi[5]),
            string: rgb(self.theme.ansi[2]),
            comment: fg.gamma_multiply(0.45),
            number: rgb(self.theme.ansi[3]),
            kind: rgb(self.theme.ansi[6]),
            func: rgb(self.theme.ansi[4]),
            punct: fg.gamma_multiply(0.65),
        };
        let wrap = self.config.editor_wrap;
        let ligatures = self.config.editor_ligatures;
        if ligatures {
            let family = if self.config.editor_font_family.is_empty() { &self.config.font_family } else { &self.config.editor_font_family };
            let catalog = self.font_catalog.as_ref();
            self.ligatures.ensure_face("editor", || crate::fonts::regular_bytes(family, catalog));
        }
        let theme_key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            self.theme_sig.hash(&mut h);
            self.applied_font.hash(&mut h);
            (size.to_bits(), wrap, ligatures).hash(&mut h);
            h.finish()
        };
        let (indent_tabs, indent_width) = {
            let f = self.dev.open_file.as_ref().map(|f| (f.use_tabs, f.indent_width)).unwrap_or((false, 4));
            let tabs = match self.config.editor_indent {
                crate::config::IndentStyle::Auto => f.0,
                crate::config::IndentStyle::Spaces => false,
                crate::config::IndentStyle::Tabs => true,
            };
            let width = if self.config.editor_tab_size > 0 { self.config.editor_tab_size.min(16) } else { f.1 };
            (tabs, width)
        };
        let (line_numbers, current_line) = (self.config.editor_line_numbers, self.config.editor_current_line);
        let ctx = ui.ctx().clone();
        // Partagés entre la mise en page (layouter) et le dessin qui suit.
        let lig = std::cell::RefCell::new(&mut self.ligatures);
        let err_color = rgb(self.theme.ansi[1]);
        let info_color = rgb(self.theme.ansi[6]);
        let mut popup_anchor: Option<Pos2> = None;
        let mut new_cursor: Option<usize> = None;
        let dev = &mut self.dev;
        let marks = &dev.lsp_marks[..];
        let Some(f) = dev.open_file.as_mut() else { return };
        let hl_cache = &mut dev.hl_cache;
        let overlays = std::cell::RefCell::new(&mut dev.lig_overlay);
        let ext = f.ext.clone();
        let mut layouter = |ui: &egui::Ui, text: &str, wrap_width: f32| {
            use std::hash::{Hash, Hasher};
            let wrap_width = if wrap { wrap_width } else { f32::INFINITY };
            let mut h = std::collections::hash_map::DefaultHasher::new();
            text.hash(&mut h);
            theme_key.hash(&mut h);
            wrap_width.to_bits().hash(&mut h);
            let key = h.finish();
            let job = match hl_cache {
                Some((k, job)) if *k == key => job.clone(),
                _ => {
                    let mut job = highlight::layout(text, &ext, font.clone(), &pal, wrap_width);
                    let mut overlays = overlays.borrow_mut();
                    overlays.clear();
                    if ligatures {
                        // Ligne par ligne : caractères masqués et glyphes à poser par-dessus.
                        let mut hidden = Vec::new();
                        let (mut byte0, mut char0) = (0usize, 0usize);
                        for line in text.split('\n') {
                            if crate::ligatures::has_candidates(line) {
                                let shaped = lig.borrow_mut().shape("editor", line);
                                let offsets: Vec<usize> = line.char_indices().map(|(b, _)| b).collect();
                                // Pas de ligature dans l'italique (commentaires) : elle resterait droite.
                                for ci in &shaped.hidden {
                                    if let Some(b) = offsets.get(*ci).filter(|b| !highlight::italic_at(&job, byte0 + **b)) {
                                        let len = line[*b..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
                                        hidden.push((byte0 + b, byte0 + b + len));
                                    }
                                }
                                for g in &shaped.glyphs {
                                    let b = offsets.get(g.char_index).copied().unwrap_or(0);
                                    if highlight::italic_at(&job, byte0 + b) {
                                        continue;
                                    }
                                    overlays.push((char0 + g.char_index, *g, highlight::color_at(&job, byte0 + b)));
                                }
                            }
                            byte0 += line.len() + 1;
                            char0 += line.chars().count() + 1;
                        }
                        hidden.sort_unstable();
                        job = highlight::hide(&job, &hidden);
                    }
                    *hl_cache = Some((key, job.clone()));
                    job
                }
            };
            ui.fonts(|fonts| fonts.layout_job(job))
        };
        let lines = f.text.matches('\n').count() + 1;
        let digits = lines.to_string().len().max(2);
        let gutter = if line_numbers { digits as f32 * size * 0.62 + 12.0 } else { 4.0 };
        let tabs_before = f.text.matches('\t').count();
        let mut save = false;
        let mut focused = false;
        let mut changed = false;
        let scroll = if wrap { egui::ScrollArea::vertical() } else { egui::ScrollArea::both() };
        scroll.id_salt("dev_editor").auto_shrink([false, false]).show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.add_space(gutter);
                // Place réservée sous le texte pour le surlignage de la ligne courante.
                let line_bg = ui.painter().add(Shape::Noop);
                let w = ui.available_width().max(100.0);
                let out = egui::TextEdit::multiline(&mut f.text)
                    .id(editor_id())
                    .font(font.clone())
                    .code_editor()
                    .lock_focus(true)
                    .frame(false)
                    .margin(egui::Margin::ZERO)
                    .desired_width(w)
                    .desired_rows(lines)
                    .interactive(!f.readonly)
                    .layouter(&mut layouter)
                    .show(ui);
                let r = &out.response;
                focused = r.has_focus();
                changed = r.changed();
                let galley = &out.galley;
                let origin = out.galley_pos;
                let painter = ui.painter();
                new_cursor = out.cursor_range.map(|c| c.primary.ccursor.index);
                if popup_open {
                    if let Some(c) = out.cursor_range {
                        if let Some(row) = galley.rows.get(c.primary.rcursor.row) {
                            let x = row.glyphs.get(c.primary.rcursor.column).map(|g| g.pos.x).unwrap_or(row.rect.right());
                            popup_anchor = Some(origin + Vec2::new(x, row.rect.bottom()));
                        }
                    }
                }
                // Numéros de ligne (une ligne coupée par le retour à la ligne ne compte qu'une fois).
                let cursor_row = out.cursor_range.map(|c| c.primary.rcursor.row);
                // Ligne (au sens du fichier) de chaque rangée affichée.
                let mut par_of_row = Vec::with_capacity(galley.rows.len());
                let mut n = 1;
                for row in &galley.rows {
                    par_of_row.push(n);
                    if row.ends_with_newline {
                        n += 1;
                    }
                }
                let cur_par = cursor_row.and_then(|r| par_of_row.get(r).copied());
                if line_numbers {
                    let clip = ui.clip_rect();
                    for (ri, row) in galley.rows.iter().enumerate() {
                        let p = par_of_row[ri];
                        if ri > 0 && par_of_row[ri - 1] == p {
                            continue; // suite d'une ligne coupée
                        }
                        // Seulement les lignes visibles (un gros fichier en a des milliers).
                        let top = origin.y + row.rect.top();
                        if top > clip.bottom() || origin.y + row.rect.bottom() < clip.top() {
                            continue;
                        }
                        let color = if focused && cur_par == Some(p) { fg.gamma_multiply(0.85) } else { dim };
                        let y = origin.y + row.rect.center().y;
                        painter.text(Pos2::new(origin.x - 10.0, y), egui::Align2::RIGHT_CENTER, p.to_string(), egui::FontId::monospace(size * 0.92), color);
                    }
                }
                if current_line && focused {
                    if let Some(p) = cur_par {
                        // Toutes les rangées de la ligne du curseur.
                        let rows = galley.rows.iter().zip(&par_of_row).filter(|(_, q)| **q == p).map(|(r, _)| r.rect);
                        if let Some(r) = rows.reduce(|a, b| a.union(b)) {
                            let rect = Rect::from_min_max(Pos2::new(origin.x - gutter, origin.y + r.top()), Pos2::new(origin.x + w.max(galley.size().x), origin.y + r.bottom()));
                            painter.set(line_bg, Shape::rect_filled(rect, 0.0, fg.gamma_multiply(0.05)));
                        }
                    }
                }
                // Ligatures par-dessus le texte.
                let overlays = overlays.borrow();
                let mut lig = lig.borrow_mut();
                if ligatures && !overlays.is_empty() {
                    let ppp = ctx.pixels_per_point();
                    let unit = lig.units_to_px("editor", (size * ppp).round()) / ppp;
                    let clip = ui.clip_rect();
                    for (ci, g, color) in overlays.iter() {
                        let cursor = galley.from_ccursor(egui::text::CCursor::new(*ci));
                        let Some(row) = galley.rows.get(cursor.rcursor.row) else { continue };
                        let Some(glyph) = row.glyphs.get(cursor.rcursor.column) else { continue };
                        let pos = origin + glyph.pos.to_vec2() + Vec2::new(g.dx * unit, g.dy * unit);
                        if pos.y < clip.top() - 40.0 || pos.y > clip.bottom() + 40.0 {
                            continue;
                        }
                        if let Some(shape) = lig.glyph_shape(&ctx, "editor", g.glyph, size, pos, *color) {
                            painter.add(shape);
                        }
                    }
                }
                // Diagnostics du serveur de langage : soulignement ondulé,
                // message au survol. Seules les lignes visibles sont dessinées.
                if !marks.is_empty() {
                    let clip = ui.clip_rect();
                    let nchars = f.text.chars().count();
                    let pointer = ui.ctx().pointer_hover_pos();
                    let hover_char = pointer.and_then(|p| {
                        let rel = p - origin;
                        (rel.x >= 0.0 && rel.y >= 0.0 && rel.y <= galley.size().y && rel.x <= galley.size().x)
                            .then(|| galley.cursor_from_pos(rel).ccursor.index)
                    });
                    let mut hover: Option<&crate::lsp::Mark> = None;
                    for m in marks {
                        let a = m.start.min(nchars);
                        let b = m.end.max(a).min(nchars);
                        if let (Some(h), true) = (hover_char, hover.is_none()) {
                            if h >= a && h < b.max(a + 1) {
                                hover = Some(m);
                            }
                        }
                        let color = match m.severity {
                            1 => err_color,
                            2 => warn,
                            3 => info_color,
                            _ => dim,
                        };
                        let c0 = galley.from_ccursor(egui::text::CCursor::new(a));
                        let c1 = galley.from_ccursor(egui::text::CCursor::new(b));
                        let last_row = galley.rows.len().saturating_sub(1);
                        for ri in c0.rcursor.row..=c1.rcursor.row.min(last_row) {
                            let Some(row) = galley.rows.get(ri) else { break };
                            let x0 = if ri == c0.rcursor.row {
                                row.glyphs.get(c0.rcursor.column).map(|g| g.pos.x).unwrap_or(row.rect.right())
                            } else {
                                row.rect.left()
                            };
                            let x1 = if ri == c1.rcursor.row {
                                row.glyphs.get(c1.rcursor.column).map(|g| g.pos.x).unwrap_or(row.rect.right())
                            } else {
                                row.rect.right()
                            };
                            let y = origin.y + row.rect.bottom() - 2.0;
                            let (sx, ex) = (origin.x + x0, origin.x + x1.max(x0 + 3.0));
                            if y < clip.top() - 2.0 || y > clip.bottom() + 2.0 || ex < clip.left() || sx > clip.right() {
                                continue;
                            }
                            let mut pts = Vec::with_capacity(24);
                            let (mut x, mut up) = (sx, true);
                            while x <= ex {
                                pts.push(Pos2::new(x, y - if up { 1.2 } else { 0.0 }));
                                x += 2.5;
                                up = !up;
                            }
                            painter.add(Shape::line(pts, egui::Stroke::new(1.0_f32, color)));
                        }
                    }
                    if let Some(m) = hover {
                        if !m.message.is_empty() {
                            let _ = r.clone().on_hover_text(m.message.as_str());
                        }
                    }
                }
                if focused && ui.input(|i| i.key_pressed(Key::S) && i.modifiers.command) {
                    save = true;
                }
                // Tab insère une tabulation : on la remplace par l'indentation voulue.
                if changed && !indent_tabs && f.text.matches('\t').count() > tabs_before {
                    if let Some(mut state) = egui::text_edit::TextEditState::load(ui.ctx(), editor_id()) {
                        if let Some(range) = state.cursor.char_range() {
                            let idx = range.primary.index;
                            let byte = f.text.char_indices().nth(idx.saturating_sub(1)).map(|(b, _)| b);
                            if let Some(b) = byte.filter(|b| f.text[*b..].starts_with('\t')) {
                                let unit = " ".repeat(indent_width.max(1));
                                f.text.replace_range(b..b + 1, &unit);
                                let new = egui::text::CCursor::new(idx - 1 + unit.chars().count());
                                state.cursor.set_char_range(Some(egui::text::CCursorRange::one(new)));
                                state.store(ui.ctx(), editor_id());
                            }
                        }
                    }
                }
            });
        });
        self.dev.editor_drawn = true;
        if let Some(c) = new_cursor {
            if self.dev.completion.is_some() && c != self.dev.cursor_char {
                self.dev.completion = None;
            }
            self.dev.cursor_char = c;
        }
        if let Some(p) = self.dev.completion.as_mut() {
            p.anchor = popup_anchor;
        }
        // Entrée / Tab choisit l'élément sélectionné ; un clic aussi.
        let mut pick: Option<usize> = if accept { self.dev.completion.as_ref().map(|p| p.sel) } else { None };
        if let Some(p) = &self.dev.completion {
            if let Some(anchor) = p.anchor {
                let mut clicked = None;
                egui::Area::new(egui::Id::new("nova_dev_completion"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(anchor + Vec2::new(0.0, 3.0))
                    .show(ui.ctx(), |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            ui.set_max_width(460.0);
                            egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                                for (i, item) in p.items.iter().enumerate() {
                                    let mut job = egui::text::LayoutJob::default();
                                    let icon = match item.kind {
                                        2 | 3 => "ƒ ",
                                        5 | 10 => "· ",
                                        6 | 21 => "v ",
                                        7 | 22 | 23 => "◈ ",
                                        9 => "▤ ",
                                        14 => "K ",
                                        15 => "✂ ",
                                        _ => "",
                                    };
                                    if !icon.is_empty() {
                                        job.append(icon, 0.0, egui::TextFormat::simple(egui::FontId::monospace(12.0), dim));
                                    }
                                    let mut fmt = egui::TextFormat::simple(egui::FontId::monospace(12.0), fg);
                                    if item.deprecated {
                                        fmt.strikethrough = egui::Stroke::new(1.0_f32, dim);
                                    }
                                    job.append(&item.label, 0.0, fmt);
                                    if !item.detail.is_empty() {
                                        job.append(&format!("  {}", item.detail), 0.0, egui::TextFormat::simple(egui::FontId::proportional(11.0), dim));
                                    }
                                    let resp = ui.selectable_label(i == p.sel, job);
                                    if resp.clicked() {
                                        clicked = Some(i);
                                    }
                                    if i == p.sel {
                                        resp.scroll_to_me(None);
                                    }
                                }
                            });
                        });
                    });
                if let Some(i) = clicked {
                    if let Some(p) = self.dev.completion.as_mut() {
                        p.sel = i;
                    }
                    pick = Some(i);
                }
            }
        }
        if let Some(i) = pick {
            let popup = self.dev.completion.take();
            if let (Some(p), Some(f)) = (popup, self.dev.open_file.as_mut()) {
                if let Some(item) = p.items.get(i) {
                    apply_completion(f, ui.ctx(), &p, item);
                    self.dev.cursor_char = p.start + item.insert.chars().count();
                    self.dev.last_edit = time;
                }
            }
        }
        if changed {
            self.dev.last_edit = time;
            if self.dev.lsp.is_some() {
                self.dev.completion = None;
                self.dev.lsp_due = Some(time + 0.22);
            }
        }
        // Enregistrement automatique (discret : pas de notification à chaque fois).
        let mut auto = false;
        let dirty = self.dev.open_file.as_ref().is_some_and(|f| f.dirty() && !f.readonly);
        let window_focused = ui.ctx().input(|i| i.focused);
        match self.config.editor_autosave {
            crate::config::AutoSave::Off => {}
            crate::config::AutoSave::FocusLost => {
                if dirty && self.dev.editor_had_focus && (!focused || !window_focused) {
                    auto = true;
                }
            }
            crate::config::AutoSave::AfterDelay => {
                let delay = self.config.editor_autosave_delay.clamp(1, 600) as f64;
                if dirty {
                    if time - self.dev.last_edit >= delay {
                        auto = true;
                    } else {
                        ui.ctx().request_repaint_after(Duration::from_secs_f64(delay - (time - self.dev.last_edit) + 0.05));
                    }
                }
            }
        }
        self.dev.editor_had_focus = focused && window_focused;
        if save {
            cmds.push(DevCmd::SaveFile);
        } else if auto {
            cmds.push(DevCmd::AutoSave);
        }
    }

    fn render_changes(&mut self, ui: &mut egui::Ui, cmds: &mut Vec<DevCmd>) {
        let fg = rgb(self.theme.foreground);
        let dim = fg.gamma_multiply(0.55);
        let green = rgb(self.theme.ansi[2]);
        let red = rgb(self.theme.ansi[1]);
        let yellow = rgb(self.theme.ansi[3]);
        let Some(st) = self.dev.git.clone() else {
            ui.label(egui::RichText::new(t("Lecture de git…")).small().color(dim));
            return;
        };
        if let Some(e) = &st.error {
            ui.add(egui::Label::new(egui::RichText::new(e).small().color(dim)).wrap());
            return;
        }
        // Zone de commit en bas (réservée d'abord ; hauteur mesurée à l'image précédente).
        let card_id = Id::new("dev_commit_card_h");
        let card_h = ui.data(|d| d.get_temp::<f32>(card_id)).unwrap_or(124.0);
        let commit_h = card_h + 8.0;
        let avail = ui.available_height();
        self.render_changes_header(ui, &st, cmds);
        if let Some(sync) = &st.sync {
            if sync.upstream.is_some() {
                let time = ui.input(|i| i.time);
                self.dev_pr_poll(time, &st.root, &sync.branch, false);
            }
            self.render_sync(ui, &st.root, sync, cmds);
        }
        if st.changes.is_empty() {
            ui.add_space(8.0);
            ui.label(egui::RichText::new(t("✔ Rien à commiter, l'arbre de travail est propre")).small().color(dim));
            return;
        }
        let has_diff = self.dev.diff.is_some();
        let split_span = (avail - commit_h - 40.0).max(120.0);
        let list_h = if has_diff { (split_span * self.config.dev_changes_split.clamp(0.1, 0.9)).max(44.0) } else { (avail - commit_h - 24.0).max(60.0) };
        egui::ScrollArea::vertical().id_salt("dev_changes").max_height(list_h).min_scrolled_height(if has_diff { list_h } else { 0.0 }).auto_shrink([false, !has_diff]).show(ui, |ui| {
            for c in &st.changes {
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 22.0), Sense::click());
                let painter = ui.painter();
                let sel = self.dev.selected_change.as_deref() == Some(c.path.as_str());
                if sel {
                    painter.rect_filled(rect, 4.0, fg.gamma_multiply(0.10));
                } else if resp.hovered() {
                    painter.rect_filled(rect, 4.0, fg.gamma_multiply(0.05));
                }
                let code_color = match c.code {
                    '?' | 'A' => green,
                    'D' | 'U' => red,
                    _ => yellow,
                };
                let code = if c.code == '?' { 'U' } else { c.code };
                let code = if c.code == 'U' { '!' } else { code };
                // Case : ce fichier part-il dans le commit ?
                let included = self.dev.commit_included(c);
                let check_hit = Rect::from_min_size(rect.min, Vec2::new(22.0, rect.height()));
                let on_check = resp.hover_pos().is_some_and(|p| check_hit.contains(p));
                git::paint_check(painter, Pos2::new(rect.left() + 10.0, rect.center().y), Some(included), rgb(self.theme.cursor), fg, on_check);
                painter.text(Pos2::new(rect.left() + 28.0, rect.center().y), egui::Align2::CENTER_CENTER, code.to_string(), egui::FontId::monospace(12.0), code_color);
                let stats = match (c.added, c.removed) {
                    (0, 0) => String::new(),
                    (a, 0) => format!("+{a}"),
                    (0, r) => format!("-{r}"),
                    (a, r) => format!("+{a} -{r}"),
                };
                let stats_w = 8.0 * stats.len() as f32;
                let (dir, file) = match c.path.rsplit_once('/') {
                    Some((d, f)) => (format!("{d}/"), f.to_string()),
                    None => (String::new(), c.path.clone()),
                };
                let mut job = egui::text::LayoutJob::default();
                job.append(&dir, 0.0, egui::TextFormat::simple(egui::FontId::proportional(12.5), dim));
                job.append(&file, 0.0, egui::TextFormat::simple(egui::FontId::proportional(12.5), fg));
                let galley = painter.layout_job(job);
                let clip = Rect::from_min_max(rect.min, Pos2::new(rect.right() - stats_w - 10.0, rect.max.y));
                let icon = Rect::from_center_size(Pos2::new(rect.left() + 46.0, rect.center().y), Vec2::splat(14.0));
                let parent = dir.trim_end_matches('/').rsplit('/').next().filter(|p| !p.is_empty());
                self.icons.paint(painter, icon, &file, parent, false, false, rgb(self.theme.cursor), fg, rgb(self.theme.background));
                let name_color = if included { fg } else { fg.gamma_multiply(0.5) };
                painter.with_clip_rect(clip).galley(Pos2::new(rect.left() + 57.0, rect.center().y - galley.size().y / 2.0), galley, name_color);
                painter.text(Pos2::new(rect.right() - 6.0, rect.center().y), egui::Align2::RIGHT_CENTER, stats, egui::FontId::monospace(11.0), dim);
                let tip = if included { t("Inclus dans le commit") } else { t("Pas inclus dans le commit") };
                let resp = resp.on_hover_text(format!("{} — {tip}", c.path));
                if resp.clicked() {
                    if on_check {
                        self.dev.commit_pick.insert(c.path.clone(), !included);
                    } else {
                        cmds.push(DevCmd::SelectChange(c.path.clone()));
                    }
                }
                resp.context_menu(|ui| {
                    let abs = st.root.join(&c.path);
                    if c.code != 'D' && ui.button(t("Ouvrir ici (modifier)")).clicked() {
                        cmds.push(DevCmd::ViewFile(abs.clone()));
                        ui.close_menu();
                    }
                    if c.code != 'D' && ui.button(t("Ouvrir dans l'éditeur externe")).clicked() {
                        cmds.push(DevCmd::OpenFile(abs.clone()));
                        ui.close_menu();
                    }
                    if ui.button(t("Insérer le chemin dans le terminal")).clicked() {
                        cmds.push(DevCmd::InsertPath(abs.clone()));
                        ui.close_menu();
                    }
                    if ui.button(t("Copier le chemin")).clicked() {
                        cmds.push(DevCmd::CopyPath(abs));
                        ui.close_menu();
                    }
                    ui.separator();
                    let label = if included { t("Ne pas inclure dans le commit") } else { t("Inclure dans le commit") };
                    if ui.button(label).clicked() {
                        cmds.push(DevCmd::Pick(c.path.clone(), !included));
                        ui.close_menu();
                    }
                    if ui.button(t("↶ Annuler les modifications…")).clicked() {
                        cmds.push(DevCmd::Discard(st.root.clone(), c.path.clone(), c.code));
                        ui.close_menu();
                    }
                });
            }
        });
        if has_diff {
            let dy = split_handle(ui, fg);
            if dy != 0.0 {
                self.config.dev_changes_split = (self.config.dev_changes_split + dy / split_span).clamp(0.1, 0.9);
                self.config_dirty = true;
            }
        }
        if let Some((path, lines)) = &self.dev.diff {
            let change = st.changes.iter().position(|c| c.path == *path);
            ui.horizontal(|ui| {
                if let Some(i) = change {
                    let c = &st.changes[i];
                    // Fichier suivant de la liste : la revue s'enchaîne.
                    let next = st.changes.get(i + 1).or_else(|| i.checked_sub(1).and_then(|j| st.changes.get(j))).map(|n| n.path.clone());
                    let mut included = self.dev.commit_included(c);
                    if ui.checkbox(&mut included, t("Inclure")).on_hover_text(t("Ce fichier part dans le prochain commit")).changed() {
                        cmds.push(DevCmd::Pick(c.path.clone(), included));
                    }
                    if ui.small_button(t("Suivant ›")).on_hover_text(t("Fichier suivant de la liste")).clicked() {
                        if let Some(n) = next.clone() {
                            cmds.push(DevCmd::SelectChange(n));
                        }
                    }
                    if ui.small_button(egui::RichText::new(t("↶ Annuler…")).color(red)).on_hover_text(t("Revenir à la dernière version commitée (demande confirmation)")).clicked() {
                        cmds.push(DevCmd::Discard(st.root.clone(), c.path.clone(), c.code));
                    }
                }
                ui.add(egui::Label::new(egui::RichText::new(path.as_str()).small().monospace().color(dim)).truncate());
            });
            let diff_h = (ui.available_height() - commit_h).max(40.0);
            history::show_diff(ui, &self.theme, lines, "dev_diff", diff_h);
        } else {
            ui.add_space(4.0);
            ui.label(egui::RichText::new(t("Cliquez sur un fichier pour voir ses modifications.")).small().color(dim));
        }
        // Commit, collé en bas.
        ui.add_space((ui.available_height() - card_h - 2.0).max(4.0));
        let h = ui.scope(|ui| self.render_commit_box(ui, &st, cmds)).response.rect.height();
        if (h - card_h).abs() > 0.5 {
            ui.data_mut(|d| d.insert_temp(card_id, h));
            ui.ctx().request_repaint();
        }
    }

    /// Ligne « branche → distant » avec les boutons Pousser / Tirer.
    fn render_sync(&mut self, ui: &mut egui::Ui, root: &Path, sync: &SyncInfo, cmds: &mut Vec<DevCmd>) {
        let fg = rgb(self.theme.foreground);
        let dim = fg.gamma_multiply(0.55);
        let busy = self.dev.sync_rx.as_ref().map(|(push, _)| *push);
        let can_push = sync.push_args().is_some();
        // Rien à montrer : pas de distant, rien à envoyer.
        if !can_push && sync.upstream.is_none() {
            ui.label(egui::RichText::new(t("Aucun dépôt distant")).small().color(dim))
                .on_hover_text(t("Pour envoyer vos commits : git remote add origin <adresse>"));
            return;
        }
        ui.horizontal(|ui| {
            let push_label = match (busy, sync.upstream.is_some()) {
                (Some(true), _) => t("Envoi…").to_string(),
                (_, false) => t("↑ Publier la branche").to_string(),
                _ if sync.ahead > 0 => crate::i18n::tf("↑ Pousser ({})", &[&sync.ahead]),
                _ => t("↑ Pousser").to_string(),
            };
            let push_tip = if sync.upstream.is_none() {
                crate::i18n::tf("Envoie la branche « {} » vers {} et la suit désormais", &[&sync.branch, &sync.target()])
            } else if sync.ahead > 0 {
                crate::i18n::tf("Envoie {} commit(s) vers {}", &[&sync.ahead, &sync.target()])
            } else {
                crate::i18n::tf("Rien de nouveau à envoyer vers {}", &[&sync.target()])
            };
            let enabled = busy.is_none() && can_push && (sync.upstream.is_none() || sync.ahead > 0);
            let r = ui.add_enabled(enabled, egui::Button::new(push_label)).on_hover_text(&push_tip).on_disabled_hover_text(&push_tip);
            if r.clicked() {
                cmds.push(DevCmd::Push);
            }
            // Repli : dans un vrai terminal (mot de passe, clé ssh protégée…).
            if let Some(args) = sync.push_args() {
                r.context_menu(|ui| {
                    if ui.button(t("Pousser dans un terminal")).on_hover_text(t("Si un mot de passe ou une phrase de passe est demandé")).clicked() {
                        cmds.push(DevCmd::RunIn(root.to_path_buf(), format!("git {}", args.join(" ")), t("Envoi").to_string()));
                        ui.close_menu();
                    }
                });
            }
            if sync.upstream.is_some() {
                let pull_label = match busy {
                    Some(false) => t("Récupération…").to_string(),
                    _ if sync.behind > 0 => crate::i18n::tf("↓ Tirer ({})", &[&sync.behind]),
                    _ => t("↓ Tirer").to_string(),
                };
                let r = ui
                    .add_enabled(busy.is_none(), egui::Button::new(pull_label))
                    .on_hover_text(t("Récupère les nouveaux commits (git pull --ff-only) : refusé plutôt que de créer une fusion"));
                if r.clicked() {
                    cmds.push(DevCmd::Pull);
                }
                r.context_menu(|ui| {
                    if ui.button(t("Tirer dans un terminal")).clicked() {
                        cmds.push(DevCmd::RunIn(root.to_path_buf(), "git pull --ff-only".into(), t("Récupération").to_string()));
                        ui.close_menu();
                    }
                });
            }
            if busy.is_some() {
                ui.spinner();
            }
            // Pull request : statut si elle existe, sinon bouton pour la créer.
            let pr = self.dev.pr.info.clone().filter(|_| sync.upstream.is_some());
            if let Some(pr) = pr {
                let (color, state) = match pr.state.as_str() {
                    "MERGED" => (rgb(self.theme.ansi[5]), t("fusionnée").to_string()),
                    "CLOSED" => (dim, t("fermée").to_string()),
                    _ if pr.failed > 0 => (rgb(self.theme.ansi[1]), crate::i18n::tf("{} vérification(s) en échec", &[&pr.failed])),
                    _ if pr.pending > 0 => (rgb(self.theme.ansi[3]), crate::i18n::tf("{} vérification(s) en cours", &[&pr.pending])),
                    _ if pr.passed > 0 => (rgb(self.theme.ansi[2]), t("vérifications réussies").to_string()),
                    _ => (fg, t("ouverte").to_string()),
                };
                let review = match pr.review.as_str() {
                    "APPROVED" => t(" · approuvée"),
                    "CHANGES_REQUESTED" => t(" · changements demandés"),
                    "REVIEW_REQUIRED" => t(" · revue demandée"),
                    _ => "",
                };
                let draft = if pr.draft { t(" · brouillon") } else { "" };
                let label = egui::RichText::new(format!("● PR #{}", pr.number)).small().color(color);
                if ui.add(egui::Button::new(label).frame(false)).on_hover_text(format!("{state}{review}{draft}\n{}", pr.url)).clicked() {
                    open_external(&pr.url);
                }
            } else if sync.upstream.is_some() && sync.ahead == 0 && !matches!(sync.branch.as_str(), "main" | "master" | "trunk" | "develop") {
                let gh = self.has_gh();
                let tip = if gh { t("Titre et description (rédaction possible par l'IA), branche cible, brouillon") } else { t("Ouvre la page de création dans le navigateur (installez « gh » pour le faire depuis NovaTerm)") };
                if ui.small_button(t("Créer une PR")).on_hover_text(tip).clicked() {
                    cmds.push(DevCmd::CreatePr(root.to_path_buf(), sync.clone()));
                }
            }
            ui.add(egui::Label::new(egui::RichText::new(format!("→ {}", sync.target())).small().color(dim)).truncate());
        });
    }

    fn render_space_picker(&mut self, ctx: &egui::Context, cmds: &mut Vec<DevCmd>) {
        let Some(picker) = &mut self.dev.picker else { return };
        let mut open = true;
        let mut close = false;
        egui::Window::new(t("Ajouter un Space"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(460.0)
            .default_height(420.0)
            .show(ctx, |ui| {
                ui.label(egui::RichText::new(t("Choisissez le dossier d'un projet. Il restera dans la liste des Spaces.")).small());
                ui.horizontal(|ui| {
                    if ui.button(t("⬆ Dossier parent")).clicked() {
                        if let Some(p) = picker.dir.parent() {
                            picker.dir = p.to_path_buf();
                            picker.path_text = picker.dir.display().to_string();
                        }
                    }
                    if ui.button("🏠").on_hover_text(t("Dossier personnel")).clicked() {
                        if let Some(h) = dirs::home_dir() {
                            picker.dir = h;
                            picker.path_text = picker.dir.display().to_string();
                        }
                    }
                    let r = ui.add(egui::TextEdit::singleline(&mut picker.path_text).desired_width(f32::INFINITY));
                    if r.changed() {
                        let p = PathBuf::from(picker.path_text.trim());
                        if p.is_dir() {
                            picker.dir = p;
                        }
                    }
                });
                ui.separator();
                let stale = picker.listing.as_ref().is_none_or(|(d, at, _)| *d != picker.dir || at.elapsed() >= Duration::from_secs(2));
                if stale {
                    let mut v: Vec<(PathBuf, bool)> = std::fs::read_dir(&picker.dir)
                        .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_dir() && !display_name(p).starts_with('.')).map(|p| {
                            let git = p.join(".git").exists();
                            (p, git)
                        }).collect())
                        .unwrap_or_default();
                    v.sort_by_key(|(p, _)| display_name(p).to_lowercase());
                    picker.listing = Some((picker.dir.clone(), std::time::Instant::now(), v));
                }
                let subdirs = picker.listing.as_ref().map(|(_, _, v)| v.clone()).unwrap_or_default();
                let list_h = (ui.available_height() - 40.0).max(80.0);
                egui::ScrollArea::vertical().max_height(list_h).auto_shrink([false, false]).show(ui, |ui| {
                    for (d, is_git) in subdirs {
                        let git = if is_git { "   (git)" } else { "" };
                        let r = ui.selectable_label(false, format!("▸ {}{git}", display_name(&d)));
                        if r.double_clicked() {
                            cmds.push(DevCmd::PinSpace(d.clone()));
                            close = true;
                        } else if r.clicked() {
                            picker.path_text = d.display().to_string();
                            picker.dir = d;
                        }
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button(egui::RichText::new(crate::i18n::tf("Ajouter « {} »", &[&display_name(&picker.dir)])).strong()).clicked() {
                        cmds.push(DevCmd::PinSpace(picker.dir.clone()));
                        close = true;
                    }
                    if ui.button(t("Annuler")).clicked() {
                        close = true;
                    }
                });
            });
        if !open || close {
            self.dev.picker = None;
        }
    }

    /// Bandeau au-dessus du terminal : programme, dossier et branche.
    pub(super) fn render_dev_header(&mut self, ctx: &egui::Context, time: f64) {
        if !self.config.dev_mode {
            return;
        }
        let Some(id) = self.focused_id() else { return };
        let fg = rgb(self.theme.foreground);
        let dim = fg.gamma_multiply(0.55);
        let title = self.dev_pane_label(id);
        let cwd = self.panes.get(&id).and_then(|p| p.cwd());
        let branch = self.active_space().and_then(|s| self.dev.branch(&s, time));
        let info = cwd.as_deref().map(tilde).unwrap_or_default();
        egui::TopBottomPanel::top("dev_header").frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(10, 4))).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(truncate(&title, 40)).small().strong().color(fg));
                ui.add(egui::Label::new(egui::RichText::new(info).small().color(dim)).truncate());
                if let Some(b) = branch {
                    branch_label(ui, &b, dim);
                }
            });
        });
    }

    /// Nouvelle recherche des agents installés (à l'ouverture d'un menu « + ») :
    /// une IA installée pendant que NovaTerm est ouvert apparaît sans redémarrer.
    fn dev_rescan_agents(&mut self) {
        let time = self.ctx.input(|i| i.time);
        if self.dev.agents_rx.is_none() && time - self.dev.agents_at > 5.0 {
            self.dev.agents_at = time;
            self.dev.agents_rx = Some(detect_agents(self.config.dev_agents_extra.clone()));
        }
    }

    /// Menu « + » de la barre d'onglets en mode développeur.
    pub(super) fn dev_plus_menu(&mut self, ui: &mut egui::Ui) {
        self.dev_rescan_agents();
        let mut cmds = Vec::new();
        let dir = self.dev_new_tab_dir();
        let agents: Vec<AgentDef> = self.dev.agents.iter().filter(|a| !self.config.dev_agents_hidden.contains(&a.bin)).cloned().collect();
        let shortcut = self.bindings.first_shortcut(Action::NewTab);
        let remote = !self.config.ssh_current.is_empty();
        let label = if remote { crate::i18n::tf("Terminal sur {}", &[&self.config.ssh_current]) } else { t("Terminal").to_string() };
        if ui.button(format!(">_  {label}    {}", if remote { "" } else { shortcut.as_str() })).clicked() {
            match dir.clone().or_else(dirs::home_dir) {
                Some(d) => cmds.push(DevCmd::NewTerminal(d)),
                None => self.new_tab(),
            }
            ui.close_menu();
        }
        if remote && ui.button(format!(">_  {}    {shortcut}", t("Terminal sur cet ordinateur"))).clicked() {
            match dir.clone() {
                Some(d) => cmds.push(DevCmd::NewLocalTerminal(d)),
                None => self.new_tab(),
            }
            ui.close_menu();
        }
        if !agents.is_empty() || self.dev.agents_rx.is_some() {
            ui.separator();
        }
        agent_menu(ui, &agents, dir.as_ref(), &mut cmds);
        self.dev_apply(cmds);
    }
}

fn agent_menu(ui: &mut egui::Ui, agents: &[AgentDef], dir: Option<&PathBuf>, cmds: &mut Vec<DevCmd>) {
    if agents.is_empty() {
        ui.label(egui::RichText::new(t("Aucun agent d'IA détecté")).small().weak());
    }
    for a in agents {
        let r = ui.button(format!("✦  {}", a.name)).on_hover_text(crate::i18n::tf("Lance « {} » dans un nouvel onglet · clic droit : masquer", &[&a.command]));
        if r.clicked() {
            if let Some(d) = dir {
                cmds.push(DevCmd::LaunchAgent(d.clone(), a.clone()));
            }
            ui.close_menu();
        }
        r.context_menu(|ui| {
            if ui.button(t("Masquer de cette liste")).clicked() {
                cmds.push(DevCmd::HideAgent(a.bin.clone()));
                ui.close_menu();
            }
        });
    }
    if let (false, Some(d)) = (agents.is_empty(), dir) {
        ui.menu_button(t("⎇  Dans une copie isolée"), |ui| {
            ui.label(egui::RichText::new(t("Nouvelle branche et nouveau dossier (git worktree) : plusieurs agents en parallèle sans conflit.")).small().weak());
            for a in agents {
                if ui.button(format!("✦  {}", a.name)).clicked() {
                    cmds.push(DevCmd::LaunchAgentIsolated(d.clone(), a.clone()));
                    ui.close_menu();
                }
            }
        });
    }
    ui.separator();
    if ui.button(t("Ajouter un agent…")).on_hover_text(t("Paramètres → Mode développeur")).clicked() {
        cmds.push(DevCmd::Settings);
        ui.close_menu();
    }
}

/// Petite icône de dossier / fichier (les émojis ne sont pas dans toutes les polices).
fn paint_fs_icon(painter: &egui::Painter, c: Pos2, is_dir: bool, color: Color32) {
    let stroke = Stroke::new(1.1_f32, color);
    if is_dir {
        let body = Rect::from_center_size(c + Vec2::new(0.0, 1.0), Vec2::new(13.0, 9.0));
        let tab = Rect::from_min_size(body.left_top() - Vec2::new(0.0, 2.0), Vec2::new(5.5, 2.5));
        painter.rect_filled(tab, 1.0, color);
        painter.rect_stroke(body, 1.5, stroke, egui::StrokeKind::Inside);
    } else {
        let r = Rect::from_center_size(c, Vec2::new(9.0, 12.0));
        let fold = 3.0;
        let pts = vec![
            r.left_top(),
            Pos2::new(r.right() - fold, r.top()),
            Pos2::new(r.right(), r.top() + fold),
            r.right_bottom(),
            r.left_bottom(),
            r.left_top(),
        ];
        painter.add(egui::Shape::line(pts, stroke));
        painter.line_segment([Pos2::new(r.right() - fold, r.top()), Pos2::new(r.right() - fold, r.top() + fold)], stroke);
        painter.line_segment([Pos2::new(r.right() - fold, r.top() + fold), Pos2::new(r.right(), r.top() + fold)], stroke);
    }
}

/// Icône de branche git suivie du nom de la branche.
fn branch_label(ui: &mut egui::Ui, branch: &str, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(10.0, 12.0), Sense::hover());
    let p = ui.painter();
    let stroke = Stroke::new(1.1_f32, color);
    let (x0, x1) = (rect.left() + 2.5, rect.right() - 1.5);
    let (top, bot) = (rect.top() + 2.0, rect.bottom() - 2.0);
    p.line_segment([Pos2::new(x0, top), Pos2::new(x0, bot)], stroke);
    p.circle_stroke(Pos2::new(x0, bot), 1.6, stroke);
    p.circle_stroke(Pos2::new(x0, top), 1.6, stroke);
    p.circle_stroke(Pos2::new(x1, top + 2.0), 1.6, stroke);
    p.line_segment([Pos2::new(x1, top + 3.6), Pos2::new(x0 + 0.8, bot - 2.5)], stroke);
    ui.label(egui::RichText::new(branch).small().color(color));
}

/// Icônes des boutons de la barre du haut.
#[derive(Clone, Copy)]
pub(super) enum TopIcon {
    Sidebar,
    Files,
    Changes,
}

/// Bouton bascule de la barre d'onglets (colonnes du mode développeur).
pub(super) fn top_toggle(ui: &mut egui::Ui, icon: TopIcon, label: &str, active: bool, fg: Color32) -> egui::Response {
    let font = egui::FontId::proportional(13.0);
    let color = if active { fg } else { fg.gamma_multiply(0.65) };
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, color);
    let icon_w = 16.0;
    let gap = if label.is_empty() { 0.0 } else { 6.0 };
    let size = Vec2::new(8.0 + icon_w + gap + galley.size().x + 8.0, 24.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let p = ui.painter();
    if active {
        p.rect_filled(rect, 6.0, fg.gamma_multiply(0.12));
    } else if resp.hovered() {
        p.rect_filled(rect, 6.0, fg.gamma_multiply(0.06));
    }
    let c = Pos2::new(rect.left() + 8.0 + icon_w / 2.0, rect.center().y);
    let stroke = Stroke::new(1.2_f32, color);
    match icon {
        TopIcon::Sidebar => {
            let r = Rect::from_center_size(c, Vec2::new(14.0, 11.0));
            p.rect_stroke(r, 2.0, stroke, egui::StrokeKind::Inside);
            let bar = Rect::from_min_max(r.min, Pos2::new(r.left() + 5.0, r.bottom()));
            if active {
                p.rect_filled(bar, 2.0, color.gamma_multiply(0.6));
            }
            p.line_segment([Pos2::new(bar.right(), r.top()), Pos2::new(bar.right(), r.bottom())], stroke);
        }
        TopIcon::Files => paint_fs_icon(p, c, false, color),
        TopIcon::Changes => paint_branch_icon(p, c, stroke),
    }
    if !label.is_empty() {
        p.galley(Pos2::new(c.x + icon_w / 2.0 + gap, rect.center().y - galley.size().y / 2.0), galley, color);
    }
    resp
}

/// Icône de branche git (deux points reliés), centrée sur `c`.
pub(super) fn paint_branch_icon(p: &egui::Painter, c: Pos2, stroke: Stroke) {
    let (x0, x1) = (c.x - 3.0, c.x + 3.5);
    let (top, bot) = (c.y - 5.0, c.y + 5.0);
    p.line_segment([Pos2::new(x0, top + 1.6), Pos2::new(x0, bot - 1.6)], stroke);
    p.circle_stroke(Pos2::new(x0, bot), 1.6, stroke);
    p.circle_stroke(Pos2::new(x0, top), 1.6, stroke);
    p.circle_stroke(Pos2::new(x1, top + 2.0), 1.6, stroke);
    p.line_segment([Pos2::new(x1, top + 3.6), Pos2::new(x0 + 0.8, bot - 2.5)], stroke);
}

/// Séparation horizontale que l'on peut tirer à la souris. Renvoie le déplacement vertical.
fn split_handle(ui: &mut egui::Ui, fg: Color32) -> f32 {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 9.0), Sense::drag());
    let active = resp.hovered() || resp.dragged();
    if active {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
    let y = rect.center().y;
    let color = if active { fg.gamma_multiply(0.45) } else { fg.gamma_multiply(0.12) };
    ui.painter().line_segment([Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)], Stroke::new(if active { 2.0 } else { 1.0_f32 }, color));
    let resp = resp.on_hover_text(t("Glisser pour redimensionner"));
    if resp.dragged() {
        resp.drag_delta().y
    } else {
        0.0
    }
}

fn flat_button(ui: &mut egui::Ui, text: &str, fg: Color32) -> egui::Response {
    ui.add(egui::Button::new(egui::RichText::new(text).color(fg)).fill(Color32::TRANSPARENT).stroke(Stroke::NONE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(shell_quote("a b", false).unwrap(), "'a b'");
        assert!(shell_quote("a\nb", false).is_none());
        if cfg!(windows) {
            // PowerShell : les apostrophes typographiques ferment aussi la chaîne.
            assert_eq!(shell_quote("l’erreur $(x)", false).unwrap(), "'l’’erreur $(x)'");
            assert!(shell_quote("a\"b", true).is_none());
        } else {
            assert_eq!(shell_quote("it's $(x)", false).unwrap(), "'it'\\''s $(x)'");
        }
    }

    #[test]
    fn program_names() {
        assert_eq!(program_of("codex").as_deref(), Some("codex"));
        assert_eq!(program_of("/usr/bin/claude --resume").as_deref(), Some("claude"));
        assert_eq!(program_of("npx @openai/codex@latest").as_deref(), Some("codex"));
        assert_eq!(program_of("FOO=1 gemini").as_deref(), Some("gemini"));
        assert_eq!(program_of("C:\\bin\\opencode.exe").as_deref(), Some("opencode"));
        assert_eq!(program_of("node /x/cli.js").as_deref(), Some("cli.js"));
    }

    #[test]
    fn extra_agents() {
        let a = parse_extra_agents("# commentaire\nMon agent = mybot --fast\nllm\n");
        assert_eq!(a.len(), 2);
        assert_eq!((a[0].name.as_str(), a[0].command.as_str(), a[0].bin.as_str()), ("Mon agent", "mybot --fast", "mybot"));
        assert_eq!(a[1].bin, "llm");
    }

    #[test]
    fn status_parse() {
        let out = b" M src/a.rs\0?? new.txt\0A  added.rs\0R  new.rs\0old.rs\0MM both.rs\0";
        let c = parse_status(out);
        assert_eq!(c.len(), 5);
        assert_eq!((c[0].code, c[0].staged), ('M', false));
        assert_eq!(c[1].code, '?');
        assert_eq!((c[2].code, c[2].staged), ('A', true));
        assert_eq!((c[3].path.as_str(), c[3].code), ("new.rs", 'R'));
        assert_eq!((c[4].code, c[4].staged), ('M', true));
    }

    #[test]
    fn diff_parse() {
        let d = parse_diff("diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -3,2 +3,3 @@ fn\n ctx\n-old\n+new\n+more\n");
        assert!(matches!(d[0], DiffLine::Hunk(_)));
        assert!(matches!(d[1], DiffLine::Ctx(Some(3), _)));
        assert!(matches!(d[2], DiffLine::Del(Some(4), _)));
        assert!(matches!(d[3], DiffLine::Add(Some(4), _)));
        assert!(matches!(d[4], DiffLine::Add(Some(5), _)));
    }

    #[test]
    fn git_status_diff_commit() {
        let dir = std::env::temp_dir().join(format!("novaterm-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| git_cmd(&dir).args(args).output();
        if git(&["init", "-q"]).is_err() {
            return; // git absent
        }
        let _ = git(&["config", "core.autocrlf", "false"]); // Windows : pas de CRLF
        let _ = git(&["config", "user.email", "test@example.invalid"]);
        let _ = git(&["config", "user.name", "Test"]);
        std::fs::write(dir.join("a.txt"), "un\ndeux\n").unwrap();
        let _ = git(&["add", "."]);
        let _ = git(&["commit", "-qm", "init"]);
        std::fs::write(dir.join("a.txt"), "un\ntrois\n").unwrap();
        std::fs::write(dir.join("b.txt"), "x\n").unwrap();
        std::fs::write(dir.join(".env"), "SECRET=1\n").unwrap();
        let st = spawn_git_status(dir.clone()).recv().unwrap();
        assert!(st.error.is_none(), "{:?}", st.error);
        assert_eq!(st.changes.len(), 3);
        let a = st.changes.iter().find(|c| c.path == "a.txt").unwrap();
        assert_eq!((a.code, a.added, a.removed), ('M', 1, 1));
        let (_, lines) = spawn_git_diff(dir.clone(), a.clone()).recv().unwrap();
        assert!(lines.iter().any(|l| matches!(l, DiffLine::Add(_, s) if s == "trois")));
        let res = spawn_commit(dir.clone(), "deuxième".into(), Some((vec!["a.txt".into(), "b.txt".into()], vec![".env".into()])), false).recv().unwrap();
        assert!(res.is_ok(), "{res:?}");
        // Le .env n'a pas été commité : il reste seul dans les changements.
        let left = spawn_git_status(dir.clone()).recv().unwrap().changes;
        assert_eq!(left.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(), vec![".env"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn quoting_and_secrets() {
        assert_eq!(shell_quote("src/a.rs", false).as_deref(), Some("src/a.rs"));
        assert!(shell_quote("a\nrm -rf ~", false).is_none());
        assert!(shell_quote("a\rb", false).is_none());
        if !cfg!(windows) {
            assert_eq!(shell_quote("it's $(x)", false).as_deref(), Some("'it'\\''s $(x)'"));
        }
        assert!(looks_secret(".env") && looks_secret("app/.env.local") && looks_secret("certs/server.key") && looks_secret("id_rsa"));
        assert!(!looks_secret(".env.example") && !looks_secret("src/main.rs") && !looks_secret("keys.rs"));
    }

    #[test]
    fn discard() {
        assert!(inside_repo("src/a.rs") && !inside_repo("../x") && !inside_repo("/etc/passwd") && !inside_repo("a/../../b") && !inside_repo(""));
        let dir = std::env::temp_dir().join(format!("novaterm-discard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| assert!(git_cmd(&dir).args(args).output().unwrap().status.success(), "{args:?}");
        git(&["init", "-q"]);
        git(&["config", "core.autocrlf", "false"]); // Windows : pas de CRLF
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(dir.join("a.txt"), "v1\n").unwrap();
        git(&["add", "a.txt"]);
        git(&["commit", "-q", "-m", "init"]);
        std::fs::write(dir.join("a.txt"), "v2\n").unwrap();
        std::fs::write(dir.join("new.txt"), "x").unwrap();
        discard_change(&dir, "a.txt", 'M').unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "v1\n");
        discard_change(&dir, "new.txt", '?').unwrap();
        assert!(!dir.join("new.txt").exists());
        assert!(discard_change(&dir, "../x", '?').is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn gemini_commands() {
        let f = Path::new("/p/src/main.rs");
        let c = gemini_command(GeminiAct::Explain, f, "gemini-4-hydrogen", false).unwrap();
        assert!(c.starts_with("gemini-api analyze -m gemini-4-hydrogen -i main.rs '"), "{c}");
        let c = gemini_command(GeminiAct::Transcribe, Path::new("/p/réunion du 3.m4a"), "m", false).unwrap();
        assert!(c.contains("-i 'réunion du 3.m4a'") && c.contains("--out 'réunion du 3.transcript.md'"), "{c}");
        assert!(gemini_command(GeminiAct::Explain, Path::new("/p/a\nb"), "m", false).is_none());
        assert_eq!(media_kind(Path::new("x.PDF")), "pdf");
    }

    #[test]
    fn resume() {
        use crate::config::ResumeChoice as R;
        assert_eq!(resume_command("claude", R::Last, ""), "claude --continue");
        assert_eq!(resume_command("claude", R::Pick, ""), "claude --resume");
        assert_eq!(resume_command("codex", R::Pick, ""), "codex resume");
        assert_eq!(resume_command("codex", R::Last, ""), "codex resume --last");
        assert_eq!(resume_command("agy", R::Pick, ""), "agy"); // pas de liste : nouvelle conversation
        assert_eq!(resume_command("claude", R::New, ""), "claude");
        let custom = "claude last = claude -c --fork-session\nmine pick = mine sessions\nbad\nx y z = w";
        assert_eq!(resume_command("claude", R::Last, custom), "claude -c --fork-session");
        assert_eq!(resume_command("mine", R::Pick, custom), "mine sessions");
        assert_eq!(resume_command("mine", R::Last, custom), "mine");
    }

    #[test]
    fn branch_header() {
        let s = parse_branch_header("## main...origin/main [ahead 2, behind 1]").unwrap();
        assert_eq!((s.branch.as_str(), s.upstream.as_deref(), s.ahead, s.behind), ("main", Some("origin/main"), 2, 1));
        assert_eq!(s.push_args().unwrap(), vec!["push"]);
        let s = parse_branch_header("## feat/x").unwrap();
        assert!(s.upstream.is_none() && s.push_args().is_none()); // pas de distant connu
        let s = SyncInfo { remote: Some("origin".into()), ..s };
        assert_eq!(s.push_args().unwrap(), vec!["push", "-u", "origin", "feat/x"]);
        assert!(parse_branch_header("## main...origin/main [gone]").unwrap().upstream.is_none());
        assert!(!parse_branch_header("## No commits yet on main").unwrap().has_commits);
        assert!(parse_branch_header("## HEAD (no branch)").is_none());
        let bad = SyncInfo { branch: "-x".into(), remote: Some("origin".into()), has_commits: true, ..Default::default() };
        assert!(bad.push_args().is_none());
    }

    #[test]
    fn push_and_pull() {
        let dir = std::env::temp_dir().join(format!("novaterm-push-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |at: &Path, args: &[&str]| assert!(git_cmd(at).args(args).output().unwrap().status.success(), "{args:?}");
        git(&dir, &["init", "-q", "--bare", "remote.git"]);
        let (a, b) = (dir.join("a"), dir.join("b"));
        for r in [&a, &b] {
            std::fs::create_dir_all(r).unwrap();
            git(r, &["init", "-q", "-b", "main"]);
            git(r, &["config", "core.autocrlf", "false"]); // Windows : pas de CRLF
            git(r, &["config", "user.email", "t@t"]);
            git(r, &["config", "user.name", "t"]);
            git(r, &["remote", "add", "origin", &dir.join("remote.git").display().to_string()]);
        }
        let status = |r: &Path| spawn_git_status(r.to_path_buf()).recv().unwrap().sync.unwrap();
        std::fs::write(a.join("f"), "1").unwrap();
        git(&a, &["add", "f"]);
        git(&a, &["commit", "-q", "-m", "un"]);
        // Branche jamais publiée : push -u.
        let s = status(&a);
        assert_eq!((s.upstream.as_deref(), s.remote.as_deref()), (None, Some("origin")));
        spawn_sync(a.clone(), s.push_args().unwrap()).recv().unwrap().unwrap();
        let s = status(&a);
        assert_eq!((s.upstream.as_deref(), s.ahead), (Some("origin/main"), 0));
        // Un commit de plus : ahead 1, puis poussé.
        std::fs::write(a.join("f"), "2").unwrap();
        git(&a, &["commit", "-q", "-am", "deux"]);
        assert_eq!(status(&a).ahead, 1);
        spawn_sync(a.clone(), status(&a).push_args().unwrap()).recv().unwrap().unwrap();
        assert_eq!(status(&a).ahead, 0);
        // L'autre copie récupère en avance rapide.
        git(&b, &["fetch", "-q", "origin"]);
        git(&b, &["checkout", "-q", "-b", "main", "--track", "origin/main"]);
        std::fs::write(a.join("f"), "3").unwrap();
        git(&a, &["commit", "-q", "-am", "trois"]);
        spawn_sync(a.clone(), vec!["push".into()]).recv().unwrap().unwrap();
        spawn_sync(b.clone(), vec!["pull".into(), "--ff-only".into()]).recv().unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(b.join("f")).unwrap(), "3");
        // Divergence : pull --ff-only refuse au lieu de fusionner.
        std::fs::write(b.join("g"), "b").unwrap();
        git(&b, &["add", "g"]);
        git(&b, &["commit", "-q", "-m", "b"]);
        std::fs::write(a.join("f"), "4").unwrap();
        git(&a, &["commit", "-q", "-am", "quatre"]);
        spawn_sync(a.clone(), vec!["push".into()]).recv().unwrap().unwrap();
        assert!(spawn_sync(b.clone(), vec!["pull".into(), "--ff-only".into()]).recv().unwrap().is_err());
        // Et un push refusé (en retard) remonte une erreur, sans forcer.
        assert!(spawn_sync(b.clone(), vec!["push".into()]).recv().unwrap().is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn worktrees() {
        let dir = std::env::temp_dir().join(format!("novaterm-wt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("proj");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| assert!(git_cmd(&repo).args(args).output().unwrap().status.success(), "{args:?}");
        git(&["init", "-q"]);
        git(&["config", "core.autocrlf", "false"]); // Windows : pas de CRLF
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        assert!(create_worktree(&repo, "claude").is_err()); // aucun commit
        std::fs::write(repo.join("a.txt"), "1").unwrap();
        git(&["add", "a.txt"]);
        git(&["commit", "-q", "-m", "init"]);
        let (wt, branch) = create_worktree(&repo, "claude").unwrap();
        assert_eq!(branch, "novaterm/claude-1");
        assert!(wt.ends_with("proj.worktrees/claude-1") && wt.join("a.txt").exists());
        assert_eq!(create_worktree(&repo, "claude").unwrap().1, "novaterm/claude-2");
        let (main, b) = worktree_info(&wt).unwrap();
        assert_eq!((main.canonicalize().unwrap(), b.as_str()), (repo.canonicalize().unwrap(), "novaterm/claude-1"));
        assert!(worktree_info(&repo).is_none());
        // Travail non commité : git refuse de supprimer la copie.
        std::fs::write(wt.join("b.txt"), "x").unwrap();
        assert!(remove_worktree(&wt).is_err());
        std::fs::remove_file(wt.join("b.txt")).unwrap();
        assert!(remove_worktree(&wt).unwrap().contains("novaterm/claude-1"));
        assert!(!wt.exists());
        assert!(safe_ref("novaterm/claude-1") && !safe_ref("-x") && !safe_ref("a;b") && !safe_ref("a..b"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn spaces() {
        let dir = std::env::temp_dir().join(format!("novaterm-dev-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("repo/.git")).unwrap();
        std::fs::create_dir_all(dir.join("repo/src/deep")).unwrap();
        std::fs::create_dir_all(dir.join("plain/sub")).unwrap();
        std::fs::write(dir.join("repo/.git/HEAD"), "ref: refs/heads/dev\n").unwrap();
        assert_eq!(space_of(&dir.join("repo/src/deep")), dir.join("repo"));
        // Un autre test lancé en parallèle peut créer un instant « /tmp/.git » :
        // le dossier temporaire entier ressemble alors à un dépôt.
        if !std::env::temp_dir().join(".git").exists() {
            assert_eq!(space_of(&dir.join("plain/sub")), dir.join("plain/sub"));
        }
        assert_eq!(git_branch(&dir.join("repo")).as_deref(), Some("dev"));
        let _ = std::fs::remove_dir_all(dir);
    }
}

