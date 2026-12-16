//! Journal local des erreurs et rapport de bug.
//!
//! - Les erreurs (shell introuvable, session illisible…) sont gardées en mémoire
//!   (les 200 dernières) et, si le réglage est actif, ajoutées à un fichier local
//!   (`novaterm.log`, 512 Ko au plus, puis `novaterm.log.old`).
//! - Un plantage écrit `last-crash.txt` (message, emplacement, pile d'appels) ; au
//!   démarrage suivant, NovaTerm propose de copier le rapport.
//! - Le rapport de bug est un texte à relire : rien n'est jamais envoyé
//!   automatiquement. Le dossier personnel y devient « ~ » et l'utilisateur « <user> ».

use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

static LINES: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static TO_FILE: AtomicBool = AtomicBool::new(true);
const KEEP: usize = 200;
const MAX_FILE: u64 = 512 * 1024;

/// Dossier du journal (données d'état de l'application).
pub fn dir() -> Option<PathBuf> {
    Some(dirs::state_dir().or_else(dirs::data_local_dir)?.join("novaterm"))
}

pub fn log_path() -> Option<PathBuf> {
    Some(dir()?.join("novaterm.log"))
}

fn crash_path() -> Option<PathBuf> {
    Some(dir()?.join("last-crash.txt"))
}

/// Réglage « tenir un journal local ».
pub fn set_enabled(on: bool) {
    TO_FILE.store(on, Ordering::Relaxed);
}

/// Heure locale approximative (UTC, sans dépendance) : « 2026-12-16 14:03:07Z ».
fn stamp() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    // Jours depuis 1970 → date civile (algorithme de Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Remplace le dossier personnel par « ~ » et le nom d'utilisateur par « <user> ».
pub fn mask(text: &str) -> String {
    let mut s = text.to_string();
    if let Some(home) = dirs::home_dir() {
        let h = home.display().to_string();
        if h.len() > 1 {
            s = s.replace(&h, "~");
        }
    }
    for var in ["USER", "USERNAME"] {
        if let Ok(u) = std::env::var(var) {
            if u.len() >= 3 {
                s = s.replace(&u, "<user>");
            }
        }
    }
    s
}

/// Note une erreur : sortie d'erreur, mémoire, et fichier si le réglage le permet.
pub fn warn(msg: impl AsRef<str>) {
    let msg = msg.as_ref();
    eprintln!("NovaTerm: {msg}");
    let line = format!("{} {msg}", stamp());
    if let Ok(mut l) = LINES.lock() {
        l.push_back(line.clone());
        while l.len() > KEEP {
            l.pop_front();
        }
    }
    if TO_FILE.load(Ordering::Relaxed) {
        append(&line);
    }
}

fn append(line: &str) {
    let Some(path) = log_path() else { return };
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_FILE) {
        let _ = std::fs::rename(&path, path.with_extension("log.old"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{line}");
    }
}

/// Dernières lignes du journal (de cette session).
pub fn recent(n: usize) -> Vec<String> {
    LINES.lock().map(|l| l.iter().rev().take(n).rev().cloned().collect()).unwrap_or_default()
}

/// Plantage : écrit le rapport (si le journal est actif), puis laisse faire le
/// comportement habituel (message sur la sortie d'erreur).
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if TO_FILE.load(Ordering::Relaxed) {
            let msg = info.payload().downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| info.payload().downcast_ref::<String>().cloned()).unwrap_or_else(|| "?".into());
            let place = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
            let bt = std::backtrace::Backtrace::force_capture();
            let text = format!("{}\nNovaTerm {} — {} {}\nPlantage : {msg}\nÀ : {place}\n\n{bt}\n", stamp(), env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH);
            if let Some(p) = crash_path() {
                if let Some(d) = p.parent() {
                    let _ = std::fs::create_dir_all(d);
                }
                let _ = std::fs::write(p, mask(&text));
            }
            append(&format!("{} PLANTAGE : {msg} ({place})", stamp()));
        }
        previous(info);
    }));
}

