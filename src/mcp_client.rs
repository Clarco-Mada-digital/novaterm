//! `novaterm --mcp` : serveur MCP (Model Context Protocol) lancé par un agent d'IA
//! (Claude Code, Codex, OpenCode, Gemini…). Il permet à l'agent de piloter les
//! terminaux de NovaTerm : ouvrir un terminal (pour un sous-agent, des tests, un
//! serveur de dev…), y lancer une commande et lire son résultat.
//!
//! Ce processus parle MCP (JSON-RPC, une ligne par message) sur son entrée et sa
//! sortie standard, et relaie chaque outil à la fenêtre NovaTerm ouverte par un
//! canal local (127.0.0.1, port + jeton dans un fichier lisible par l'utilisateur
//! seul). C'est la fenêtre qui décide : rien n'est possible tant que l'option
//! n'est pas activée dans les paramètres, et chaque action peut demander une
//! confirmation.
//!
//! Fichier autonome (std + serde_json + dirs) : il est aussi compilé dans
//! `novaterm-cli`, le binaire console utilisé sous Windows.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// Dossier des fichiers « port jeton » des fenêtres NovaTerm.
pub fn bridge_dir() -> Option<PathBuf> {
    Some(dirs::runtime_dir().or_else(dirs::cache_dir)?.join("novaterm"))
}

/// Fichier « port jeton » d'une fenêtre (identifiée par son PID).
pub fn bridge_file(pid: u32) -> Option<PathBuf> {
    Some(bridge_dir()?.join(format!("mcp-{pid}.port")))
}

/// Taille maximale d'une réponse de la fenêtre.
const MAX_REPLY: u64 = 4 * 1024 * 1024;

/// Fenêtres candidates : celle qui a lancé l'agent (NOVATERM_INSTANCE) d'abord,
/// puis les autres, de la plus récente à la plus ancienne.
fn candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(p) = std::env::var("NOVATERM_INSTANCE").ok().and_then(|v| v.parse().ok()).and_then(bridge_file) {
        out.push(p);
    }
    if let Some(dir) = bridge_dir() {
        let mut others: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("mcp-"))
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        others.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, p) in others {
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// Envoie une requête à la fenêtre NovaTerm. Erreur lisible si aucune n'écoute.
fn call_window(tool: &str, args: &Value, timeout: Duration) -> Result<Value, String> {
    let caller: Option<u64> = std::env::var("NOVATERM_PANE_ID").ok().and_then(|v| v.parse().ok());
    for file in candidates() {
        let Ok(info) = std::fs::read_to_string(&file) else { continue };
        let mut parts = info.split_whitespace();
        let (Some(port), Some(token)) = (parts.next().and_then(|p| p.parse::<u16>().ok()), parts.next()) else { continue };
        let Ok(mut stream) = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(500)) else { continue };
        let _ = stream.set_read_timeout(Some(timeout));
        let req = json!({ "token": token, "caller": caller, "tool": tool, "args": args });
        if stream.write_all(format!("{req}\n").as_bytes()).is_err() {
            continue;
        }
        let mut line = String::new();
        BufReader::new(stream).take(MAX_REPLY).read_line(&mut line).map_err(|e| format!("NovaTerm ne répond pas : {e}"))?;
        let reply: Value = serde_json::from_str(&line).map_err(|_| "Réponse illisible de NovaTerm".to_string())?;
        return if reply["ok"].as_bool() == Some(true) { Ok(reply["data"].clone()) } else { Err(reply["error"].as_str().unwrap_or("Refusé").to_string()) };
    }
    Err("NovaTerm n'est pas ouvert, ou le contrôle par les agents est désactivé \
         (NovaTerm → Paramètres → Mode développeur → Contrôle par les agents)."
        .into())
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object", "properties": properties, "required": required },
    })
}

