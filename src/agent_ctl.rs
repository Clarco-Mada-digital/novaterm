//! Contrôle de NovaTerm par les agents d'IA (sous-module de `app`) : côté fenêtre
//! du serveur MCP. `mcp_client.rs` est le côté agent (`novaterm --mcp`).
//!
//! Sécurité :
//! - rien n'écoute tant que l'option est sur « Désactivé » (par défaut) ;
//! - écoute sur 127.0.0.1 seulement, avec un jeton aléatoire écrit dans un
//!   fichier lisible par l'utilisateur seul ;
//! - « Lecture seule » refuse toute action ; « Demander » affiche une demande
//!   qui ne s'accepte qu'à la souris (une touche Entrée tapée dans le terminal
//!   au mauvais moment ne vaut pas accord) ;
//! - par défaut, un agent ne voit que les terminaux ouverts par des agents ;
//! - une commande tient sur une ligne et ne contient aucun caractère de contrôle :
//!   ce qui est affiché dans la demande est exactement ce qui sera tapé ;
//! - un fichier de configuration importé ne change jamais ces réglages.

use super::*;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::config::AgentControl;

/// Délai avant que les boutons d'une demande deviennent actifs (anti-clic réflexe).
const ASK_ARM: f64 = 0.7;
/// Longueur maximale d'une commande ou d'un texte envoyé par un agent.
const MAX_INPUT: usize = 4000;
/// Sortie maximale renvoyée (on garde la fin).
const MAX_OUT: usize = 30_000;

type Reply = Result<Value, String>;

pub(super) struct Request {
    caller: Option<u64>,
    tool: String,
    args: Value,
    reply: Sender<Reply>,
}

struct Bridge {
    rx: Receiver<Request>,
    file: PathBuf,
    port: u16,
    stop: Arc<AtomicBool>,
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = std::fs::remove_file(&self.file);
        // Débloque `accept` pour que le fil se termine.
        let _ = TcpStream::connect_timeout(&([127, 0, 0, 1], self.port).into(), Duration::from_millis(200));
    }
}

/// Action en attente d'accord.
struct Ask {
    req: Request,
    /// Qui demande (nom de l'agent, sinon « Un agent »).
    who: String,
    what: String,
    detail: String,
    shown_at: Option<f64>,
}

#[derive(Default)]
pub(super) struct AgentCtl {
    bridge: Option<Bridge>,
    /// Échec de démarrage déjà signalé (pas de toast à chaque image).
    failed: bool,
    pending: VecDeque<Ask>,
    /// « Toujours autoriser » choisi : jusqu'à la fermeture de NovaTerm.
    session_allow: bool,
    /// Terminaux ouverts par un agent : panneau → panneau de l'agent (s'il est connu).
    pub(super) opened: HashMap<u64, Option<u64>>,
    /// Journal des actions demandées (les plus récentes à la fin) : (moment, texte, acceptée ?).
    log: VecDeque<(std::time::Instant, String, bool)>,
}

impl AgentCtl {
    pub(super) fn listening(&self) -> bool {
        self.bridge.is_some()
    }

    fn record(&mut self, text: String, ok: bool) {
        if self.log.len() >= 200 {
            self.log.pop_front();
        }
        self.log.push_back((std::time::Instant::now(), text, ok));
    }

    /// Journal pour les paramètres, du plus récent au plus ancien.
    pub(super) fn log_lines(&self) -> Vec<(String, bool)> {
        self.log
            .iter()
            .rev()
            .take(50)
            .map(|(at, text, ok)| {
                let s = at.elapsed().as_secs();
                let ago = if s < 60 { crate::i18n::tf("il y a {} s", &[&s]) } else if s < 3600 { crate::i18n::tf("il y a {} min", &[&(s / 60)]) } else { crate::i18n::tf("il y a {} h", &[&(s / 3600)]) };
                (format!("{ago} · {text}"), *ok)
            })
            .collect()
    }
}

