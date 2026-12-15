//! Fichier de projet `.novaterm.toml` : l'espace de travail d'un projet (onglets,
//! commandes, agents, tâches, variables d'environnement), à partager avec l'équipe.
//!
//! Il vient du dépôt, donc potentiellement de quelqu'un d'autre : rien n'est lancé
//! sans l'accord de l'utilisateur (confiance retenue tant que le fichier ne change pas).
//!
//! ```toml
//! name = "Mon app"
//! agents = ["claude"]
//!
//! [env]
//! RUST_LOG = "debug"
//!
//! [[tab]]
//! title = "Dev"
//! layout = "columns"          # ou "rows"
//! panes = ["npm run dev", { command = "npm test -- --watch", cwd = "web" }]
//!
//! [tasks]
//! lint = "npm run lint"
//! ```

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

pub const FILE_NAME: &str = ".novaterm.toml";

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectFile {
    pub name: Option<String>,
    pub env: BTreeMap<String, String>,
    #[serde(rename = "tab")]
    pub tabs: Vec<TabSpec>,
    pub agents: Vec<String>,
    pub tasks: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct TabSpec {
    pub title: Option<String>,
    /// "columns" (côte à côte, par défaut) ou "rows" (empilés).
    pub layout: Option<String>,
    pub panes: Vec<PaneSpec>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum PaneSpec {
    Command(String),
    Full {
        #[serde(default)]
        command: Option<String>,
        #[serde(default)]
        cwd: Option<String>,
    },
}

impl PaneSpec {
    pub fn command(&self) -> Option<&str> {
        match self {
            PaneSpec::Command(c) => Some(c.as_str()),
            PaneSpec::Full { command, .. } => command.as_deref(),
        }
        .map(str::trim)
        .filter(|c| !c.is_empty())
    }

    pub fn cwd(&self) -> Option<&str> {
        match self {
            PaneSpec::Full { cwd, .. } => cwd.as_deref(),
            _ => None,
        }
    }
}

/// Une commande : une seule ligne, sans caractère de contrôle.
fn one_line(c: &str) -> bool {
    c.len() <= 2000 && !c.chars().any(|ch| ch.is_control())
}

/// Sous-dossier du projet (pas d'absolu, pas de « .. »).
pub fn inside(root: &Path, rel: &str) -> Option<PathBuf> {
    let p = Path::new(rel);
    if p.components().any(|c| !matches!(c, Component::Normal(_) | Component::CurDir)) {
        return None;
    }
    Some(root.join(p))
}

impl ProjectFile {
    pub fn parse(text: &str) -> Result<Self, String> {
        let f: ProjectFile = toml::from_str(text).map_err(|e| e.message().to_string())?;
        f.check()?;
        Ok(f)
    }

    fn check(&self) -> Result<(), String> {
        if self.tabs.len() > 12 || self.tabs.iter().any(|t| t.panes.len() > 8) {
            return Err("trop d'onglets ou de panneaux (12 onglets, 8 panneaux chacun au plus)".into());
        }
        for (k, v) in &self.env {
            let key_ok = !k.is_empty() && !k.starts_with(|c: char| c.is_ascii_digit()) && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !key_ok || v.chars().any(|c| c == '\0') || v.len() > 4000 {
                return Err(format!("variable d'environnement invalide : {k}"));
            }
            // Variables qui changent ce que lance le shell : refusées.
            if matches!(k.to_ascii_uppercase().as_str(), "PATH" | "LD_PRELOAD" | "LD_LIBRARY_PATH" | "DYLD_INSERT_LIBRARIES" | "BASH_ENV" | "ENV" | "ZDOTDIR" | "PROMPT_COMMAND" | "SHELL" | "HOME") {
                return Err(format!("variable non autorisée dans un fichier de projet : {k}"));
            }
        }
        for t in &self.tabs {
            for p in &t.panes {
                if p.command().is_some_and(|c| !one_line(c)) {
                    return Err("une commande doit tenir sur une ligne".into());
                }
                if p.cwd().is_some_and(|c| inside(Path::new("/"), c).is_none()) {
                    return Err(format!("dossier hors du projet : {}", p.cwd().unwrap_or("")));
                }
            }
        }
        for a in &self.agents {
            if a.is_empty() || a.starts_with('-') || !a.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) {
                return Err(format!("agent invalide : {a}"));
            }
        }
        for (n, c) in &self.tasks {
            if n.trim().is_empty() || !one_line(n) || !one_line(c) {
                return Err(format!("tâche invalide : {n}"));
            }
        }
        Ok(())
    }

    /// Tout ce qui serait lancé, pour la demande de confirmation.
    pub fn summary(&self) -> Vec<String> {
        let mut out = Vec::new();
        for t in &self.tabs {
            for p in &t.panes {
                let at = p.cwd().map(|c| format!("  ({c})")).unwrap_or_default();
                out.push(match p.command() {
                    Some(c) => format!("$ {c}{at}"),
                    None => format!("$ (shell){at}"),
                });
            }
        }
        for a in &self.agents {
            out.push(format!("◆ {a}"));
        }
        for (k, v) in &self.env {
            out.push(format!("{k}={v}"));
        }
        out
    }
}

/// Empreinte du contenu : la confiance accordée tombe dès que le fichier change.
pub fn fingerprint(root: &Path, text: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(root.display().to_string().as_bytes());
    h.update([0]);
    h.update(text.as_bytes());
    h.finalize().iter().take(16).map(|b| format!("{b:02x}")).collect()
}

/// Modèle proposé par « Créer .novaterm.toml » (tâches détectées en exemple).
pub fn template(name: &str, tasks: &[(String, String)]) -> String {
    let mut s = format!(
        "# Espace de travail NovaTerm pour ce projet (à partager avec l'équipe).\n\
         # NovaTerm demande toujours votre accord avant de lancer ce qui est ici.\n\n\
         name = \"{}\"\n\n\
         # Agents d'IA à lancer, chacun dans son onglet.\n\
         # agents = [\"claude\"]\n\n\
         # Variables d'environnement des terminaux de ce projet.\n\
         # [env]\n\
         # RUST_LOG = \"debug\"\n\n\
         [[tab]]\n\
         title = \"Terminal\"\n\
         panes = [\"\"]\n\n\
         # [[tab]]\n\
         # title = \"Dev\"\n\
         # layout = \"columns\"   # ou \"rows\"\n\
         # panes = [\"npm run dev\", {{ command = \"npm test\", cwd = \"web\" }}]\n",
        name.replace(['"', '\\'], "")
    );
    if !tasks.is_empty() {
        s.push_str("\n# Tâches du projet (menu ▶ et palette).\n[tasks]\n");
        for (n, c) in tasks.iter().take(8) {
            let q = |x: &str| x.replace('\\', "\\\\").replace('"', "\\\"");
            s.push_str(&format!("# \"{}\" = \"{}\"\n", q(n), q(c)));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_check() {
        let f = ProjectFile::parse(
            r#"
name = "App"
agents = ["claude"]
[env]
RUST_LOG = "debug"
[[tab]]
title = "Dev"
layout = "rows"
panes = ["npm run dev", { command = "npm test", cwd = "web" }, { cwd = "docs" }]
[tasks]
lint = "npm run lint"
"#,
        )
        .unwrap();
        assert_eq!(f.tabs[0].panes.len(), 3);
        assert_eq!(f.tabs[0].panes[1].command(), Some("npm test"));
        assert_eq!(f.tabs[0].panes[2].command(), None);
        assert_eq!(f.summary()[0], "$ npm run dev");
        // Refus : variable dangereuse, dossier hors projet, commande multiligne, clé inconnue.
        assert!(ProjectFile::parse("[env]\nLD_PRELOAD = \"/tmp/x.so\"").is_err());
        assert!(ProjectFile::parse("[[tab]]\npanes = [{ cwd = \"../..\" }]").is_err());
        assert!(ProjectFile::parse("[[tab]]\npanes = [{ cwd = \"/etc\" }]").is_err());
        assert!(ProjectFile::parse("[[tab]]\npanes = [\"ls\\nrm -rf ~\"]").is_err());
        assert!(ProjectFile::parse("agents = [\"--yolo\"]").is_err());
        assert!(ProjectFile::parse("hooks = 1").is_err());
        assert!(inside(Path::new("/p"), "web/src").is_some() && inside(Path::new("/p"), "../x").is_none());
        // Le modèle se relit sans erreur.
        let t = template("A\"pp", &[("test".into(), "cargo test".into())]);
        assert!(ProjectFile::parse(&t).is_ok());
        assert_ne!(fingerprint(Path::new("/a"), "x"), fingerprint(Path::new("/a"), "y"));
    }
}
