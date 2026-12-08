//! Fichier ouvert dans l'éditeur du mode développeur : lecture, écriture,
//! détection des modifications faites ailleurs (un agent d'IA qui modifie le
//! fichier pendant qu'on le regarde, par exemple).

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::i18n::t;

/// Au-delà, le fichier n'est pas ouvert dans l'éditeur intégré.
pub const MAX_SIZE: u64 = 3 * 1024 * 1024;

pub struct OpenFile {
    pub path: PathBuf,
    /// Texte édité (fins de ligne en « \n »).
    pub text: String,
    /// Contenu tel qu'enregistré sur le disque (pour savoir s'il est modifié).
    saved: String,
    pub ext: String,
    /// Le fichier utilisait « \r\n » : restitué à l'enregistrement.
    crlf: bool,
    /// Indentation par tabulations (sinon espaces).
    pub use_tabs: bool,
    pub indent_width: usize,
    mtime: Option<SystemTime>,
    pub checked_at: f64,
    /// Lecture seule : encodage non UTF-8 (l'enregistrer le corromprait).
    pub readonly: bool,
    /// Modifié sur le disque alors que l'éditeur a des changements non enregistrés.
    pub disk_changed: bool,
}

fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Indentation majoritaire du texte : (tabulations ?, largeur).
fn detect_indent(text: &str) -> (bool, usize) {
    let (mut tabs, mut spaces) = (0, 0);
    let mut widths = [0usize; 9];
    for line in text.lines().take(2000) {
        if line.starts_with('\t') {
            tabs += 1;
        } else if line.starts_with(' ') {
            spaces += 1;
            let n = line.len() - line.trim_start_matches(' ').len();
            if n == 2 || n == 4 || n == 8 {
                widths[n] += 1;
            }
        }
    }
    let width = if widths[2] > widths[4] { 2 } else { 4 };
    (tabs > spaces, width)
}

/// Écrit dans `.nom.novaterm-tmp` (créé neuf : jamais un fichier ou un lien
/// déjà présent) puis renomme par-dessus la cible, en gardant ses droits.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.novaterm-tmp"));
    let perms = std::fs::metadata(path).ok().map(|m| m.permissions());
    let res = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        if let Some(p) = perms {
            std::fs::set_permissions(&tmp, p)?;
        }
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

impl OpenFile {
    pub fn open(path: &Path) -> Result<Self, String> {
        let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
        if meta.len() > MAX_SIZE {
            return Err(crate::i18n::tf("Fichier trop gros pour l'éditeur intégré ({} Mo)", &[&(meta.len() / 1024 / 1024)]));
        }
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        if bytes.iter().take(8000).any(|b| *b == 0) {
            return Err(t("Fichier binaire : ouvrez-le avec une autre application").to_string());
        }
        let (raw, readonly) = match String::from_utf8(bytes) {
            Ok(s) => (s, false),
            Err(e) => (String::from_utf8_lossy(e.as_bytes()).to_string(), true),
        };
        let crlf = raw.contains("\r\n");
        let text = if crlf { raw.replace("\r\n", "\n") } else { raw };
        let (use_tabs, indent_width) = detect_indent(&text);
        let readonly = readonly || meta.permissions().readonly();
        Ok(OpenFile {
            path: path.to_path_buf(),
            saved: text.clone(),
            text,
            ext: crate::highlight::ext_of(path),
            crlf,
            use_tabs,
            indent_width,
            mtime: Some(meta.modified().ok()).flatten(),
            checked_at: 0.0,
            readonly,
            disk_changed: false,
        })
    }

    pub fn dirty(&self) -> bool {
        self.text != self.saved
    }

    pub fn save(&mut self) -> Result<(), String> {
        if self.readonly {
            return Err(t("Fichier en lecture seule").to_string());
        }
        let out = if self.crlf { self.text.replace('\n', "\r\n") } else { self.text.clone() };
        // Écriture dans un fichier voisin puis renommage : un plantage en plein
        // enregistrement ne laisse jamais un fichier à moitié écrit. Pas pour un lien
        // symbolique (le renommage le remplacerait par un fichier ordinaire).
        let is_link = std::fs::symlink_metadata(&self.path).is_ok_and(|m| m.file_type().is_symlink());
        let atomic = !is_link && write_atomic(&self.path, out.as_bytes()).is_ok();
        if !atomic {
            std::fs::write(&self.path, out.as_bytes()).map_err(|e| e.to_string())?;
        }
        self.saved = self.text.clone();
        self.mtime = mtime(&self.path);
        self.disk_changed = false;
        Ok(())
    }

    /// Vérifie si le fichier a changé sur le disque. Recharge s'il n'y a pas de
    /// modifications en cours ; sinon le signale. Renvoie true si rechargé.
    pub fn check_disk(&mut self, time: f64, auto_reload: bool) -> bool {
        if time - self.checked_at < 1.0 {
            return false;
        }
        self.checked_at = time;
        let now = mtime(&self.path);
        if now.is_none() || now == self.mtime {
            return false;
        }
        if self.dirty() || !auto_reload {
            self.disk_changed = true;
            self.mtime = now;
            return false;
        }
        self.reload().is_ok()
    }

    pub fn reload(&mut self) -> Result<(), String> {
        let fresh = OpenFile::open(&self.path)?;
        let checked = self.checked_at;
        *self = fresh;
        self.checked_at = checked;
        Ok(())
    }

    /// Nettoyage avant enregistrement (options de l'éditeur).
    pub fn tidy(&mut self, trim_trailing: bool, final_newline: bool) {
        if trim_trailing {
            let ends_nl = self.text.ends_with('\n');
            let mut t: String = self.text.lines().map(|l| l.trim_end_matches([' ', '\t'])).collect::<Vec<_>>().join("\n");
            if ends_nl {
                t.push('\n');
            }
            if t != self.text {
                self.text = t;
            }
        }
        if final_newline && !self.text.is_empty() && !self.text.ends_with('\n') {
            self.text.push('\n');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_edit_save_reload() {
        let dir = std::env::temp_dir().join(format!("novaterm-editor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.rs");
        std::fs::write(&p, "fn a() {\r\n  x();\r\n}\r\n").unwrap();
        let mut f = OpenFile::open(&p).unwrap();
        assert_eq!(f.text, "fn a() {\n  x();\n}\n");
        assert_eq!((f.use_tabs, f.indent_width, f.ext.as_str()), (false, 2, "rs"));
        assert!(!f.dirty());
        f.text.push_str("// fin\n");
        assert!(f.dirty());
        f.save().unwrap();
        assert!(!f.dirty());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "fn a() {\r\n  x();\r\n}\r\n// fin\r\n");
        // Modification extérieure sans changement local : rechargée.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&p, "nouveau\n").unwrap();
        f.mtime = None.or(Some(SystemTime::UNIX_EPOCH));
        assert!(f.check_disk(10.0, true));
        assert_eq!(f.text, "nouveau\n");
        // Avec un changement local : signalée, pas écrasée.
        f.text.push('!');
        std::fs::write(&p, "autre\n").unwrap();
        f.mtime = Some(SystemTime::UNIX_EPOCH);
        assert!(!f.check_disk(20.0, true));
        assert!(f.disk_changed);
        assert_eq!(f.text, "nouveau\n!");
        let mut g = OpenFile::open(&p).unwrap();
        g.text = "a  \nb\t\nc".into();
        g.tidy(true, true);
        assert_eq!(g.text, "a\nb\nc\n");
        std::fs::write(dir.join("b.bin"), [0u8, 1, 2]).unwrap();
        assert!(OpenFile::open(&dir.join("b.bin")).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
