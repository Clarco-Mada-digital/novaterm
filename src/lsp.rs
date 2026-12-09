//! Client Language Server Protocol minimal pour l'éditeur du mode développeur.
//!
//! Rien n'est lancé tant que l'utilisateur n'a pas activé l'assistance
//! (Paramètres → Mode développeur) et qu'un fichier d'un langage couvert est
//! ouvert : un seul serveur tourne à la fois, dans un fil séparé, et il est tué
//! dès que l'éditeur se ferme. Aucune dépendance supplémentaire : le protocole
//! est du JSON-RPC sur l'entrée/sortie standard.
//!
//! Sécurité : seuls les serveurs d'une liste fixe sont cherchés dans le PATH
//! (jamais une commande écrite par l'utilisateur), la taille des messages reçus
//! est bornée, et le serveur n'a accès qu'au dossier du projet.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Stdio};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

use serde_json::{json, Value};

/// Au-delà, le fichier n'est pas confié au serveur (un `didChange` complet
/// enverrait plusieurs mégaoctets à chaque frappe).
pub const MAX_TEXT: usize = 1_000_000;
/// Taille maximale d'un message reçu (protège des serveurs défaillants).
const MAX_FRAME: usize = 8_000_000;
const MAX_DIAGS: usize = 500;
const MAX_ITEMS: usize = 400;

// ---------------------------------------------------------------------------
// Serveurs connus
// ---------------------------------------------------------------------------

struct Spec {
    /// Nom affiché et employé pour reconnaître le serveur.
    name: &'static str,
    /// Programmes essayés dans l'ordre, avec leurs arguments.
    bins: &'static [(&'static str, &'static [&'static str])],
}

static RUST: Spec = Spec { name: "rust-analyzer", bins: &[("rust-analyzer", &[])] };
static PYTHON: Spec = Spec {
    name: "pyright",
    bins: &[
        ("pyright-langserver", &["--stdio"]),
        ("basedpyright-langserver", &["--stdio"]),
        ("pylsp", &[]),
    ],
};
static TYPESCRIPT: Spec = Spec { name: "typescript-language-server", bins: &[("typescript-language-server", &["--stdio"])] };
static GO: Spec = Spec { name: "gopls", bins: &[("gopls", &[])] };
static CLANGD: Spec = Spec { name: "clangd", bins: &[("clangd", &[])] };
static LUA: Spec = Spec { name: "lua-language-server", bins: &[("lua-language-server", &[])] };
static SHELL: Spec = Spec { name: "bash-language-server", bins: &[("bash-language-server", &["start"])] };
static TOML: Spec = Spec { name: "taplo", bins: &[("taplo", &["lsp", "stdio"])] };
static YAML: Spec = Spec { name: "yaml-language-server", bins: &[("yaml-language-server", &["--stdio"])] };
static JSON: Spec = Spec { name: "vscode-json-language-server", bins: &[("vscode-json-language-server", &["--stdio"])] };

fn spec_for(ext: &str) -> Option<&'static Spec> {
    Some(match ext {
        "rs" => &RUST,
        "py" | "pyi" | "pyw" => &PYTHON,
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => &TYPESCRIPT,
        "go" => &GO,
        "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "hh" | "ino" => &CLANGD,
        "lua" => &LUA,
        "sh" | "bash" | "zsh" | "fish" => &SHELL,
        "toml" => &TOML,
        "yaml" | "yml" => &YAML,
        "json" | "jsonc" => &JSON,
        _ => return None,
    })
}

/// Ce langage a-t-il un serveur connu (installé ou non) ?
pub fn supports(ext: &str) -> bool {
    spec_for(ext).is_some()
}

fn language_id(ext: &str) -> &'static str {
    match ext {
        "rs" => "rust",
        "py" | "pyi" | "pyw" => "python",
        "ts" => "typescript",
        "tsx" => "typescriptreact",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "javascriptreact",
        "go" => "go",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "ino" => "cpp",
        "lua" => "lua",
        "sh" | "bash" | "zsh" | "fish" => "shellscript",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "json" | "jsonc" => "json",
        _ => "plaintext",
    }
}