fn tools() -> Value {
    let terminal = json!({ "type": "integer", "description": "Identifiant du terminal (voir list_terminals)." });
    json!([
        tool(
            "list_terminals",
            "Liste les terminaux NovaTerm accessibles : identifiant, titre, dossier, commande en cours, \
             s'il a été ouvert par un agent. Selon les réglages de l'utilisateur, seuls les terminaux \
             ouverts par des agents peuvent être visibles.",
            json!({}),
            &[],
        ),
        tool(
            "open_terminal",
            "Ouvre un nouveau terminal NovaTerm (onglet, ou panneau à côté du vôtre avec split=true), \
             par exemple pour lancer des tests, un serveur de développement ou un sous-agent. \
             Lance `command` s'il est donné. Renvoie l'identifiant du terminal.",
            json!({
                "cwd": { "type": "string", "description": "Dossier de travail (absolu). Par défaut : celui de l'agent." },
                "command": { "type": "string", "description": "Commande à lancer (une ligne)." },
                "title": { "type": "string", "description": "Titre court de l'onglet." },
                "split": { "type": "boolean", "description": "Ouvrir à côté du terminal de l'agent plutôt que dans un nouvel onglet." }
            }),
            &[],
        ),
        tool(
            "run_command",
            "Lance une commande (une ligne) dans un terminal et attend sa fin (wait_seconds, 30 par défaut, \
             0 pour ne pas attendre). Renvoie le code de retour et la sortie. Pour un programme qui ne se \
             termine pas (serveur), utilisez wait_seconds=0 puis read_terminal.",
            json!({
                "terminal": terminal,
                "command": { "type": "string" },
                "wait_seconds": { "type": "integer", "minimum": 0, "maximum": 600 }
            }),
            &["terminal", "command"],
        ),
        tool(
            "read_terminal",
            "Lit les dernières lignes affichées par un terminal.",
            json!({ "terminal": terminal, "lines": { "type": "integer", "minimum": 1, "maximum": 2000 } }),
            &["terminal"],
        ),
        tool(
            "command_status",
            "État d'un terminal : commande en cours ou dernière commande terminée (code de retour, durée, sortie).",
            json!({ "terminal": terminal }),
            &["terminal"],
        ),
        tool(
            "send_text",
            "Tape du texte dans un terminal (réponse à une question d'un programme, par exemple). \
             `enter` ajoute la touche Entrée. Les caractères de contrôle sont refusés : utilisez interrupt pour Ctrl+C.",
            json!({ "terminal": terminal, "text": { "type": "string" }, "enter": { "type": "boolean" } }),
            &["terminal", "text"],
        ),
        tool("interrupt", "Envoie Ctrl+C au programme en cours dans un terminal.", json!({ "terminal": terminal }), &["terminal"]),
        tool(
            "close_terminal",
            "Ferme un terminal ouvert par un agent (les terminaux de l'utilisateur ne peuvent pas être fermés).",
            json!({ "terminal": terminal }),
            &["terminal"],
        ),
    ])
}

/// Longueur maximale d'une sortie renvoyée à l'agent (on garde la fin).
const MAX_OUTPUT: usize = 30_000;

fn clip(text: &str) -> String {
    if text.len() <= MAX_OUTPUT {
        return text.to_string();
    }
    let mut start = text.len() - MAX_OUTPUT;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("[… {} caractères coupés …]\n{}", start, &text[start..])
}