/// Jeton aléatoire du système ; None plutôt qu'un jeton devinable.
fn token() -> Option<String> {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).ok()?;
    Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Comparaison en temps constant (le jeton ne fuit pas par la durée de réponse).
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn start_bridge(ctx: egui::Context) -> Option<Bridge> {
    let token = token()?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let file = crate::mcp_client::bridge_file(std::process::id())?;
    std::fs::create_dir_all(file.parent()?).ok()?;
    crate::quake::write_private(&file, &format!("{port} {token}")).ok()?;
    let (tx, rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            if stop2.load(Ordering::SeqCst) {
                break;
            }
            let Ok(stream) = stream else { continue };
            let (tx, token, ctx) = (tx.clone(), token.clone(), ctx.clone());
            // Un fil par connexion : une demande en attente d'accord ne bloque pas les lectures.
            std::thread::spawn(move || serve_conn(stream, &token, tx, ctx));
        }
    });
    Some(Bridge { rx, file, port, stop })
}

fn serve_conn(mut stream: TcpStream, token: &str, tx: Sender<Request>, ctx: egui::Context) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut line = String::new();
    let Ok(clone) = stream.try_clone() else { return };
    if BufReader::new(clone).take(1024 * 1024).read_line(&mut line).is_err() {
        return;
    }
    let Ok(msg) = serde_json::from_str::<Value>(&line) else { return };
    if !same(msg["token"].as_str().unwrap_or(""), token) {
        return; // pas de réponse : rien à apprendre pour un intrus
    }
    let (rtx, rrx) = mpsc::channel();
    let req = Request {
        caller: msg["caller"].as_u64(),
        tool: msg["tool"].as_str().unwrap_or("").to_string(),
        args: msg["args"].clone(),
        reply: rtx,
    };
    if tx.send(req).is_err() {
        return;
    }
    ctx.request_repaint();
    let reply = rrx.recv_timeout(Duration::from_secs(590)).unwrap_or_else(|e| {
        Err(match e {
            mpsc::RecvTimeoutError::Timeout => t("Pas de réponse de l'utilisateur à temps"),
            mpsc::RecvTimeoutError::Disconnected => t("Demande annulée (NovaTerm fermé ou contrôle désactivé)"),
        }
        .to_string())
    });
    let out = match reply {
        Ok(data) => json!({ "ok": true, "data": data }),
        Err(e) => json!({ "ok": false, "error": e }),
    };
    let _ = stream.write_all(format!("{out}\n").as_bytes());
}

/// Action qui modifie quelque chose (refusée en lecture seule, soumise à accord).
fn is_action(tool: &str) -> bool {
    matches!(tool, "open_terminal" | "run_command" | "send_text" | "interrupt" | "close_terminal")
}

/// Texte tapé pour l'agent : une ligne, sans caractère de contrôle.
fn clean_line(s: &str, what: &str) -> Result<String, String> {
    if s.chars().any(|c| c.is_control()) {
        return Err(crate::i18n::tf("{} : une seule ligne, sans caractère de contrôle", &[&what]));
    }
    if s.len() > MAX_INPUT {
        return Err(crate::i18n::tf("{} trop long", &[&what]));
    }
    Ok(s.to_string())
}

fn clip_end(text: String) -> String {
    if text.len() <= MAX_OUT {
        return text;
    }
    let mut start = text.len() - MAX_OUT;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_string()
}

impl NovaApp {
    /// À chaque image : démarre / arrête l'écoute selon le réglage, traite les demandes.
    pub(super) fn agent_ctl_poll(&mut self) {
        let mode = self.config.agent_control;
        if mode == AgentControl::Off {
            if self.agent_ctl.bridge.take().is_some() {
                for ask in self.agent_ctl.pending.drain(..) {
                    let _ = ask.req.reply.send(Err(t("Contrôle par les agents désactivé").to_string()));
                }
                self.agent_ctl.session_allow = false;
            }
            self.agent_ctl.failed = false;
            return;
        }
        if self.agent_ctl.bridge.is_none() && !self.agent_ctl.failed {
            self.agent_ctl.bridge = start_bridge(self.ctx.clone());
            if self.agent_ctl.bridge.is_none() {
                self.agent_ctl.failed = true;
                self.toast(t("Contrôle par les agents : impossible d'ouvrir le canal local"));
            }
        }
        let mut reqs = Vec::new();
        if let Some(b) = &self.agent_ctl.bridge {
            while let Ok(r) = b.rx.try_recv() {
                reqs.push(r);
            }
        }
        let panes = &self.panes;
        self.agent_ctl.opened.retain(|id, _| panes.contains_key(id));
        for req in reqs {
            self.agent_handle(req);
        }
    }