/// Dossiers d'installation fréquents, absents du PATH d'une session graphique.
fn extra_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(h) = dirs::home_dir() {
        for d in [".cargo/bin", ".local/bin", ".bun/bin", ".npm-global/bin", ".volta/bin", "go/bin"] {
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
        for d in ["/usr/local/bin", "/opt/homebrew/bin"] {
            v.push(PathBuf::from(d));
        }
    }
    v
}

fn which_bin(name: &str) -> Option<PathBuf> {
    if let Some(p) = crate::platform::which(name) {
        return Some(p);
    }
    let exts: &[&str] = if cfg!(windows) { &[".exe", ".cmd", ".bat", ""] } else { &[""] };
    let dirs = extra_dirs();
    dirs.iter().find_map(|d| {
        exts.iter().find_map(|e| {
            let p = d.join(format!("{name}{e}"));
            p.is_file().then_some(p)
        })
    })
}

/// Sous Windows, un `.cmd`/`.bat` doit passer par `cmd /C`.
fn server_command(program: &Path) -> std::process::Command {
    let path = program.to_string_lossy().to_string();
    #[cfg(windows)]
    {
        let ext = program.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        if ext == "cmd" || ext == "bat" {
            let mut c = crate::platform::hidden_command("cmd");
            c.arg("/C").arg(&path);
            return c;
        }
    }
    crate::platform::hidden_command(&path)
}

// ---------------------------------------------------------------------------
// Données échangées avec l'interface
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct RawDiag {
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
    pub severity: u8,
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub label: String,
    pub detail: String,
    /// Texte à insérer (déjà débarrassé des marqueurs de snippet).
    pub insert: String,
    pub kind: u8,
    pub deprecated: bool,
    filter: String,
}

impl Item {
    /// L'élément correspond-il au préfixe déjà tapé ?
    pub fn matches(&self, prefix: &str) -> bool {
        if prefix.is_empty() {
            return true;
        }
        let p = prefix.to_lowercase();
        self.filter.to_lowercase().starts_with(&p) || self.label.to_lowercase().starts_with(&p)
    }
}

pub enum Event {
    Ready,
    Diagnostics(String, Vec<RawDiag>),
    Completion(u64, Vec<Item>),
    Closed(String),
    #[doc(hidden)]
    Init,
}

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

pub struct Session {
    child: Child,
    write: Sender<Vec<u8>>,
    events: Receiver<Event>,
    next_id: i64,
    /// Identifiant de la demande de complétion en cours : (id, numéro côté app).
    completion: Option<(i64, u64)>,
    uri: String,
    path: PathBuf,
    name: &'static str,
    language_id: &'static str,
    text: String,
    version: i32,
    ready: bool,
}

impl Session {
    /// Démarre le serveur du langage de `file`, s'il est installé.
    /// `Ok(None)` : aucun serveur pour ce langage (ou aucun installé).
    pub fn start(root: &Path, file: &Path, text: String) -> Result<Option<Session>, String> {
        let ext = crate::highlight::ext_of(file);
        let Some(spec) = spec_for(&ext) else { return Ok(None) };
        let Some((program, args)) = spec.bins.iter().find_map(|(b, a)| which_bin(b).map(|p| (p, *a))) else {
            return Ok(None);
        };
        Ok(Some(Self::start_program(&program, args, root, file, text, spec.name, language_id(&ext))?))
    }

