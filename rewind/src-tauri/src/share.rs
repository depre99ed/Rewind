//! Partage : envoi sur un salon Discord ou Declined (webhook), copie du fichier dans le presse-papiers
//! (Ctrl+V dans Discord l'envoie), ouverture dans l'Explorateur.

use crate::util;
use anyhow::{Result, bail};
use std::{io::Read, path::Path};

/// Limite d'envoi des webhooks Discord (serveur sans boost).
pub const DISCORD_LIMIT_MB: f64 = 10.0;
/// Declined garde un fichier pour un ami absent jusqu'à 1 Gio : en dessous, le clip part tel quel.
pub const DECLINED_LIMIT_MB: f64 = 1000.0;

/// Où mène un webhook. Declined parle comme Discord, mais sans sa limite de taille.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    Discord,
    Declined,
}

impl Target {
    /// Reconnu à la forme de l'adresse, sans rien demander au réseau. Un webhook de Declined a pour identifiant
    /// « w » et 32 chiffres hexadécimaux ; ceux de Discord ne sont que des chiffres.
    pub fn of(url: &str) -> Option<Target> {
        let (host, path) = url.trim().split_once("://")?.1.split_once('/')?;
        let secure = url.trim().starts_with("https://");
        let mut parts = path.strip_prefix("api/")?.split('/');
        if parts.next()? != "webhooks" {
            return None;
        }
        let (id, token) = (parts.next()?, parts.next()?);
        if parts.next().is_some() || token.is_empty() || token.contains(['?', '#', '@']) {
            return None;
        }
        if id.len() == 33 && id.starts_with('w') && id[1..].bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
            // En clair, seulement vers ce PC : ailleurs, le clip serait lisible en route.
            let name = host.split_once(':').map_or(host, |(n, _)| n);
            let local = matches!(name, "127.0.0.1" | "localhost") && url.trim().starts_with("http://");
            return (!host.contains('@') && (secure || local)).then_some(Target::Declined);
        }
        (secure && matches!(host, "discord.com" | "discordapp.com" | "ptb.discord.com" | "canary.discord.com")).then_some(Target::Discord)
    }

    pub fn name(self) -> &'static str {
        match self {
            Target::Discord => "Discord",
            Target::Declined => "Declined",
        }
    }

    pub fn limit_mb(self) -> f64 {
        match self {
            Target::Discord => DISCORD_LIMIT_MB,
            Target::Declined => DECLINED_LIMIT_MB,
        }
    }
}

pub fn send_webhook(url: &str, file: &Path, message: &str) -> Result<String> {
    let Some(target) = Target::of(url) else { bail!("Ce lien n'est pas un webhook Discord ou Declined.") };
    let (url, to) = (url.trim(), target.name());
    let clip = std::fs::File::open(file)?;
    let size = clip.metadata()?.len();
    let name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "clip.mp4".into());
    let ascii: String = name.chars().map(|c| if c.is_ascii() && !c.is_ascii_control() && c != '"' { c } else { '_' }).collect();
    let mime = if name.to_lowercase().ends_with(".png") { "image/png" } else { "video/mp4" };
    let boundary = format!("----rewind{}", (util::now() * 1000.0) as u64);
    let payload = serde_json::json!({ "content": message, "username": "Rewind" }).to_string();
    let head = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"payload_json\"\r\nContent-Type: application/json\r\n\r\n{payload}\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"files[0]\"; filename=\"{ascii}\"\r\nContent-Type: {mime}\r\n\r\n"
    );
    let foot = format!("\r\n--{boundary}--\r\n");
    let length = head.len() as u64 + size + foot.len() as u64;
    // Au fil de l'eau : un clip de Declined part entier, il ne doit pas remplir la mémoire. Lu jusqu'à la taille
    // annoncée, pas plus, même si le fichier grandit entre-temps.
    let body = head.as_bytes().chain(clip.take(size)).chain(foot.as_bytes());
    let wait = if target == Target::Declined { 900 } else { 300 };
    let response = ureq::post(&format!("{url}?wait=true"))
        .set("Content-Type", &format!("multipart/form-data; boundary={boundary}"))
        .set("Content-Length", &length.to_string())
        .timeout(std::time::Duration::from_secs(wait))
        .send(body);
    match response {
        Ok(r) if r.status() < 300 => {
            let json: serde_json::Value = r.into_json().unwrap_or_default();
            Ok(json["attachments"][0]["url"].as_str().unwrap_or("").to_string())
        }
        Ok(r) => bail!("{to} a refusé l'envoi ({}).", r.status()),
        Err(ureq::Error::Status(413, _)) => bail!("Fichier trop lourd pour {to} : compresse-le d'abord."),
        Err(ureq::Error::Status(code, r)) => {
            let text = r.into_string().unwrap_or_default();
            let why = serde_json::from_str::<serde_json::Value>(&text).ok().and_then(|v| Some(v["message"].as_str()?.to_string())).unwrap_or(text);
            bail!("{to} a refusé l'envoi ({code}) : {}", why.chars().take(200).collect::<String>())
        }
        // Le texte de l'erreur contient l'adresse entière, donc le secret du webhook : on ne montre que sa nature.
        Err(ureq::Error::Transport(t)) if target == Target::Declined && t.kind() == ureq::ErrorKind::ConnectionFailed => {
            bail!("Declined ne répond pas : ouvre-le sur ce PC. S'il est ouvert, recopie l'adresse depuis ses paramètres.")
        }
        Err(ureq::Error::Transport(t)) => bail!("Envoi impossible vers {to} : {}", t.kind()),
    }
}