    fn agent_handle(&mut self, req: Request) {
        let mode = self.config.agent_control;
        let action = is_action(&req.tool);
        if action && mode == AgentControl::ReadOnly {
            let _ = req.reply.send(Err(t("Refusé : NovaTerm est réglé en lecture seule pour les agents").to_string()));
            return;
        }
        // Vérifications d'abord : une demande invalide n'est jamais montrée.
        let (what, detail) = match self.agent_describe(&req) {
            Ok(d) => d,
            Err(e) => {
                let _ = req.reply.send(Err(e));
                return;
            }
        };
        if action && mode == AgentControl::Ask && !self.agent_ctl.session_allow {
            let who = req
                .caller
                .and_then(|c| self.dev.pane_agent.get(&c).cloned())
                .map(|bin| self.agent_name(&bin))
                .unwrap_or_else(|| t("Un agent").to_string());
            self.agent_ctl.pending.push_back(Ask { req, who, what, detail, shown_at: None });
            // NovaTerm en arrière-plan : la fenêtre se signale (barre des tâches).
            if !self.ctx.input(|i| i.focused) {
                self.ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
            }
            return;
        }
        if action {
            self.toast(crate::i18n::tf("Agent : {}", &[&Self::one_line(&format!("{what} {detail}"), 80)]));
        }
        let res = self.agent_exec(&req);
        if action {
            let line = Self::one_line(&format!("{what} {detail}"), 120);
            let ok = res.is_ok();
            self.agent_ctl.record(line, ok);
        }
        let _ = req.reply.send(res);
    }

    /// Terminal accessible à l'agent ?
    fn agent_pane(&self, args: &Value) -> Result<u64, String> {
        let id = args["terminal"].as_u64().ok_or_else(|| t("Paramètre « terminal » manquant").to_string())?;
        if !self.panes.contains_key(&id) || !self.tabs.iter().any(|t| t.tree.contains(id)) {
            return Err(crate::i18n::tf("Terminal {} introuvable (voir list_terminals)", &[&id]));
        }
        if !self.config.agent_control_all && !self.agent_ctl.opened.contains_key(&id) {
            return Err(t("Terminal non accessible : seuls ceux ouverts par un agent le sont (réglage de l'utilisateur)").to_string());
        }
        Ok(id)
    }

    /// (action, détail) affichés à l'utilisateur ; Err si la demande est invalide.
    fn agent_describe(&self, req: &Request) -> Result<(String, String), String> {
        let a = &req.args;
        let title = |id: u64| format!("« {} »", Self::one_line(&self.pane_title(id), 40));
        Ok(match req.tool.as_str() {
            "list_terminals" => (String::new(), String::new()),
            "read_terminal" | "command_status" => {
                self.agent_pane(a)?;
                (String::new(), String::new())
            }
            "open_terminal" => {
                let cmd = clean_line(a["command"].as_str().unwrap_or(""), t("Commande"))?;
                clean_line(a["title"].as_str().unwrap_or(""), t("Titre"))?;
                let dir = self.agent_cwd(req)?;
                let d = if cmd.is_empty() { dev::tilde(&dir) } else { format!("{cmd}\n{}", dev::tilde(&dir)) };
                (t("Ouvrir un terminal").to_string(), d)
            }
            "run_command" => {
                let id = self.agent_pane(a)?;
                let cmd = clean_line(a["command"].as_str().unwrap_or(""), t("Commande"))?;
                if cmd.trim().is_empty() {
                    return Err(t("Commande vide").to_string());
                }
                if let Some(cur) = self.panes.get(&id).and_then(|p| p.running.and_then(|b| p.block(b))) {
                    return Err(crate::i18n::tf("Le terminal {} est occupé par « {} » : attendez, utilisez interrupt ou un autre terminal", &[&id, &cur.command]));
                }
                (crate::i18n::tf("Lancer dans {}", &[&title(id)]), cmd)
            }
            "send_text" => {
                let id = self.agent_pane(a)?;
                let text = clean_line(a["text"].as_str().unwrap_or(""), t("Texte"))?;
                let enter = if a["enter"].as_bool() == Some(true) { " ⏎" } else { "" };
                (crate::i18n::tf("Taper dans {}", &[&title(id)]), format!("{text}{enter}"))
            }
            "interrupt" => {
                let id = self.agent_pane(a)?;
                (crate::i18n::tf("Interrompre (Ctrl+C) {}", &[&title(id)]), String::new())
            }
            "close_terminal" => {
                let id = self.agent_pane(a)?;
                if !self.agent_ctl.opened.contains_key(&id) {
                    return Err(t("Seuls les terminaux ouverts par un agent peuvent être fermés").to_string());
                }
                (crate::i18n::tf("Fermer {}", &[&title(id)]), String::new())
            }
            other => return Err(crate::i18n::tf("Outil inconnu : {}", &[&other])),
        })
    }