/// Rapport du dernier plantage, s'il n'a pas encore été montré (il est alors mis de côté).
pub fn take_crash() -> Option<String> {
    let p = crash_path()?;
    let text = std::fs::read_to_string(&p).ok()?;
    let _ = std::fs::rename(&p, p.with_extension("seen.txt"));
    Some(text)
}

/// Nom et version du système (best effort).
fn os_name() -> String {
    #[cfg(target_os = "linux")]
    {
        let pretty = std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|s| s.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim_matches('"').to_string())));
        let session = [std::env::var("XDG_CURRENT_DESKTOP").ok(), std::env::var("XDG_SESSION_TYPE").ok()].into_iter().flatten().collect::<Vec<_>>().join(", ");
        return format!("{} ({session})", pretty.unwrap_or_else(|| "Linux".into()));
    }
    #[cfg(target_os = "macos")]
    {
        let v = std::process::Command::new("sw_vers").arg("-productVersion").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        return format!("macOS {v}");
    }
    #[allow(unreachable_code)]
    std::env::consts::OS.to_string()
}

/// Rapport de bug à relire et coller dans une issue. `context` : lignes fournies
/// par l'application (réglages utiles, sans secrets).
pub fn report(context: &[(String, String)], crash: Option<&str>) -> String {
    let mut s = String::new();
    s.push_str("### Environnement\n\n");
    s.push_str(&format!("- NovaTerm : {}\n- Système : {} ({})\n", env!("CARGO_PKG_VERSION"), os_name(), std::env::consts::ARCH));
    for (k, v) in context {
        s.push_str(&format!("- {k} : {v}\n"));
    }
    s.push_str("\n### Ce qui s'est passé\n\n<!-- Décrivez ce que vous faisiez et ce qui était attendu. -->\n\n");
    let lines = recent(40);
    if !lines.is_empty() {
        s.push_str("### Journal (dernières erreurs)\n\n```\n");
        for l in lines {
            s.push_str(&l);
            s.push('\n');
        }
        s.push_str("```\n");
    }
    if let Some(c) = crash {
        // La pile d'appels peut être longue : le début suffit.
        let short: String = c.lines().take(60).collect::<Vec<_>>().join("\n");
        s.push_str(&format!("\n### Dernier plantage\n\n```\n{short}\n```\n"));
    }
    mask(&s)
}

/// Adresse d'une nouvelle issue GitHub préremplie (le texte reste à relire et envoyer).
pub fn issue_url(report: &str) -> String {
    fn enc(s: &str) -> String {
        s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
    }
    // Les adresses trop longues sont refusées : on coupe le corps proprement.
    let mut body = report.to_string();
    while enc(&body).len() > 6000 {
        let cut = body.char_indices().nth(body.chars().count() * 8 / 10).map(|(i, _)| i).unwrap_or(0);
        body.truncate(cut);
        body.push_str("\n…\n");
    }
    format!("https://github.com/Clarco-Mada-digital/novaterm/issues/new?title={}&body={}", enc("Problème : "), enc(&body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_masks_and_fits() {
        set_enabled(false);
        if let Some(home) = dirs::home_dir() {
            warn(format!("session illisible : {}/x.toml", home.display()));
        }
        let r = report(&[("Shell".into(), "zsh".into())], Some("Plantage : boom\nÀ : src/app.rs:1"));
        assert!(r.contains("NovaTerm : ") && r.contains("- Shell : zsh") && r.contains("boom"));
        if let Some(home) = dirs::home_dir() {
            assert!(!r.contains(&home.display().to_string()) || home.display().to_string().len() <= 1);
        }
        let long = "é".repeat(20_000);
        let url = issue_url(&long);
        assert!(url.len() < 6300 && url.starts_with("https://github.com/"));
        assert_eq!(stamp().len(), 20);
    }
}
