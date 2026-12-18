//! Reconnaît, sur l'écran d'un agent d'IA au repos, qu'il attend une réponse :
//! demande d'autorisation avec choix numérotés (Claude Code, Codex, Gemini CLI…),
//! question oui / non, ou simple question posée à la fin de sa réponse.
//!
//! Lecture seule : rien n'est envoyé à l'agent sans un clic de l'utilisateur.

/// Réponse rapide proposée : texte du bouton et touches envoyées à l'agent.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub label: String,
    pub keys: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    /// La question, telle qu'affichée (une ligne).
    pub text: String,
    /// Réponses rapides (vide : question libre, à taper dans le terminal).
    pub choices: Vec<Choice>,
}

/// Cadres et puces des interfaces en mode texte, retirés des bords des lignes.
fn clean(line: &str) -> &str {
    line.trim_matches(|c: char| c.is_whitespace() || "│┃║╭╮╰╯─━═┌┐└┘▌▐|".contains(c))
}

/// Ligne d'interface (pied de page, aide, compteur) qui n'est pas du contenu.
fn chrome(line: &str) -> bool {
    let l = line.to_lowercase();
    let short_prompt = matches!(line.chars().next(), Some('>' | '›' | '❯')) && line.chars().count() <= 3;
    short_prompt
        || ["for shortcuts", "esc to", "ctrl+", "tokens", "context left", "auto-accept", "shift+tab", "? for help", "/help", "send a message", "type your message"]
            .iter()
            .any(|k| l.contains(k))
}

/// « 1. Yes », « ❯ 2) No », « › 3. Yes, and don't ask again » → (numéro, libellé).
fn option(line: &str) -> Option<(u32, String)> {
    let l = line.trim_start_matches(|c: char| c.is_whitespace() || "❯>›▶●○◯◉*-•→".contains(c));
    let mut it = l.char_indices();
    let (_, d) = it.next()?;
    let n = d.to_digit(10).filter(|n| *n >= 1)?;
    let (i, sep) = it.next()?;
    if sep != '.' && sep != ')' {
        return None;
    }
    let label = l[i + 1..].trim();
    if label.is_empty() || !l[i + 1..].starts_with(' ') {
        return None;
    }
    Some((n, label.to_string()))
}

/// Raccourci annoncé dans un libellé : « Yes (y) » → « y ».
fn hint_key(label: &str) -> Option<char> {
    let l = label.trim_end();
    let inner = l.strip_suffix(')')?;
    let open = inner.rfind('(')?;
    let k = &inner[open + 1..];
    let mut ch = k.chars();
    let c = ch.next()?;
    (ch.next().is_none() && c.is_ascii_alphabetic()).then_some(c.to_ascii_lowercase())
}

fn is_question(line: &str) -> bool {
    let l = line.trim_end();
    l.ends_with('?') || l.ends_with('？')
}

pub fn detect(screen: &str) -> Option<Question> {
    let lines: Vec<&str> = screen.lines().map(clean).filter(|l| !l.is_empty()).collect();
    let tail = &lines[lines.len().saturating_sub(30)..];

    // 1. Choix numérotés (1, 2, 3…) dans le bas de l'écran, sous une question.
    let opts: Vec<(usize, u32, String)> = tail.iter().enumerate().filter_map(|(i, l)| option(l).map(|(n, s)| (i, n, s))).collect();
    if let Some(start) = opts.iter().rposition(|o| o.1 == 1) {
        let group: Vec<&(usize, u32, String)> = opts[start..].iter().enumerate().take_while(|(k, o)| o.1 == *k as u32 + 1).map(|(_, o)| o).collect();
        let first = group[0].0;
        let last = group.last().map(|o| o.0).unwrap_or(first);
        // Sous les choix : seulement l'aide de l'interface (sinon la question est déjà passée).
        let near_bottom = tail[last + 1..].iter().all(|l| chrome(l));
        let question = tail[first.saturating_sub(6)..first].iter().rev().find(|l| is_question(l));
        if group.len() >= 2 && near_bottom {
            if let Some(q) = question {
                let choices = group
                    .iter()
                    .map(|(_, n, label)| Choice { label: label.clone(), keys: hint_key(label).map(String::from).unwrap_or_else(|| n.to_string()) })
                    .collect();
                return Some(Question { text: q.to_string(), choices });
            }
        }
    }

    let meaningful: Vec<&str> = tail.iter().copied().filter(|l| !chrome(l)).collect();
    let bottom = &meaningful[meaningful.len().saturating_sub(6)..];

    // 2. Question oui / non d'un programme en ligne de commande.
    if let Some(l) = bottom.last() {
        let low = l.to_lowercase();
        if ["(y/n)", "[y/n]", "(yes/no)", "[yes/no]", "(o/n)", "[o/n]"].iter().any(|k| low.contains(k)) {
            let (y, n) = if low.contains("(o/n)") || low.contains("[o/n]") { ("o", "n") } else { ("y", "n") };
            return Some(Question {
                text: l.to_string(),
                choices: vec![Choice { label: crate::i18n::t("Oui").into(), keys: format!("{y}\r") }, Choice { label: crate::i18n::t("Non").into(), keys: format!("{n}\r") }],
            });
        }
    }

    // 3. L'agent a fini sa réponse sur une question.
    let last = bottom.last()?;
    is_question(last).then(|| Question { text: last.to_string(), choices: Vec::new() })
}