    /// Dossier d'un nouveau terminal : demandé (absolu, existant), sinon celui de l'agent.
    fn agent_cwd(&self, req: &Request) -> Result<PathBuf, String> {
        if let Some(c) = req.args["cwd"].as_str().filter(|c| !c.is_empty()) {
            let p = PathBuf::from(c);
            if !p.is_absolute() || !p.is_dir() {
                return Err(crate::i18n::tf("Dossier introuvable (chemin absolu attendu) : {}", &[&c]));
            }
            return Ok(p);
        }
        req.caller
            .and_then(|c| self.panes.get(&c))
            .and_then(|p| p.cwd())
            .or_else(|| self.start_cwd())
            .or_else(dirs::home_dir)
            .ok_or_else(|| t("Aucun dossier de travail").to_string())
    }

    fn agent_exec(&mut self, req: &Request) -> Reply {
        let a = &req.args;
        match req.tool.as_str() {
            "list_terminals" => {
                let mut list = Vec::new();
                for tab in &self.tabs {
                    for id in tab.tree.leaves() {
                        let opened = self.agent_ctl.opened.contains_key(&id);
                        if !self.config.agent_control_all && !opened {
                            continue;
                        }
                        let Some(p) = self.panes.get(&id) else { continue };
                        let running = p.running.and_then(|b| p.block(b)).map(|b| b.command.clone());
                        list.push(json!({
                            "terminal": id,
                            "title": self.pane_title(id),
                            "cwd": p.cwd().map(|d| d.display().to_string()),
                            "running": running,
                            "opened_by_agent": opened,
                            "is_yours": req.caller == Some(id),
                        }));
                    }
                }
                if list.is_empty() && !self.config.agent_control_all {
                    return Ok(json!(t("Aucun terminal accessible. Ouvrez-en un avec open_terminal (l'utilisateur n'a pas donné accès à ses propres terminaux).")));
                }
                Ok(Value::Array(list))
            }
            "read_terminal" => {
                let id = self.agent_pane(a)?;
                let lines = a["lines"].as_u64().unwrap_or(80).clamp(1, 2000) as usize;
                let text = self.panes.get(&id).map(|p| p.tail_text(lines)).unwrap_or_default();
                Ok(json!({ "terminal": id, "text": clip_end(text) }))
            }
            "command_status" => {
                let id = self.agent_pane(a)?;
                let p = self.panes.get(&id).ok_or("?")?;
                let last = p.blocks.last().map(|b| {
                    let output = if b.finished.is_some() { p.block_output(b.id).map(clip_end) } else { None };
                    json!({
                        "id": b.id,
                        "command": b.command,
                        "exit": b.finished.map(|(c, _)| c),
                        "seconds": b.elapsed().as_secs_f64(),
                        "output": output,
                    })
                });
                Ok(json!({
                    "terminal": id,
                    "integration": p.integration,
                    "running": p.running.and_then(|b| p.block(b)).map(|b| b.command.clone()),
                    "quiet_ms": p.last_output.elapsed().as_millis() as u64,
                    "exited": p.exited,
                    "last": last,
                }))
            }
            "open_terminal" => {
                let dir = self.agent_cwd(req)?;
                let cmd = clean_line(a["command"].as_str().unwrap_or(""), t("Commande"))?;
                let name = clean_line(a["title"].as_str().unwrap_or(""), t("Titre"))?;
                let name: String = if name.trim().is_empty() { t("Agent").to_string() } else { name.trim().chars().take(40).collect() };
                let split = a["split"].as_bool().unwrap_or(self.config.agent_open_split);
                let caller_tab = req.caller.and_then(|c| self.tabs.iter().position(|t| t.tree.contains(c)).map(|ti| (c, ti)));
                let id = match (split, caller_tab) {
                    (true, Some((caller, ti))) => {
                        let size = self.pane_rects.iter().find(|(p, _)| *p == caller).map(|(_, r)| {
                            let mut r = *r;
                            r.set_width(r.width() / 2.0 - 3.0);
                            let (c, l) = render::grid_size(r, &self.config, self.metrics);
                            (c.saturating_sub(1).max(2), l.max(1))
                        });
                        let id = self.spawn_pane_sized(Some(dir.clone()), size.unwrap_or((80, 24))).ok_or_else(|| t("Échec du lancement du shell").to_string())?;
                        // Le focus reste où il est : l'agent ne vole pas le clavier.
                        self.tabs[ti].tree.split(caller, Dir::Horizontal, id);
                        self.tabs[ti].zoomed = None;
                        id
                    }
                    _ => {
                        let id = self.spawn_pane(Some(dir.clone())).ok_or_else(|| t("Échec du lancement du shell").to_string())?;
                        let mut tab = Tab::new(id);
                        tab.title = Some(format!("◆ {name}"));
                        // Onglet ajouté en arrière-plan, juste après celui de l'agent.
                        let at = caller_tab.map(|(_, ti)| ti + 1).unwrap_or(self.tabs.len()).min(self.tabs.len());
                        self.tabs.insert(at, tab);
                        if at <= self.active && self.tabs.len() > 1 {
                            self.active += 1;
                        }
                        id
                    }
                };
                self.agent_ctl.opened.insert(id, req.caller);
                self.dev.pane_space.insert(id, dev::space_of(&dir));
                if !cmd.trim().is_empty() {
                    if let Some(p) = self.panes.get_mut(&id) {
                        p.write_input(format!("{cmd}\r").as_bytes());
                    }
                }
                Ok(json!({ "terminal": id, "last_block": 0, "title": name }))
            }
            "run_command" => {
                let id = self.agent_pane(a)?;
                let cmd = clean_line(a["command"].as_str().unwrap_or(""), t("Commande"))?;
                let p = self.panes.get_mut(&id).ok_or("?")?;
                let last_block = p.blocks.last().map(|b| b.id).unwrap_or(0);
                let already_empty = p.cmdline.as_ref().is_some_and(|(_, b)| b.is_empty());
                let mut bytes = if already_empty { Vec::new() } else { p.line_clear.to_vec() };
                bytes.extend_from_slice(cmd.as_bytes());
                bytes.push(b'\r');
                p.write_input(&bytes);
                Ok(json!({ "terminal": id, "last_block": last_block }))
            }
            "send_text" => {
                let id = self.agent_pane(a)?;
                let mut text = clean_line(a["text"].as_str().unwrap_or(""), t("Texte"))?;
                if a["enter"].as_bool() == Some(true) {
                    text.push('\r');
                }
                if let Some(p) = self.panes.get_mut(&id) {
                    p.write_input(text.as_bytes());
                }
                Ok(json!(t("Texte envoyé")))
            }
            "interrupt" => {
                let id = self.agent_pane(a)?;
                if let Some(p) = self.panes.get_mut(&id) {
                    p.write_input(b"\x03");
                }
                Ok(json!(t("Ctrl+C envoyé")))
            }
            "close_terminal" => {
                let id = self.agent_pane(a)?;
                if !self.agent_ctl.opened.contains_key(&id) {
                    return Err(t("Seuls les terminaux ouverts par un agent peuvent être fermés").to_string());
                }
                self.remove_pane(id);
                Ok(json!(t("Terminal fermé")))
            }
            other => Err(crate::i18n::tf("Outil inconnu : {}", &[&other])),
        }
    }

