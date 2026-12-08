//! Machines distantes (ssh) du mode développeur.
//!
//! Une machine s'écrit « utilisateur@hôte », « hôte:port » ou porte le nom d'un
//! hôte de ~/.ssh/config. Ouvrir un terminal sur une machine revient à taper
//! `ssh … hôte` dans un nouvel onglet : clés, agent ssh, ProxyJump et le reste
//! de la configuration de l'utilisateur s'appliquent comme d'habitude.
//!
//! Le nom est strictement vérifié avant d'être tapé : il vient parfois d'un
//! fichier (configuration importée, ~/.ssh/config) et ne doit jamais pouvoir
//! glisser une option (`-oProxyCommand=…`) ou une autre commande.

/// Nom d'utilisateur ou d'hôte autorisé : lettres, chiffres, « . _ - », sans
/// commencer par « - ».
fn valid_part(s: &str) -> bool {
    !s.is_empty() && s.len() <= 253 && !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Découpe « [utilisateur@]hôte[:port] ». None si la forme est invalide.
pub fn parse(s: &str) -> Option<(String, Option<u16>)> {
    let s = s.trim();
    let (dest, port) = match s.rsplit_once(':') {
        Some((d, p)) => (d, Some(p.parse::<u16>().ok().filter(|p| *p > 0)?)),
        None => (s, None),
    };
    let ok = match dest.split_once('@') {
        Some((user, host)) => valid_part(user) && valid_part(host),
        None => valid_part(dest),
    };
    ok.then(|| (dest.to_string(), port))
}

pub fn valid(s: &str) -> bool {
    parse(s).is_some()
}

/// Commande qui ouvre une session sur la machine. `tmux` : la session survit à
/// la déconnexion (reprise au prochain lancement).
pub fn command(machine: &str, tmux: bool) -> Option<String> {
    let (dest, port) = parse(machine)?;
    let mut cmd = String::from("ssh");
    if tmux {
        cmd.push_str(" -t");
    }
    if let Some(p) = port {
        cmd.push_str(&format!(" -p {p}"));
    }
    cmd.push_str(" -- ");
    cmd.push_str(&dest);
    if tmux {
        // Sans guillemets : ssh joint lui-même les mots (identique sous sh, PowerShell et cmd).
        cmd.push_str(" tmux new -A -s novaterm");
    }
    Some(cmd)
}

/// Hôtes nommés de ~/.ssh/config (sans les motifs « * », « ? », « ! »).
pub fn config_hosts() -> Vec<String> {
    let Some(path) = dirs::home_dir().map(|h| h.join(".ssh").join("config")) else { return Vec::new() };
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    parse_config(&text)
}

fn parse_config(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let mut words = line.split_whitespace();
        if !words.next().is_some_and(|k| k.eq_ignore_ascii_case("host")) {
            continue;
        }
        for h in words {
            if h.starts_with('#') {
                break;
            }
            if valid_part(h) && !out.iter().any(|o| o == h) {
                out.push(h.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machines() {
        assert_eq!(parse("moi@serveur.fr:2222"), Some(("moi@serveur.fr".into(), Some(2222))));
        assert_eq!(parse("vps"), Some(("vps".into(), None)));
        for bad in ["-oProxyCommand=x", "a b", "h;rm", "u@-h", "h:0", "h:abc", "", "a@b@c", "$(x)"] {
            assert!(parse(bad).is_none(), "{bad}");
        }
        assert_eq!(command("moi@vps:22", false).as_deref(), Some("ssh -p 22 -- moi@vps"));
        assert_eq!(command("vps", true).as_deref(), Some("ssh -t -- vps tmux new -A -s novaterm"));
        let cfg = "Host *\n  User x\nHost vps prod-1 # commentaire\nhost github.com\nHost !bad ok?\n";
        assert_eq!(parse_config(cfg), vec!["vps", "prod-1", "github.com"]);
    }
}