/// Met le fichier dans le presse-papiers comme un copier depuis l'Explorateur.
pub fn copy_file_to_clipboard(path: &Path) -> Result<()> {
    use windows_sys::Win32::{
        Foundation::GlobalFree,
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
            Memory::{GHND, GlobalAlloc, GlobalLock, GlobalUnlock},
        },
    };
    const CF_HDROP: u32 = 15;
    #[repr(C)]
    struct DropFiles {
        p_files: u32,
        x: i32,
        y: i32,
        f_nc: i32,
        f_wide: i32,
    }
    let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain([0, 0]).collect();
    let header = std::mem::size_of::<DropFiles>();
    let size = header + wide.len() * 2;
    unsafe {
        let mem = GlobalAlloc(GHND, size);
        if mem.is_null() {
            bail!("Mémoire insuffisante");
        }
        let ptr = GlobalLock(mem) as *mut u8;
        let df = DropFiles { p_files: header as u32, x: 0, y: 0, f_nc: 0, f_wide: 1 };
        std::ptr::copy_nonoverlapping(&df as *const DropFiles as *const u8, ptr, header);
        std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr.add(header), wide.len() * 2);
        GlobalUnlock(mem);
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        if !opened {
            GlobalFree(mem);
            bail!("Presse-papiers occupé, réessaie.");
        }
        EmptyClipboard();
        if SetClipboardData(CF_HDROP, mem as _).is_null() {
            CloseClipboard();
            GlobalFree(mem);
            bail!("Copie impossible");
        }
        CloseClipboard();
    }
    Ok(())
}

/// Met du texte dans le presse-papiers (Ctrl+V colle le texte, quelle que soit sa taille).
pub fn copy_text_to_clipboard(text: &str) -> Result<()> {
    use windows_sys::Win32::{
        Foundation::GlobalFree,
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
            Memory::{GHND, GlobalAlloc, GlobalLock, GlobalUnlock},
        },
    };
    const CF_UNICODETEXT: u32 = 13;
    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let size = wide.len() * 2;
    unsafe {
        let mem = GlobalAlloc(GHND, size);
        if mem.is_null() {
            bail!("Mémoire insuffisante");
        }
        let ptr = GlobalLock(mem) as *mut u8;
        if ptr.is_null() {
            GlobalFree(mem);
            bail!("Mémoire verrouillée");
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr, size);
        GlobalUnlock(mem);
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        if !opened {
            GlobalFree(mem);
            bail!("Presse-papiers occupé, réessaie.");
        }
        EmptyClipboard();
        if SetClipboardData(CF_UNICODETEXT, mem as _).is_null() {
            CloseClipboard();
            GlobalFree(mem);
            bail!("Copie impossible");
        }
        CloseClipboard();
    }
    Ok(())
}

pub fn reveal(path: &Path) -> Result<()> {
    util::command(Path::new("explorer.exe")).arg(format!("/select,{}", path.to_string_lossy())).spawn()?;
    Ok(())
}

/// Ouvre un fichier avec son application par défaut (directement, sans passer par `cmd /C start`).
pub fn open_default(path: &Path) -> Result<()> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    let verb = util::wide("open");
    let file = util::wide(&path.to_string_lossy());
    let r = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), 1) };
    if (r as isize) <= 32 {
        bail!("Ouverture impossible");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn un_webhook_est_reconnu_a_son_adresse() {
        let w = format!("w{}", "0a".repeat(16));
        for u in ["https://discord.com/api/webhooks/123456789/AbC-_1", "https://ptb.discord.com/api/webhooks/1/x", " https://discordapp.com/api/webhooks/1/x "] {
            assert_eq!(Target::of(u), Some(Target::Discord), "{u}");
        }
        for u in [format!("http://127.0.0.1:47321/api/webhooks/{w}/jeton"), format!("http://localhost:5000/api/webhooks/{w}/jeton"), format!("https://clips.exemple.fr/api/webhooks/{w}/jeton")] {
            assert_eq!(Target::of(&u), Some(Target::Declined), "{u}");
        }
        for u in [
            // En clair hors de ce PC, ou adresse qui se fait passer pour lui.
            format!("http://clips.exemple.fr/api/webhooks/{w}/jeton"),
            format!("http://127.0.0.1.exemple.fr/api/webhooks/{w}/jeton"),
            format!("http://127.0.0.1:1@exemple.fr/api/webhooks/{w}/jeton"),
            format!("ftp://127.0.0.1/api/webhooks/{w}/jeton"),
            format!("http://127.0.0.1:47321/api/webhooks/{w}"),
            "http://discord.com/api/webhooks/1/x".into(),
            "https://discord.com.exemple.fr/api/webhooks/1/x".into(),
            "https://exemple.fr/api/webhooks/1/x".into(),
            "https://discord.com/api/webhooks/1/x/messages".into(),
            String::new(),
        ] {
            assert_eq!(Target::of(&u), None, "{u}");
        }
        assert!(Target::Declined.limit_mb() > 50.0 * Target::Discord.limit_mb());
    }

    /// Le vrai envoi, vers l'adresse donnée par REWIND_ESSAI_WEBHOOK, du fichier REWIND_ESSAI_CLIP.
    #[test]
    #[ignore = "demande un Declined d'essai ouvert"]
    fn envoi_reel() {
        let (url, clip) = (std::env::var("REWIND_ESSAI_WEBHOOK").unwrap(), std::env::var("REWIND_ESSAI_CLIP").unwrap());
        send_webhook(&url, Path::new(&clip), "Depuis le vrai code de Rewind").unwrap();
        let err = send_webhook(&format!("{url}faux"), Path::new(&clip), "").unwrap_err().to_string();
        assert!(err.contains("Declined") && !err.contains("/api/webhooks/"), "{err}");
    }
}