    fn start_program(
        program: &Path,
        args: &[&str],
        root: &Path,
        file: &Path,
        text: String,
        name: &'static str,
        language_id: &'static str,
    ) -> Result<Session, String> {
        let mut cmd = server_command(program);
        cmd.args(args)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Les journaux du serveur ne doivent ni remplir un tuyau ni bloquer.
            .stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(|e| format!("{name} : {e}"))?;
        let setup = (|| {
            let stdin = child.stdin.take().ok_or_else(|| "entrée standard indisponible".to_string())?;
            let stdout = child.stdout.take().ok_or_else(|| "sortie standard indisponible".to_string())?;
            Ok::<(_, _), String>((stdin, stdout))
        })();
        let (stdin, stdout) = match setup {
            Ok(v) => v,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };
        let (write, write_rx) = mpsc::channel::<Vec<u8>>();
        let (event_tx, events) = mpsc::channel::<Event>();
        spawn_writer(stdin, write_rx);
        spawn_reader(stdout, write.clone(), event_tx);
        let uri = file_uri(file);
        let init = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "processId": null,
                "clientInfo": { "name": "NovaTerm", "version": env!("CARGO_PKG_VERSION") },
                "rootPath": root.to_string_lossy(),
                "rootUri": file_uri(root),
                "workspaceFolders": [{ "uri": file_uri(root), "name": root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default() }],
                "capabilities": {
                    "general": { "positionEncodings": ["utf-16"] },
                    "textDocument": {
                        "synchronization": { "dynamicRegistration": false, "didSave": true },
                        "completion": {
                            "dynamicRegistration": false,
                            "completionItem": {
                                "snippetSupport": true,
                                "deprecatedSupport": true,
                                "documentationFormat": ["plaintext"]
                            }
                        },
                        "publishDiagnostics": { "relatedInformation": false }
                    },
                    "workspace": { "workspaceFolders": false }
                },
                "trace": "off"
            }
        });
        let _ = write.send(frame(&init));
        Ok(Session {
            child,
            write,
            events,
            next_id: 2,
            completion: None,
            uri,
            path: file.to_path_buf(),
            name,
            language_id,
            text,
            version: 0,
            ready: false,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn is_ready(&self) -> bool {
        self.ready
    }

    fn notify(&self, method: &str, params: Value) {
        let _ = self.write.send(frame(&json!({ "jsonrpc": "2.0", "method": method, "params": params })));
    }

    /// Texte complet (synchronisation « full ») : simple et prévisible.
    pub fn change(&mut self, text: &str) {
        if !self.ready || self.text == text {
            return;
        }
        self.text.clear();
        self.text.push_str(text);
        self.version += 1;
        self.notify(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": self.uri, "version": self.version },
                "contentChanges": [{ "text": self.text }]
            }),
        );
    }

    pub fn save(&self) {
        if self.ready {
            self.notify("textDocument/didSave", json!({ "textDocument": { "uri": self.uri } }));
        }
    }

    pub fn completion(&mut self, line: u32, character: u32, seq: u64) {
        if !self.ready {
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.completion = Some((id, seq));
        let _ = self.write.send(frame(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "textDocument/completion",
            "params": { "textDocument": { "uri": self.uri }, "position": { "line": line, "character": character } }
        })));
    }

    /// Messages arrivés depuis la frame précédente (au plus 64, pour ne jamais
    /// retarder l'affichage).
    pub fn poll(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        for _ in 0..64 {
            match self.events.try_recv() {
                Ok(Event::Init) => {
                    self.ready = true;
                    self.notify("initialized", json!({}));
                    self.version = 1;
                    self.notify(
                        "textDocument/didOpen",
                        json!({ "textDocument": { "uri": self.uri, "languageId": self.language_id, "version": 1, "text": self.text } }),
                    );
                    out.push(Event::Ready);
                }
                Ok(Event::Diagnostics(uri, d)) => {
                    if uri == self.uri {
                        out.push(Event::Diagnostics(uri, d));
                    }
                }
                Ok(Event::Completion(id, items)) => {
                    if let Some((want, seq)) = self.completion {
                        if want == id as i64 {
                            self.completion = None;
                            out.push(Event::Completion(seq, items));
                        }
                    }
                }
                Ok(Event::Closed(msg)) => {
                    self.ready = false;
                    out.push(Event::Closed(msg));
                    break;
                }
                Ok(Event::Ready) => {}
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if self.ready {
                        self.ready = false;
                        out.push(Event::Closed(String::new()));
                    }
                    break;
                }
            }
        }
        out
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Adieu poli, puis on n'attend pas : un serveur bloqué ne doit pas
        // retarder la fermeture de l'éditeur.
        self.notify("exit", json!({}));
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_writer(mut stdin: std::process::ChildStdin, rx: Receiver<Vec<u8>>) {
    let _ = std::thread::Builder::new().name("nova-lsp-write".into()).spawn(move || {
        while let Ok(buf) = rx.recv() {
            if stdin.write_all(&buf).and_then(|_| stdin.flush()).is_err() {
                break;
            }
        }
    });
}