/// L'agent montre-t-il qu'il travaille ? Indicateurs des agents connus :
/// - Claude Code, Codex : « (12s · esc to interrupt) », « Working (3s • esc to interrupt) » ;
/// - Gemini CLI : « (esc to cancel, 12s) » ;
/// - titre du terminal animé (symbole braille ⠋⠙⠹…), comme Claude Code au travail.
///
/// `bottom` : bas de l'écran (l'indicateur est sous la réponse, au-dessus de la saisie).
pub fn working(bottom: &str, title: &str) -> bool {
    if title.trim_start().chars().next().is_some_and(|c| ('\u{2801}'..='\u{28FF}').contains(&c)) {
        return true;
    }
    bottom.lines().any(|line| {
        let l = line.to_lowercase();
        if l.contains("esc to interrupt") || l.contains("ctrl+c to interrupt") || l.contains("esc to stop") {
            return true;
        }
        // « esc to cancel » seul est aussi l'aide d'une demande d'autorisation :
        // il faut le compteur de secondes de Gemini (« esc to cancel, 12s »).
        l.find("esc to cancel").is_some_and(|i| {
            let rest = l[i + "esc to cancel".len()..].trim_start_matches([',', ' ']);
            rest.chars().next().is_some_and(|c| c.is_ascii_digit()) && rest.trim_start_matches(|c: char| c.is_ascii_digit()).starts_with('s')
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn working_markers() {
        // Claude Code au travail, puis au repos.
        assert!(working("✻ Pondering… (12s · ↑ 1.2k tokens · esc to interrupt)\n╭──╮\n│ > │\n", "✳ Claude Code"));
        assert!(!working("╭──╮\n│ > │\n╰──╯\n  ? for shortcuts", "✳ Claude Code"));
        assert!(working("", "⠐ Fix the parser"));
        // Codex et Gemini.
        assert!(working("• Working (5s • esc to interrupt)", ""));
        assert!(working("⠏ Thinking about it (esc to cancel, 23s)", ""));
        // Demande d'autorisation : « Esc to cancel » sans compteur n'est pas du travail.
        assert!(!working("Do you want to proceed?\n❯ 1. Yes\n  2. No\nEsc to cancel · Tab to amend", ""));
        assert!(!working("Done.", "zsh"));
    }

    #[test]
    fn claude_permission() {
        let s = "╭──────────────────────────────╮\n│ Bash command                 │\n│   rm -rf build               │\n│ Do you want to proceed?      │\n│ ❯ 1. Yes                     │\n│   2. Yes, and don't ask again for rm commands │\n│   3. No, and tell Claude what to do differently (esc) │\n╰──────────────────────────────╯\n";
        let q = detect(s).unwrap();
        assert_eq!(q.text, "Do you want to proceed?");
        assert_eq!(q.choices.len(), 3);
        assert_eq!(q.choices[0], Choice { label: "Yes".into(), keys: "1".into() });
        assert_eq!(q.choices[2].keys, "3");
    }

    #[test]
    fn hinted_keys_and_yes_no() {
        let s = "Allow command?\n› 1. Yes (y)\n  2. No, provide feedback (n)\n";
        let q = detect(s).unwrap();
        assert_eq!((q.choices[0].keys.as_str(), q.choices[1].keys.as_str()), ("y", "n"));
        let q = detect("Installing...\nOverwrite config.toml? [y/N]").unwrap();
        assert_eq!(q.choices[0].keys, "y\r");
        // Déjà répondu : la question est encore à l'écran, mais plus en bas.
        assert!(detect("Overwrite? [y/N] y\nDone.").is_none());
        assert!(detect("Do you want to proceed?\n❯ 1. Yes\n2. No\n1\nREPONSE RECUE: 1").is_none());
        // L'aide sous les choix ne compte pas.
        assert!(detect("Allow?\n1. Yes\n2. No\nPress enter to confirm or esc to cancel").is_some());
    }

    #[test]
    fn free_question_and_negatives() {
        let s = "J'ai corrigé le bug.\nVoulez-vous que j'ajoute un test ?\n\n╭────╮\n│ >  │\n╰────╯\n  ? for shortcuts\n";
        let q = detect(s).unwrap();
        assert!(q.choices.is_empty() && q.text.starts_with("Voulez-vous"));
        // Liste numérotée dans un compte rendu : pas une question.
        assert!(detect("Changements :\n1. parseur\n2. tests\nTerminé.").is_none());
        assert!(detect("Résumé:\n1. a\n2. b\n\nTout est prêt.\n> \n").is_none());
        assert!(detect("Changements :\n1. parseur\n2. tests\n│ > │\n").is_none());
        assert!(detect("").is_none());
        // Une liste ancienne, loin du bas de l'écran, n'est plus une question.
        let old = format!("Which one?\n1. A\n2. B\n{}", "suite\n".repeat(12));
        assert!(detect(&old).is_none());
    }
}
