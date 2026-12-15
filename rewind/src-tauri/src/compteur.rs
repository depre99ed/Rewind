//! Compteur d'utilisateurs anonyme (2026-12-15).
//!
//! Une fois par jour, Rewind envoie au guichet (`partage/src/index.ts`, `POST /v1/ping`) :
//!   - un numéro tiré au hasard à la première ouverture (jamais dérivé du PC, il disparaît si on efface les données) ;
//!   - la version de Rewind ;
//!   - « 10 » ou « 11 » (Windows) ;
//!   - la marque de l'encodeur vidéo (nvidia, amd, intel, ou cpu s'il n'y en a pas) ;
//!   - la langue de l'appli (fr ou en).
//!
//! Rien d'autre : ni nom d'utilisateur ni de PC, ni modèle de carte, ni écran, ni jeux, ni clips. Pas de réglage
//! pour le couper (choix de l'utilisateur) ; c'est annoncé dans le README. Jamais depuis une version de
//! développement ni un test (dossier de données imposé), sauf si `REWIND_PING_URL` est donné.
//!
//! Fichier : `<données>\compteur.json` { id, day } (`day` = dernier jour envoyé, en UTC).

use crate::{AppState, ffmpeg, util};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::Duration;
use tauri::{AppHandle, Manager};

/// Attente après le démarrage : Rewind commence par enregistrer, le signal peut attendre.
const FIRST_DELAY: Duration = Duration::from_secs(120);
/// Vérification du changement de jour (Rewind reste ouvert des jours entiers).
const EVERY: Duration = Duration::from_secs(30 * 60);
/// Nouvel essai après un échec (réseau coupé au démarrage, par exemple).
const RETRY: Duration = Duration::from_secs(5 * 60);

fn file() -> PathBuf {
    util::data_dir().join("compteur.json")
}

fn url() -> String {
    std::env::var("REWIND_PING_URL").unwrap_or_else(|_| crate::amis::DEFAULT_URL.into()).trim_end_matches('/').to_string()
}

fn enabled() -> bool {
    std::env::var_os("REWIND_PING_URL").is_some() || (!cfg!(debug_assertions) && std::env::var_os("REWIND_DATA_DIR").is_none())
}

fn today() -> String {
    chrono::Utc::now().format("%Y-%m-%d").to_string()
}

fn new_id() -> Option<String> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).ok()?;
    Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// (numéro, dernier jour envoyé). Le numéro est créé et écrit une seule fois.
fn load_or_create() -> Option<(String, String)> {
    if let Ok(text) = std::fs::read_to_string(file())
        && let Ok(v) = serde_json::from_str::<Value>(&text)
        && let Some(id) = v["id"].as_str().filter(|i| valid_id(i))
    {
        return Some((id.to_string(), v["day"].as_str().unwrap_or("").to_string()));
    }
    let id = new_id()?;
    save(&id, "");
    Some((id, String::new()))
}

fn save(id: &str, day: &str) {
    let _ = std::fs::write(file(), json!({ "id": id, "day": day }).to_string());
}

/// Windows 10 ou 11 d'après le numéro de build (22000 et plus = Windows 11).
fn os_label(build: u32) -> &'static str {
    match build {
        0 => "?",
        22000.. => "11",
        _ => "10",
    }
}

/// Marque de l'encodeur vidéo utilisé (jamais le modèle de la carte).
fn gpu_label(encoder: &str) -> &'static str {
    if encoder.contains("nvenc") {
        "nvidia"
    } else if encoder.contains("amf") {
        "amd"
    } else if encoder.contains("qsv") {
        "intel"
    } else {
        "cpu"
    }
}

/// Le contenu exact du signal : ces cinq champs et rien d'autre.
fn payload(id: &str, version: &str, build: u32, encoder: &str, english: bool) -> Value {
    json!({ "id": id, "v": version, "os": os_label(build), "gpu": gpu_label(encoder), "lang": if english { "en" } else { "fr" } })
}

fn send(body: &Value) -> bool {
    let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).timeout_read(Duration::from_secs(10)).timeout_write(Duration::from_secs(10)).user_agent("Rewind").build();
    match agent.post(&format!("{}/v1/ping", url())).send_json(body) {
        Ok(_) => true,
        Err(e) => {
            log::debug!("compteur : guichet injoignable ({e})");
            false
        }
    }
}

/// Fil discret : un signal par jour, des nouveaux essais espacés si le réseau manque.
pub fn start(app: AppHandle) {
    if !enabled() {
        return;
    }
    let _ = std::thread::Builder::new().name("compteur".into()).spawn(move || {
        std::thread::sleep(FIRST_DELAY);
        let Some((id, mut last)) = load_or_create() else { return };
        loop {
            // Même pendant une partie : la requête fait quelques centaines d'octets. (0.4.19 attendait la fin du jeu,
            // puis 30 min : un utilisateur resté dans CS2 n'était jamais compté.)
            if last != today() {
                let english = util::english(&app.state::<AppState>().settings.lock().language);
                let encoder = ffmpeg::pick_encoder("auto");
                let body = payload(&id, env!("CARGO_PKG_VERSION"), util::windows_build(), &encoder, english);
                if send(&body) {
                    last = today();
                    save(&id, &last);
                }
            }
            // Pas encore envoyé aujourd'hui (réseau absent) : nouvel essai bientôt ; sinon on guette le changement de jour
            std::thread::sleep(if last == today() { EVERY } else { RETRY });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn le_signal_ne_contient_que_cinq_champs() {
        let v = payload("0123456789abcdef0123456789abcdef", "0.4.19", 19045, "h264_amf", false);
        let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(keys, ["gpu", "id", "lang", "os", "v"]);
        assert_eq!(v["os"], "10");
        assert_eq!(v["gpu"], "amd");
        assert_eq!(v["lang"], "fr");
    }

    #[test]
    fn etiquettes() {
        assert_eq!(os_label(0), "?");
        assert_eq!(os_label(19045), "10");
        assert_eq!(os_label(21999), "10");
        assert_eq!(os_label(22000), "11");
        assert_eq!(os_label(26200), "11");
        assert_eq!(gpu_label("h264_nvenc"), "nvidia");
        assert_eq!(gpu_label("hevc_amf"), "amd");
        assert_eq!(gpu_label("h264_qsv"), "intel");
        assert_eq!(gpu_label("libx264"), "cpu");
    }

    /// Vrai envoi vers un guichet local : `REWIND_PING_URL=http://127.0.0.1:8799 cargo test --lib envoi_reel -- --ignored`
    #[test]
    #[ignore]
    fn envoi_reel_vers_le_guichet() {
        assert!(std::env::var_os("REWIND_PING_URL").is_some(), "REWIND_PING_URL manquant");
        let id = new_id().unwrap();
        let body = payload(&id, env!("CARGO_PKG_VERSION"), util::windows_build(), &ffmpeg::pick_encoder("auto"), false);
        println!("signal envoyé : {body}");
        assert!(send(&body), "le guichet n'a pas accepté le signal");
        // Même numéro, même jour : toujours accepté, jamais compté deux fois
        assert!(send(&body));
    }

    #[test]
    fn numero_au_hasard() {
        let a = new_id().unwrap();
        let b = new_id().unwrap();
        assert!(valid_id(&a) && valid_id(&b));
        assert_ne!(a, b);
        assert!(!valid_id("PAS-UN-NUMERO") && !valid_id(&a.to_uppercase()) && !valid_id(&a[..31]));
    }
}