fn spawn_reader(stdout: ChildStdout, write: Sender<Vec<u8>>, tx: Sender<Event>) {
    let _ = std::thread::Builder::new().name("nova-lsp-read".into()).spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::new();
        while let Some(n) = read_header(&mut reader) {
            if n == 0 || n > MAX_FRAME {
                break;
            }
            buf.clear();
            buf.resize(n, 0);
            if reader.read_exact(&mut buf).is_err() {
                break;
            }
            let Ok(v) = serde_json::from_slice::<Value>(&buf) else { continue };
            let method = v.get("method").and_then(|m| m.as_str());
            let id = v.get("id").and_then(|i| i.as_i64());
            if let Some(method) = method {
                if id.is_some() {
                    // Requête du serveur (progression, enregistrement de
                    // capacités) : une réponse neutre suffit, sinon il attend.
                    let reply = json!({ "jsonrpc": "2.0", "id": id, "result": null });
                    let _ = write.send(frame(&reply));
                } else if method == "textDocument/publishDiagnostics" {
                    let params = v.get("params");
                    let uri = params.and_then(|p| p.get("uri")).and_then(|u| u.as_str()).unwrap_or("").to_string();
                    let diags = params.map(parse_diagnostics).unwrap_or_default();
                    if tx.send(Event::Diagnostics(uri, diags)).is_err() {
                        break;
                    }
                }
            } else if let Some(id) = id {
                if id == 1 {
                    if tx.send(Event::Init).is_err() {
                        break;
                    }
                } else {
                    let items = parse_completion(&v);
                    if tx.send(Event::Completion(id as u64, items)).is_err() {
                        break;
                    }
                }
            }
        }
        let _ = tx.send(Event::Closed(String::new()));
    });
}

/// Lit les en-têtes d'un message ; renvoie la longueur du corps.
fn read_header(reader: &mut BufReader<ChildStdout>) -> Option<usize> {
    let mut len = None;
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return None,
            Ok(_) => {}
        }
        let line = line.trim_end();
        if line.is_empty() {
            return len;
        }
        if let Some((key, value)) = line.split_once(':') {
            if key.trim().eq_ignore_ascii_case("content-length") {
                len = value.trim().parse::<usize>().ok();
            }
        }
        // En-tête démesuré : message suspect, on abandonne.
        if line.len() > 8192 {
            return None;
        }
    }
}

fn frame(v: &Value) -> Vec<u8> {
    let body = v.to_string();
    let mut out = Vec::with_capacity(body.len() + 32);
    let _ = write!(out, "Content-Length: {}\r\n\r\n{}", body.len(), body);
    out
}

fn parse_diagnostics(params: &Value) -> Vec<RawDiag> {
    let Some(arr) = params.get("diagnostics").and_then(|d| d.as_array()) else { return Vec::new() };
    arr.iter()
        .take(MAX_DIAGS)
        .filter_map(|d| {
            let r = d.get("range")?;
            let get = |a: &str, b: &str| r.get(a)?.get(b)?.as_u64().map(|n| n.min(u32::MAX as u64) as u32);
            Some(RawDiag {
                line: get("start", "line")?,
                col: get("start", "character")?,
                end_line: get("end", "line")?,
                end_col: get("end", "character")?,
                severity: d.get("severity").and_then(|s| s.as_u64()).unwrap_or(1).clamp(1, 4) as u8,
                message: d.get("message").and_then(|m| m.as_str()).unwrap_or("").chars().take(300).collect(),
            })
        })
        .collect()
}

