//! Tâches d'un projet (mode développeur) : scripts de `package.json`, commandes
//! Cargo et Go, cibles d'un `Makefile`, recettes d'un `justfile`.
//!
//! Chaque tâche devient une commande tapée dans un nouveau terminal. Les noms
//! viennent de fichiers du projet (parfois écrits par d'autres) : seuls les noms
//! sans caractère spécial sont retenus, pour qu'une tâche ne puisse jamais glisser
//! une autre commande.

use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    /// Nom affiché (« test », « dev »…).
    pub name: String,
    /// Commande lancée (« npm run test »).
    pub command: String,
    /// Origine (« package.json », « Cargo »…).
    pub source: &'static str,
}

fn safe_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 60 && !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric() || ":_.-/".contains(c))
}

fn task(name: &str, command: String, source: &'static str) -> Task {
    Task { name: name.to_string(), command, source }
}

/// Gestionnaire de paquets JavaScript du projet (d'après le fichier de verrouillage).
fn js_runner(root: &Path) -> &'static str {
    if root.join("pnpm-lock.yaml").exists() {
        "pnpm"
    } else if root.join("yarn.lock").exists() {
        "yarn"
    } else if root.join("bun.lockb").exists() || root.join("bun.lock").exists() {
        "bun"
    } else {
        "npm"
    }
}

fn package_json(root: &Path, out: &mut Vec<Task>) {
    let Ok(text) = std::fs::read_to_string(root.join("package.json")) else { return };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return };
    let Some(scripts) = v.get("scripts").and_then(|s| s.as_object()) else { return };
    let runner = js_runner(root);
    for name in scripts.keys().filter(|n| safe_name(n)) {
        out.push(task(name, format!("{runner} run {name}"), "package.json"));
    }
}

/// Cibles d'un Makefile (lignes « cible: », sans motifs ni cibles spéciales).
pub fn make_targets(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        if line.starts_with(['\t', ' ', '#', '.']) {
            continue;
        }
        let Some((head, rest)) = line.split_once(':') else { continue };
        if rest.starts_with('=') || head.contains(['=', '%', '$']) {
            continue; // affectation « := » ou règle à motif
        }
        for t in head.split_whitespace() {
            if safe_name(t) && !out.iter().any(|o| o == t) {
                out.push(t.to_string());
            }
        }
    }
    out
}

/// Recettes d'un justfile.
pub fn just_recipes(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        if line.starts_with([' ', '\t', '#', '@', '[']) && !line.starts_with('@') {
            continue;
        }
        let line = line.trim_start_matches('@');
        let Some((head, rest)) = line.split_once(':') else { continue };
        if rest.starts_with('=') || head.contains(":=") || head.trim_start().starts_with("set ") || head.trim_start().starts_with("export ") || head.trim_start().starts_with("alias ") {
            continue;
        }
        if let Some(name) = head.split_whitespace().next() {
            if safe_name(name) && !name.contains(['/', ':']) && !out.iter().any(|o| o == name) {
                out.push(name.to_string());
            }
        }
    }
    out
}

/// Tâches trouvées à la racine du projet.
pub fn detect(root: &Path) -> Vec<Task> {
    let mut out = Vec::new();
    package_json(root, &mut out);
    if root.join("Cargo.toml").exists() {
        for (n, c) in [("build", "cargo build"), ("test", "cargo test"), ("run", "cargo run"), ("clippy", "cargo clippy --all-targets"), ("fmt", "cargo fmt")] {
            out.push(task(n, c.to_string(), "Cargo"));
        }
    }
    if root.join("go.mod").exists() {
        for (n, c) in [("build", "go build ./..."), ("test", "go test ./..."), ("vet", "go vet ./...")] {
            out.push(task(n, c.to_string(), "Go"));
        }
    }
    for file in ["Makefile", "makefile", "GNUmakefile"] {
        if let Ok(text) = std::fs::read_to_string(root.join(file)) {
            for t in make_targets(&text).into_iter().take(40) {
                out.push(task(&t, format!("make {t}"), "Makefile"));
            }
            break;
        }
    }
    for file in ["justfile", "Justfile", ".justfile"] {
        if let Ok(text) = std::fs::read_to_string(root.join(file)) {
            for r in just_recipes(&text).into_iter().take(40) {
                out.push(task(&r, format!("just {r}"), "justfile"));
            }
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        let mk = ".PHONY: all test\nall: build\nbuild test: deps\n\tcc main.c\nCC := gcc\n%.o: %.c\nVAR = 1\nbad;rm: x\n";
        assert_eq!(make_targets(mk), vec!["all", "build", "test"]);
        let just = "set shell := [\"bash\"]\nalias t := test\n# commentaire\ntest *args:\n    cargo test\n@lint:\n  cargo clippy\nbuild-release target='x86': test\nx := 'y'\n";
        assert_eq!(just_recipes(just), vec!["test", "lint", "build-release"]);
        let dir = std::env::temp_dir().join(format!("novaterm-tasks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("package.json"), r#"{"scripts":{"dev":"vite","test":"vitest","evil; rm -rf ~":"x"}}"#).unwrap();
        std::fs::write(dir.join("pnpm-lock.yaml"), "").unwrap();
        let t = detect(&dir);
        assert_eq!(t.iter().map(|t| t.command.as_str()).collect::<Vec<_>>(), vec!["pnpm run dev", "pnpm run test"]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
