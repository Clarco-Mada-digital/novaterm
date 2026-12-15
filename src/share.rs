//! Partage d'un terminal en lecture seule, par un lien web.
//!
//! Sécurité :
//! - rien n'écoute tant que l'utilisateur n'a pas lancé un partage (et confirmé) ;
//! - cette machine seulement par défaut (127.0.0.1), le réseau local sur option ;
//! - lien secret aléatoire (128 bits), comparé en temps constant ; toute autre
//!   adresse répond 404 ;
//! - lecture seule : il n'existe aucune route qui écrive dans le terminal ;
//! - page autonome (aucune ressource extérieure), en-têtes stricts (CSP, no-store) ;
//! - requêtes courtes et limitées (taille, délai, nombre de connexions) ;
//! - expiration automatique.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Ce que voient les spectateurs.
#[derive(Default)]
struct Snapshot {
    title: String,
    text: String,
    version: u64,
}

pub struct Share {
    pub pane: u64,
    pub url: String,
    pub lan: bool,
    pub started: Instant,
    pub expires: Duration,
    snap: Arc<Mutex<Snapshot>>,
    viewers: Arc<Mutex<HashMap<IpAddr, Instant>>>,
    stop: Arc<AtomicBool>,
    last_text: String,
}

fn token() -> Option<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).ok()?;
    Some(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// Comparaison en temps constant (le lien ne se devine pas caractère par caractère).
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Adresse de cette machine sur le réseau local (aucun paquet n'est envoyé).
fn lan_ip() -> Option<IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

fn json_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 16);
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

const PAGE: &str = r#"<!DOCTYPE html>
<html lang="fr"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="referrer" content="no-referrer"><title>NovaTerm — terminal partagé</title>
<style>
html,body{margin:0;background:#11141b;color:#d6dbe6;font:14px/1.35 ui-monospace,SFMono-Regular,Menlo,Consolas,monospace}
header{position:sticky;top:0;display:flex;gap:12px;align-items:center;padding:8px 14px;background:#1a1e28;border-bottom:1px solid #2a3040;font-family:system-ui,sans-serif;font-size:13px}
header b{color:#fff}.dot{width:8px;height:8px;border-radius:50%;background:#e5534b;display:inline-block}
.off .dot{background:#6b7280}#st{margin-left:auto;color:#8b93a7}
pre{margin:0;padding:12px 14px;white-space:pre;overflow:auto}
</style></head><body>
<header><span class="dot"></span><b id="t">Terminal</b><span>lecture seule</span><span id="st">connexion…</span></header>
<pre id="s"></pre>
<script>
const base=location.pathname.replace(/\/$/,'');let v=-1,fail=0;
async function tick(){
 try{const r=await fetch(base+'/screen?v='+v,{cache:'no-store'});
  if(r.status===404){document.body.classList.add('off');document.getElementById('st').textContent='partage terminé';return}
  if(r.status===200){const d=await r.json();v=d.v;document.getElementById('s').textContent=d.text;document.getElementById('t').textContent=d.title;document.title=d.title+' — NovaTerm'}
  fail=0;document.getElementById('st').textContent='en direct';
 }catch(e){fail++;document.getElementById('st').textContent='reconnexion…'}
 setTimeout(tick,fail?2000:500)}
tick();
</script></body></html>"#;

fn respond(s: &mut TcpStream, code: &str, ctype: &str, body: &str) {
    let head = format!(
        "HTTP/1.1 {code}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n\
         X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body.as_bytes());
}

fn serve(mut s: TcpStream, peer: SocketAddr, token: &str, snap: &Mutex<Snapshot>, viewers: &Mutex<HashMap<IpAddr, Instant>>) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
    let mut buf = [0u8; 8192];
    let mut n = 0;
    // En-têtes seulement (pas de corps : il n'y a que des GET), en 10 s au plus :
    // un client qui envoie un octet de temps en temps ne garde pas la place.
    let deadline = Instant::now() + Duration::from_secs(10);
    while n < buf.len() && Instant::now() < deadline {
        match s.read(&mut buf[n..]) {
            Ok(0) | Err(_) => break,
            Ok(k) => {
                n += k;
                if buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
        }
    }
    let req = String::from_utf8_lossy(&buf[..n]);
    let line = req.lines().next().unwrap_or("");
    let mut parts = line.split(' ');
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let path = target.split('?').next().unwrap_or("");
    let not_found = |s: &mut TcpStream| respond(s, "404 Not Found", "text/plain; charset=utf-8", "404");
    if method != "GET" {
        return respond(&mut s, "405 Method Not Allowed", "text/plain; charset=utf-8", "405");
    }
    let Some(rest) = path.strip_prefix("/s/") else { return not_found(&mut s) };
    let (tok, sub) = rest.split_once('/').unwrap_or((rest, ""));
    if !same(tok.as_bytes(), token.as_bytes()) {
        return not_found(&mut s);
    }
    match sub {
        "" => respond(&mut s, "200 OK", "text/html; charset=utf-8", PAGE),
        "screen" => {
            if let Ok(mut v) = viewers.lock() {
                v.insert(peer.ip(), Instant::now());
            }
            let since: Option<u64> = target.split_once("v=").and_then(|(_, v)| v.split('&').next()?.parse().ok());
            let Ok(sn) = snap.lock() else { return not_found(&mut s) };
            if since == Some(sn.version) {
                // Rien de nouveau : réponse vide (le navigateur garde l'écran).
                return respond(&mut s, "204 No Content", "text/plain", "");
            }
            let body = format!("{{\"v\":{},\"title\":\"{}\",\"text\":\"{}\"}}", sn.version, json_escape(&sn.title), json_escape(&sn.text));
            drop(sn);
            respond(&mut s, "200 OK", "application/json; charset=utf-8", &body);
        }
        _ => not_found(&mut s),
    }
}

impl Share {
    /// Démarre le serveur pour un panneau. `lan` : accessible depuis le réseau local.
    pub fn start(pane: u64, lan: bool, minutes: u32) -> Result<Share, String> {
        let token = token().ok_or("générateur aléatoire indisponible")?;
        // Réseau local : seulement l'adresse de cette machine sur ce réseau (pas toutes
        // les interfaces, ni un VPN ou une adresse publique).
        let ip: IpAddr = if lan { lan_ip().ok_or("aucun réseau local trouvé")? } else { IpAddr::from([127, 0, 0, 1]) };
        let listener = TcpListener::bind(SocketAddr::new(ip, 0)).map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let host = match ip {
            IpAddr::V6(v6) => format!("[{v6}]"),
            v4 => v4.to_string(),
        };
        let url = format!("http://{host}:{port}/s/{token}");
        let snap = Arc::new(Mutex::new(Snapshot::default()));
        let viewers = Arc::new(Mutex::new(HashMap::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (snap2, viewers2, stop2) = (snap.clone(), viewers.clone(), stop.clone());
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        std::thread::spawn(move || {
            let active = Arc::new(AtomicUsize::new(0));
            while !stop2.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((s, peer)) => {
                        // Pas plus de 16 connexions à la fois.
                        if active.load(Ordering::Relaxed) >= 16 {
                            continue;
                        }
                        let _ = s.set_nonblocking(false);
                        let (tok, sn, vw, act) = (token.clone(), snap2.clone(), viewers2.clone(), active.clone());
                        act.fetch_add(1, Ordering::Relaxed);
                        std::thread::spawn(move || {
                            serve(s, peer, &tok, &sn, &vw);
                            act.fetch_sub(1, Ordering::Relaxed);
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
                    Err(_) => std::thread::sleep(Duration::from_millis(200)),
                }
            }
        });
        Ok(Share { pane, url, lan, started: Instant::now(), expires: Duration::from_secs(u64::from(minutes.clamp(1, 24 * 60)) * 60), snap, viewers, stop, last_text: String::new() })
    }

    /// Nouvel écran à montrer (seulement s'il a changé).
    pub fn update(&mut self, title: &str, text: String) {
        if text == self.last_text {
            return;
        }
        if let Ok(mut s) = self.snap.lock() {
            s.title = title.to_string();
            s.text = text.clone();
            s.version += 1;
        }
        self.last_text = text;
    }

    /// Spectateurs actifs (une requête dans les 5 dernières secondes).
    pub fn viewers(&self) -> usize {
        self.viewers.lock().map(|mut v| {
            v.retain(|_, at| at.elapsed() < Duration::from_secs(5));
            v.len()
        }).unwrap_or(0)
    }

    pub fn expired(&self) -> bool {
        self.started.elapsed() >= self.expires
    }

    pub fn remaining_min(&self) -> u64 {
        self.expires.saturating_sub(self.started.elapsed()).as_secs().div_ceil(60)
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(url: &str, path: &str) -> (String, String) {
        let rest = url.strip_prefix("http://").unwrap();
        let host = rest.split('/').next().unwrap();
        let mut s = TcpStream::connect(host).unwrap();
        write!(s, "GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        let (head, body) = out.split_once("\r\n\r\n").unwrap_or((&out, ""));
        (head.lines().next().unwrap_or("").to_string(), body.to_string())
    }

    #[test]
    fn serves_read_only() {
        let mut sh = Share::start(1, false, 5).unwrap();
        assert!(sh.url.starts_with("http://127.0.0.1:"));
        sh.update("zsh", "$ ls\n\"a\"\tb".into());
        let path = sh.url.split_once("127.0.0.1:").unwrap().1.split_once('/').map(|x| format!("/{}", x.1)).unwrap();
        let (code, body) = get(&sh.url, &path);
        assert!(code.contains("200") && body.contains("lecture seule"));
        let (code, body) = get(&sh.url, &format!("{path}/screen"));
        assert!(code.contains("200"));
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["text"], "$ ls\n\"a\"\tb");
        // Rien de nouveau depuis cette version : 204.
        let (code, _) = get(&sh.url, &format!("{path}/screen?v={}", v["v"]));
        assert!(code.contains("204"));
        // Mauvais lien, autre méthode, autre route : refusés.
        assert!(get(&sh.url, "/s/00000000000000000000000000000000/screen").0.contains("404"));
        assert!(get(&sh.url, "/").0.contains("404"));
        assert!(get(&sh.url, &format!("{path}/input")).0.contains("404"));
        assert_eq!(sh.viewers(), 1);
        drop(sh);
    }

    #[test]
    fn lan_binds_one_address() {
        let Some(ip) = lan_ip() else { return }; // pas de réseau : rien à tester
        let sh = Share::start(2, true, 1).unwrap();
        assert!(sh.url.starts_with(&format!("http://{ip}:")), "{}", sh.url);
        let port = sh.url.rsplit_once(':').unwrap().1.split('/').next().unwrap();
        // Pas d'écoute sur 127.0.0.1 : seulement l'adresse du réseau local.
        assert!(TcpStream::connect(format!("127.0.0.1:{port}")).is_err());
        let path = format!("/{}", sh.url.splitn(4, '/').nth(3).unwrap());
        assert!(get(&sh.url, &path).0.contains("200"));
    }
}