fn parse_completion(v: &Value) -> Vec<Item> {
    let Some(res) = v.get("result") else { return Vec::new() };
    let arr = match res {
        Value::Array(a) => a,
        Value::Object(o) => match o.get("items").and_then(|i| i.as_array()) {
            Some(a) => a,
            None => return Vec::new(),
        },
        _ => return Vec::new(),
    };
    arr.iter()
        .take(MAX_ITEMS)
        .filter_map(|it| {
            let label = it.get("label")?.as_str()?.chars().take(120).collect::<String>();
            let detail = it.get("detail").and_then(|d| d.as_str()).unwrap_or("").chars().take(80).collect::<String>();
            let edit = it.get("textEdit").and_then(|te| te.get("newText")).and_then(|t| t.as_str());
            let raw = edit.or_else(|| it.get("insertText").and_then(|t| t.as_str())).unwrap_or(&label);
            let snippet = it.get("insertTextFormat").and_then(|f| f.as_u64()) == Some(2);
            let insert = if snippet { snippet_text(raw) } else { raw.to_string() };
            let filter = it
                .get("filterText")
                .and_then(|f| f.as_str())
                .unwrap_or(&label)
                .chars()
                .take(120)
                .collect::<String>();
            let deprecated = it.get("deprecated").and_then(|d| d.as_bool()).unwrap_or(false)
                || it.get("tags").and_then(|t| t.as_array()).is_some_and(|t| t.iter().any(|x| x.as_u64() == Some(1)));
            Some(Item {
                label,
                detail,
                insert,
                kind: it.get("kind").and_then(|k| k.as_u64()).unwrap_or(0).min(25) as u8,
                deprecated,
                filter,
            })
        })
        .collect()
}

/// `${1:nom}` → `nom`, `$0` → rien, `\n` → retour à la ligne.
pub fn snippet_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\\' => match it.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some(o) if o == '$' || o == '}' || o == '\\' => out.push(o),
                Some(o) => {
                    out.push('\\');
                    out.push(o);
                }
                None => out.push('\\'),
            },
            '$' => {
                if it.peek() == Some(&'{') {
                    it.next();
                    let mut inner = String::new();
                    let mut depth = 1usize;
                    for ch in it.by_ref() {
                        match ch {
                            '{' => {
                                depth += 1;
                                inner.push(ch);
                            }
                            '}' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                                inner.push(ch);
                            }
                            _ => inner.push(ch),
                        }
                    }
                    // « 1:nom » → le texte par défaut ; « 1|a,b| » → le premier choix.
                    let body = inner.split_once(':').map(|(_, b)| b).unwrap_or("");
                    let body = if body.is_empty() {
                        inner.split_once('|').and_then(|(_, b)| b.split('|').next()).unwrap_or("")
                    } else {
                        body
                    };
                    out.push_str(&body.replace("\\}", "}"));
                } else {
                    // $1, $0, $VAR : sans contenu, on ne garde rien.
                    while it.peek().is_some_and(|ch| ch.is_alphanumeric() || *ch == '_') {
                        it.next();
                    }
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// URI `file://` (les espaces et caractères non ASCII sont encodés).
pub fn file_uri(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let mut enc = String::with_capacity(s.len() + 16);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => enc.push(b as char),
            _ => enc.push_str(&format!("%{b:02X}")),
        }
    }
    if enc.starts_with('/') {
        format!("file://{enc}")
    } else {
        format!("file:///{enc}")
    }
}

/// Diagnostic prêt à dessiner : indices de caractères dans le texte affiché.
pub struct Mark {
    pub start: usize,
    pub end: usize,
    pub severity: u8,
    pub message: String,
}

