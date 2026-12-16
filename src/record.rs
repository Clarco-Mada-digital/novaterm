//! Enregistrement d'un terminal au format asciinema v2 (`.cast`).
//!
//! Seule la **sortie** du terminal est enregistrée (ce qui s'affiche), jamais les
//! touches : un mot de passe tapé sans écho n'y figure pas. Les séquences privées
//! de NovaTerm (dossier courant, commandes lancées) en sont exclues.
//!
//! Lecture : `asciinema play fichier.cast` ; GIF : `agg fichier.cast sortie.gif`.

use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub struct Recorder {
    out: BufWriter<std::fs::File>,
    pub path: PathBuf,
    pub started: Instant,
    /// Fin de séquence UTF-8 incomplète, gardée pour le morceau suivant.
    pending: Vec<u8>,
    pub bytes: u64,
    max_bytes: u64,
    pub full: bool,
}

/// Nom de fichier horodaté (heure locale si connue, sinon UTC).
pub fn file_name() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    format!("novaterm-{secs}.cast")
}

/// Dossier par défaut : Vidéos/NovaTerm, sinon le dossier personnel.
pub fn default_dir() -> Option<PathBuf> {
    Some(dirs::video_dir().or_else(dirs::home_dir)?.join("NovaTerm"))
}

impl Recorder {
    pub fn start(dir: &Path, cols: usize, rows: usize, title: &str, idle_limit: f32, max_mb: u32) -> std::io::Result<Recorder> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(file_name());
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
        let mut out = BufWriter::new(file);
        let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let mut header = serde_json::json!({
            "version": 2,
            "width": cols,
            "height": rows,
            "timestamp": ts,
            "title": title,
            "env": { "TERM": "xterm-256color" },
        });
        if idle_limit > 0.0 {
            header["idle_time_limit"] = serde_json::json!(idle_limit);
        }
        writeln!(out, "{header}")?;
        Ok(Recorder { out, path, started: Instant::now(), pending: Vec::new(), bytes: 0, max_bytes: u64::from(max_mb.max(1)) * 1024 * 1024, full: false })
    }

    fn event(&mut self, kind: &str, data: &str) {
        if self.full {
            return;
        }
        let t = self.started.elapsed().as_secs_f64();
        let line = format!("[{t:.6}, {}, {}]\n", serde_json::Value::from(kind), serde_json::Value::from(data));
        self.bytes += line.len() as u64;
        if self.bytes > self.max_bytes {
            // Taille maximale atteinte : on s'arrête proprement (fichier valide).
            self.full = true;
            return;
        }
        let _ = self.out.write_all(line.as_bytes());
    }

    /// Sortie du terminal (octets bruts, découpés n'importe où).
    pub fn output(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        let valid = match std::str::from_utf8(&self.pending) {
            Ok(_) => self.pending.len(),
            // Séquence coupée en fin de morceau : elle attend la suite.
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            // Octets invalides : remplacés, rien n'est perdu ni bloqué.
            Err(_) => self.pending.len(),
        };
        if valid == 0 {
            return;
        }
        let chunk: Vec<u8> = self.pending.drain(..valid).collect();
        let text = String::from_utf8_lossy(&chunk).into_owned();
        self.event("o", &text);
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.event("r", &format!("{cols}x{rows}"));
    }

    pub fn finish(mut self) -> PathBuf {
        let _ = self.out.flush();
        self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cast_v2() {
        let dir = std::env::temp_dir().join(format!("novaterm-rec-{}", std::process::id()));
        let mut r = Recorder::start(&dir, 80, 24, "essai", 2.0, 10).unwrap();
        r.output("bonjour \"é".as_bytes()[..9].as_ref()); // « é » coupé en deux
        r.output(&"bonjour \"é\r\n".as_bytes()[9..]);
        r.resize(100, 30);
        let path = r.finish();
        let text = std::fs::read_to_string(&path).unwrap();
        let mut lines = text.lines();
        let h: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!((h["version"].as_u64(), h["width"].as_u64(), h["idle_time_limit"].as_f64()), (Some(2), Some(80), Some(2.0)));
        let evs: Vec<serde_json::Value> = lines.map(|l| serde_json::from_str(l).unwrap()).collect();
        let out: String = evs.iter().filter(|e| e[1] == "o").map(|e| e[2].as_str().unwrap()).collect();
        assert_eq!(out, "bonjour \"é\r\n");
        assert_eq!(evs.last().unwrap()[2], "100x30");
        let _ = std::fs::remove_dir_all(dir);
    }
}