/// Exécute un outil. Ok(texte) ou Err(message d'erreur pour l'agent).
fn run_tool(name: &str, args: &Value) -> Result<String, String> {
    match name {
        "run_command" => {
            let wait = args["wait_seconds"].as_u64().unwrap_or(30).min(600);
            // L'attente de confirmation de l'utilisateur peut être longue.
            let started = call_window(name, args, Duration::from_secs(600))?;
            let id = started["terminal"].clone();
            if wait == 0 {
                return Ok(format!("Commande lancée dans le terminal {id}. Suivez-la avec command_status ou read_terminal."));
            }
            let before = started["last_block"].as_u64().unwrap_or(0);
            let deadline = Instant::now() + Duration::from_secs(wait);
            let t0 = Instant::now();
            loop {
                std::thread::sleep(Duration::from_millis(250));
                let st = call_window("command_status", &json!({ "terminal": id }), Duration::from_secs(10))?;
                let done = if st["integration"].as_bool() == Some(true) {
                    st["last"]["id"].as_u64().unwrap_or(0) > before && st["last"]["exit"].is_i64()
                } else {
                    // Sans intégration shell : on attend que la sortie se calme.
                    t0.elapsed() > Duration::from_millis(800) && st["quiet_ms"].as_u64().unwrap_or(0) > 1500
                };
                if done {
                    if st["integration"].as_bool() == Some(true) {
                        let last = &st["last"];
                        return Ok(format!(
                            "Terminal {id} — terminé, code de retour {} ({:.1} s)\n\n{}",
                            last["exit"],
                            last["seconds"].as_f64().unwrap_or(0.0),
                            clip(last["output"].as_str().unwrap_or(""))
                        ));
                    }
                    let screen = call_window("read_terminal", &json!({ "terminal": id, "lines": 200 }), Duration::from_secs(10))?;
                    return Ok(format!("Terminal {id} (fin non détectable : intégration shell absente)\n\n{}", clip(screen["text"].as_str().unwrap_or(""))));
                }
                if Instant::now() > deadline {
                    let screen = call_window("read_terminal", &json!({ "terminal": id, "lines": 120 }), Duration::from_secs(10))?;
                    return Ok(format!(
                        "Terminal {id} — toujours en cours après {wait} s (la commande continue). Écran actuel :\n\n{}",
                        clip(screen["text"].as_str().unwrap_or(""))
                    ));
                }
            }
        }
        "read_terminal" => {
            let r = call_window(name, args, Duration::from_secs(10))?;
            Ok(clip(r["text"].as_str().unwrap_or("")))
        }
        _ => {
            let r = call_window(name, args, Duration::from_secs(600))?;
            Ok(match &r {
                Value::String(s) => s.clone(),
                other => serde_json::to_string_pretty(other).unwrap_or_default(),
            })
        }
    }
}

const INSTRUCTIONS: &str = "Pilote les terminaux de NovaTerm, le terminal de l'utilisateur. \
Utilisez open_terminal pour un travail long ou parallèle (tests, serveur, sous-agent) : \
l'utilisateur le voit dans un onglet. L'utilisateur peut exiger une confirmation pour chaque action ; \
une action refusée ne doit pas être retentée sans lui demander.";

fn handle(msg: &Value) -> Option<Value> {
    let id = msg.get("id")?.clone(); // notification : pas de réponse
    let method = msg["method"].as_str().unwrap_or("");
    let result = match method {
        "initialize" => json!({
            "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "novaterm", "version": env!("CARGO_PKG_VERSION") },
            "instructions": INSTRUCTIONS,
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or("");
            let args = msg["params"].get("arguments").cloned().unwrap_or(json!({}));
            let (text, is_error) = match run_tool(name, &args) {
                Ok(t) => (t, false),
                Err(e) => (e, true),
            };
            json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
        }
        _ => return Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("Méthode inconnue : {method}") } })),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

/// Boucle principale de `novaterm --mcp`. Renvoie le code de sortie.
pub fn serve_stdio() -> i32 {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => handle(&msg),
            Err(_) => Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "JSON invalide" } })),
        };
        if let Some(r) = reply {
            if writeln!(out, "{r}").and_then(|_| out.flush()).is_err() {
                break;
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol() {
        let init = handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-03-26" } })).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], "novaterm");
        assert!(handle(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).is_none());
        let list = handle(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })).unwrap();
        let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"run_command") && names.contains(&"open_terminal"));
        assert_eq!(handle(&json!({ "jsonrpc": "2.0", "id": 3, "method": "nope" })).unwrap()["error"]["code"], -32601);
        let long = "é".repeat(MAX_OUTPUT);
        assert!(clip(&long).starts_with("[…"));
    }
}