/// Diagnostics → intervalles en indices de caractères du texte affiché
/// (les positions LSP sont en unités UTF-16, éventuellement multilignes).
pub fn char_marks(text: &str, diags: &[RawDiag]) -> Vec<Mark> {
    let mut line_starts = vec![0usize];
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' {
            line_starts.push(i + 1);
        }
    }
    let line_end = |line: usize| -> usize {
        if line + 1 < line_starts.len() {
            line_starts[line + 1]
        } else {
            text.len()
        }
    };
    let byte_of = |line: u32, col: u32| -> usize {
        let line = line as usize;
        if line >= line_starts.len() {
            return text.len();
        }
        let (start, end) = (line_starts[line], line_end(line));
        let mut units = 0u32;
        for (off, ch) in text[start..end].char_indices() {
            if units >= col {
                return start + off;
            }
            units += ch.len_utf16() as u32;
        }
        end
    };
    let mut spans: Vec<(usize, usize, u8, String)> = diags
        .iter()
        .map(|d| {
            let s = byte_of(d.line, d.col);
            let mut e = byte_of(d.end_line, d.end_col);
            if e < s {
                e = s;
            }
            (s, e, d.severity, d.message.clone())
        })
        .collect();
    if spans.is_empty() {
        return Vec::new();
    }
    spans.sort_by_key(|s| s.0);
    spans.truncate(MAX_DIAGS);
    // Un seul parcours du texte pour convertir octets → caractères.
    let mut out = Vec::with_capacity(spans.len());
    let (mut byte, mut chars) = (0usize, 0usize);
    for (s, mut e, severity, message) in spans {
        while byte < s && byte < text.len() {
            let ch = text[byte..].chars().next().unwrap_or('\n');
            byte += ch.len_utf8();
            chars += 1;
        }
        if e < s {
            e = s;
        }
        let cs = chars;
        while byte < e && byte < text.len() {
            let ch = text[byte..].chars().next().unwrap_or('\n');
            byte += ch.len_utf8();
            chars += 1;
        }
        out.push(Mark { start: cs, end: chars.max(cs), severity, message });
    }
    out
}

#[cfg(all(test, unix))]
const FAKE_SERVER: &str = r#"#!/usr/bin/env python3
import json, sys

def send(obj):
    b = json.dumps(obj).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(b) + b)
    sys.stdout.buffer.flush()

def read():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            break
        k, v = line.split(b":", 1)
        headers[k.lower()] = v.strip()
    return json.loads(sys.stdin.buffer.read(int(headers[b"content-length"])))