    /// Demande d'accord (mode « Demander avant chaque action »).
    pub(super) fn render_agent_ask(&mut self, ctx: &egui::Context, time: f64) {
        let waiting = self.agent_ctl.pending.len().saturating_sub(1);
        let Some(ask) = self.agent_ctl.pending.front_mut() else { return };
        let shown = *ask.shown_at.get_or_insert(time);
        let armed = time - shown >= ASK_ARM;
        if !armed {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let accent = rgb(self.theme.cursor);
        let (mut allow, mut always, mut deny) = (false, false, false);
        egui::Modal::new(Id::new("agent_ask")).show(ctx, |ui| {
            ui.set_max_width(460.0);
            ui.heading(crate::i18n::tf("{} demande votre accord", &[&ask.who]));
            ui.add_space(6.0);
            ui.label(egui::RichText::new(&ask.what).strong());
            if !ask.detail.is_empty() {
                egui::Frame::new().fill(ui.visuals().extreme_bg_color).corner_radius(6.0).inner_margin(8.0).show(ui, |ui| {
                    ui.add(egui::Label::new(egui::RichText::new(&ask.detail).monospace()).wrap());
                });
            }
            if waiting > 0 {
                ui.label(egui::RichText::new(crate::i18n::tf("{} autre(s) demande(s) en attente", &[&waiting])).small().weak());
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let primary = egui::Button::new(egui::RichText::new(t("Autoriser")).strong()).stroke(Stroke::new(1.0_f32, accent));
                allow = ui.add_enabled(armed, primary).clicked();
                always = ui
                    .add_enabled(armed, egui::Button::new(t("Toujours (jusqu'à la fermeture)")))
                    .on_hover_text(t("Les prochaines actions des agents seront acceptées sans demander, jusqu'à ce que vous fermiez NovaTerm."))
                    .clicked();
                deny = ui.button(t("Refuser (Échap)")).clicked();
            });
        });
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            deny = true;
        }
        if !(allow || always || deny) {
            return;
        }
        let Some(ask) = self.agent_ctl.pending.pop_front() else { return };
        if deny {
            self.agent_ctl.record(format!("{} — {} {}", t("refusé"), ask.what, Self::one_line(&ask.detail, 100)), false);
            let _ = ask.req.reply.send(Err(t("Refusé par l'utilisateur. Ne retentez pas sans lui demander.").to_string()));
            return;
        }
        if always {
            self.agent_ctl.session_allow = true;
        }
        // L'état a pu changer pendant l'attente (terminal fermé, commande lancée…).
        let res = self.agent_describe(&ask.req).and_then(|_| self.agent_exec(&ask.req));
        self.agent_ctl.record(Self::one_line(&format!("{} {}", ask.what, ask.detail), 120), res.is_ok());
        let _ = ask.req.reply.send(res);
    }

    /// Un dialogue d'accord est affiché (le clavier ne va pas au terminal).
    pub(super) fn agent_asking(&self) -> bool {
        !self.agent_ctl.pending.is_empty()
    }

    pub(super) fn agent_ctl_stop(&mut self) {
        for ask in self.agent_ctl.pending.drain(..) {
            let _ = ask.req.reply.send(Err(t("Demande annulée (NovaTerm fermé ou contrôle désactivé)").to_string()));
        }
        self.agent_ctl.bridge = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks() {
        assert!(same("abc", "abc") && !same("abc", "abd") && !same("abc", "ab"));
        assert!(clean_line("cargo test", "x").is_ok());
        assert!(clean_line("ls\nrm -rf ~", "x").is_err());
        assert!(clean_line("a\x1b[2J", "x").is_err());
        assert!(is_action("run_command") && !is_action("read_terminal"));
        assert_eq!(token().map(|t| t.len()), Some(48));
    }
}