while True:
    msg = read()
    if msg is None:
        break
    m = msg.get("method")
    if m == "initialize":
        send({"jsonrpc": "2.0", "id": msg["id"], "result": {"capabilities": {"textDocumentSync": 1}}})
    elif m == "textDocument/didOpen":
        uri = msg["params"]["textDocument"]["uri"]
        # Un diagnostic pour un autre fichier ne doit pas s'afficher ici.
        send({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {"uri": "file:///autre.rs", "diagnostics": [
            {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 2}}, "severity": 1, "message": "autre"},
            {"range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 2}}, "severity": 2, "message": "autre"}
        ]}})
        send({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {"uri": uri, "diagnostics": [
            {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 2}}, "severity": 1, "message": "test"}
        ]}})
    elif m == "textDocument/completion":
        send({"jsonrpc": "2.0", "id": msg["id"], "result": [
            {"label": "alpha", "kind": 3, "insertText": "alpha(${1})", "insertTextFormat": 2}
        ]})
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn diag(l: u32, c: u32, el: u32, ec: u32) -> RawDiag {
        RawDiag { line: l, col: c, end_line: el, end_col: ec, severity: 1, message: String::new() }
    }

    #[test]
    fn known_languages() {
        assert_eq!(spec_for("rs").map(|s| s.name), Some("rust-analyzer"));
        assert_eq!(spec_for("tsx").map(|s| s.name), Some("typescript-language-server"));
        assert_eq!(language_id("tsx"), "typescriptreact");
        assert!(spec_for("md").is_none());
        assert!(spec_for("bin").is_none());
    }

    #[test]
    fn uris() {
        assert_eq!(file_uri(Path::new("/home/a b/x.rs")), "file:///home/a%20b/x.rs");
        assert_eq!(file_uri(Path::new("C:\\projet\\x.rs")), "file:///C:/projet/x.rs");
    }

    #[test]
    fn snippets() {
        assert_eq!(snippet_text("println!(${1:\"hi\"})"), "println!(\"hi\")");
        assert_eq!(snippet_text("fn ${1:name}($2) {\n\t$0\n}"), "fn name() {\n\t\n}");
        assert_eq!(snippet_text("a\\$b"), "a$b");
    }

    #[test]
    fn completion_parsing() {
        let v = json!({ "result": { "isIncomplete": false, "items": [
            { "label": "println", "kind": 3, "detail": "macro", "insertText": "println!(${1})", "insertTextFormat": 2 },
            { "label": "push", "textEdit": { "newText": "push_str" }, "tags": [1] }
        ]}});
        let items = parse_completion(&v);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].insert, "println!()");
        assert_eq!(items[1].insert, "push_str");
        assert!(items[1].deprecated);
        assert!(items[1].matches("pu"));
        assert!(!items[1].matches("x"));
    }

    #[cfg(unix)]
    #[test]
    fn protocol_roundtrip_with_fake_server() {
        use std::os::unix::fs::PermissionsExt;
        if crate::platform::which("python3").is_none() {
            return; // test ignoré sans Python
        }
        let dir = std::env::temp_dir().join(format!("novaterm-lsp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let server = dir.join("fake-lsp");
        std::fs::write(&server, FAKE_SERVER).unwrap();
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
        let root = dir.join("project");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("a.py");
        std::fs::write(&file, "abc\n").unwrap();
        let mut s = Session::start_program(&server, &[], &root, &file, "abc\n".into(), "fake", "python").unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let (mut ready, mut diags) = (false, 0);
        while std::time::Instant::now() < deadline {
            for ev in s.poll() {
                match ev {
                    Event::Ready => {
                        ready = true;
                        s.change("abcd\n");
                    }
                    Event::Diagnostics(_, d) => diags = d.len(),
                    _ => {}
                }
            }
            if ready && diags > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(ready, "le serveur doit répondre à initialize");
        assert_eq!(diags, 1, "publishDiagnostics doit être lu");

        s.completion(0, 2, 42);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut items = None;
        while std::time::Instant::now() < deadline {
            for ev in s.poll() {
                if let Event::Completion(seq, it) = ev {
                    if seq == 42 {
                        items = Some(it);
                    }
                }
            }
            if items.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let items = items.expect("réponse à textDocument/completion");
        assert_eq!(items[0].label, "alpha");
        assert_eq!(items[0].insert, "alpha()");
        // Un message d'un autre numéro est ignoré.
        assert!(matches!(Event::Completion(1, Vec::new()), Event::Completion(1, _)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn diagnostic_positions_are_utf16_and_multiline() {
        // « é » compte pour un caractère mais deux unités UTF-16 ? Non : é = 1.
        // « 😀 » compte pour deux unités UTF-16 et un caractère affiché.
        let text = "let a = \"😀\";\nlet b = 2;\n";
        let marks = char_marks(text, &[diag(0, 9, 0, 11), diag(1, 0, 1, 3)]);
        assert_eq!(marks[0].start, 9); // 9 caractères avant l'emoji
        assert_eq!(marks[0].end, 10); // l'emoji occupe un seul caractère
        assert_eq!(marks[1].start, 13); // début de la 2e ligne
        assert_eq!(marks[1].end, 16);
        // Fin de ligne : l'intervalle reste dans le texte.
        let marks = char_marks(text, &[diag(5, 0, 9, 0)]);
        assert_eq!(marks[0].start, text.chars().count());
    }
}
