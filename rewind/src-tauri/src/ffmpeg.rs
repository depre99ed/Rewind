//! Localisation de FFmpeg et choix de l'encodeur vidéo.

use crate::util::OutputTimeout;
use crate::util;
use parking_lot::Mutex;
use anyhow::{Context, Result, bail};
use std::{
    path::{Path, PathBuf},
    process::{Output, Stdio},
    sync::OnceLock,
};

#[derive(Clone, Debug)]
pub struct Tools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

static TOOLS: OnceLock<Option<Tools>> = OnceLock::new();

/// Cherche ffmpeg.exe : à côté de Rewind, dans `bin/`, dans REWIND_FFMPEG_DIR, puis dans le PATH.
pub fn tools() -> Result<Tools> {
    TOOLS
        .get_or_init(find)
        .clone()
        .context("FFmpeg est introuvable. Place ffmpeg.exe et ffprobe.exe dans le dossier bin de Rewind.")
}

fn find() -> Option<Tools> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(dir) = std::env::var("REWIND_FFMPEG_DIR") {
        candidates.push(PathBuf::from(dir));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("bin"));
            candidates.push(dir.to_path_buf());
            candidates.push(dir.join("resources").join("bin"));
            // En développement : target/debug → src-tauri/bin
            candidates.push(dir.join("..").join("..").join("bin"));
        }
    }
    for dir in candidates {
        let ffmpeg = dir.join("ffmpeg.exe");
        let ffprobe = dir.join("ffprobe.exe");
        if ffmpeg.is_file() && ffprobe.is_file() {
            return Some(Tools { ffmpeg, ffprobe });
        }
    }
    // Dernier recours : le PATH
    let output = util::command(Path::new("where")).arg("ffmpeg").output().ok()?;
    let first = String::from_utf8_lossy(&output.stdout).lines().next()?.trim().to_string();
    let ffmpeg = PathBuf::from(first);
    let ffprobe = ffmpeg.with_file_name("ffprobe.exe");
    (ffmpeg.is_file() && ffprobe.is_file()).then_some(Tools { ffmpeg, ffprobe })
}

pub fn checked(output: Output, what: &str) -> Result<Output> {
    if output.status.success() {
        return Ok(output);
    }
    let err = String::from_utf8_lossy(&output.stderr);
    let tail: Vec<&str> = err.lines().filter(|l| !l.trim().is_empty()).rev().take(4).collect();
    bail!("{what} : {}", tail.into_iter().rev().collect::<Vec<_>>().join(" | "));
}

/// Encodeurs matériels essayés, dans l'ordre de la liste des Réglages.
const CANDIDATES: [&str; 8] = ["h264_nvenc", "hevc_nvenc", "av1_nvenc", "h264_amf", "hevc_amf", "av1_amf", "h264_qsv", "hevc_qsv"];

/// Résultat de l'essai de chaque encodeur de `CANDIDATES` : un seul essai par lancement de Rewind, comme avant.
static TESTED: [OnceLock<bool>; CANDIDATES.len()] = [const { OnceLock::new() }; CANDIDATES.len()];

/// L'encodeur `CANDIDATES[i]` marche-t-il vraiment sur ce PC ? (3 images noires encodées, une fois)
fn works(i: usize) -> bool {
    let (Some(cell), Some(&enc)) = (TESTED.get(i), CANDIDATES.get(i)) else { return false };
    *cell.get_or_init(|| {
        let Ok(tools) = tools() else { return false };
        let t = std::time::Instant::now();
        let ok = util::command(&tools.ffmpeg)
            .args([
                "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=black:s=640x360:r=30", "-frames:v",
                "3", "-c:v", enc, "-f", "null", "-",
            ])
            .stdin(Stdio::null())
            // 30 s au plus : un pilote bloqué ne doit pas figer le moteur (l'essai peut tourner sous son verrou)
            .output_timeout(std::time::Duration::from_secs(30))
            .is_ok_and(|o| o.status.success());
        log::info!("essai de l'encodeur {enc} : {} ({} ms)", if ok { "il marche" } else { "indisponible" }, t.elapsed().as_millis());
        ok
    })
}

/// Liste des encodeurs qui marchent (+ « libx264 » à la fin), en essayant ceux qui ne l'ont pas encore été.
/// `parallel` : tous les essais à la fois (seulement quand aucune capture ne tourne, voir `working_encoders`).
fn encoder_list(parallel: bool) -> Vec<String> {
    if parallel {
        std::thread::scope(|scope| {
            for i in 0..CANDIDATES.len() {
                scope.spawn(move || works(i));
            }
        });
    }
    let mut found: Vec<String> = (0..CANDIDATES.len()).filter(|&i| works(i)).map(|i| CANDIDATES[i].to_string()).collect();
    found.push("libx264".into());
    found
}

/// Encodeurs matériels qui fonctionnent vraiment sur ce PC (testés une fois), puis « libx264 ».
/// Sert aux Réglages et au rapport, souvent pendant que la capture tourne : les essais se font l'un après l'autre
/// (audit de performances du 2026-12-20). Une carte NVIDIA n'ouvre que quelques sessions d'encodage à la fois
/// (3 sur les anciens pilotes) : huit essais simultanés à côté de la capture auraient pu échouer à tort.
pub fn working_encoders() -> Vec<String> {
    encoder_list(false)
}

/// Encodeur H.264 de la marque de carte graphique préférée (NVIDIA, puis AMD, puis Intel : l'ordre de
/// `pick_encoder`), d'après les fabricants présents (`util::gpu_vendors`). Index dans `CANDIDATES`.
fn vendor_choice(vendors: &[u32]) -> Option<usize> {
    let wanted = if vendors.contains(&0x10DE) {
        "h264_nvenc"
    } else if vendors.iter().any(|v| *v == 0x1002 || *v == 0x1022) {
        "h264_amf"
    } else if vendors.contains(&0x8086) {
        "h264_qsv"
    } else {
        return None;
    };
    CANDIDATES.iter().position(|e| *e == wanted)
}

/// Liste complète des encodeurs (Réglages, rapport) préparée sur un fil à part, quelques secondes après le
/// démarrage de la capture : elle ne retarde plus l'enregistrement et les Réglages s'ouvrent sans attendre.
fn complete_list_later() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new().name("essai des encodeurs".into()).spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(5));
            let _ = working_encoders();
        });
    });
}

/// Encodeur choisi : réglage de l'utilisateur s'il marche, sinon le meilleur H.264 disponible.
///
/// Audit de performances du 2026-12-20 : avant, le premier appel essayait les 8 encodeurs à la fois (8 FFmpeg
/// de 109 Mo lancés ensemble, sous le verrou du moteur au démarrage de la capture : 0,5 à 1,5 s de retard, et sur
/// une carte NVIDIA les 5 essais AMD / Intel ne servaient à rien). Maintenant on essaie d'abord le seul encodeur
/// qui serait retenu : celui du réglage, sinon celui de la marque de la carte. S'il échoue (pilote abîmé, carte
/// d'un portable hybride qui n'encode pas…), tout est essayé comme avant et le choix est le même qu'avant.
pub fn pick_encoder(wanted: &str) -> String {
    complete_list_later();
    if wanted == "libx264" {
        return wanted.to_string();
    }
    let first = if wanted == "auto" { vendor_choice(&util::gpu_vendors()) } else { CANDIDATES.iter().position(|e| *e == wanted) };
    if let Some(i) = first
        && works(i)
    {
        return CANDIDATES[i].to_string();
    }
    // Aucune capture ne tourne au démarrage de celle-ci : les essais restants peuvent se faire en même temps
    let list = encoder_list(true);
    if wanted != "auto" && list.iter().any(|e| e == wanted) {
        return wanted.to_string();
    }
    for pref in ["h264_nvenc", "h264_amf", "h264_qsv"] {
        if list.iter().any(|e| e == pref) {
            return pref.to_string();
        }
    }
    "libx264".into()
}

/// Options d'encodage pour l'enregistrement continu.
pub fn video_args(encoder: &str, fps: u32, bitrate: u32) -> Vec<String> {
    let b = format!("{bitrate}M");
    let max = format!("{}M", bitrate * 3 / 2);
    let buf = format!("{}M", bitrate * 2);
    let g = fps.to_string();
    let mut a: Vec<String> = vec!["-c:v".into(), encoder.into()];
    let push = |a: &mut Vec<String>, items: &[&str]| a.extend(items.iter().map(|s| s.to_string()));
    if encoder.contains("nvenc") {
        push(&mut a, &["-preset", "p4", "-tune", "hq", "-rc", "vbr", "-cq", "23", "-bf", "0", "-no-scenecut", "1"]);
    } else if encoder.contains("amf") {
        push(&mut a, &["-usage", "transcoding", "-quality", "balanced", "-rc", "vbr_peak", "-bf", "0"]);
    } else if encoder.contains("qsv") {
        push(&mut a, &["-preset", "faster", "-look_ahead", "0", "-bf", "0"]);
    } else {
        push(&mut a, &["-preset", "veryfast", "-tune", "zerolatency", "-threads", "4"]);
    }
    push(&mut a, &["-b:v", &b, "-maxrate", &max, "-bufsize", &buf, "-g", &g]);
    a
}

/// Repli : images recopiées en mémoire normale avant l'encodeur matériel (quand il refuse les textures D3D11).
pub const COPY_FILTER: &str = "hwdownload,format=bgra,format=nv12";

/// Filtre à ajouter après la capture GPU selon l'encodeur.
pub fn upload_filter(encoder: &str) -> Option<&'static str> {
    if encoder.contains("nvenc") || encoder.contains("amf") {
        None // ces encodeurs lisent directement les textures D3D11 (zéro copie)
    } else if encoder.contains("qsv") {
        Some("hwmap=derive_device=qsv,format=qsv")
    } else {
        Some("hwdownload,format=bgra,format=yuv420p")
    }
}

/// Résultats de FFprobe gardés par fichier (chemin + taille + date) : un export du Studio sondait le
/// même fichier pour chaque morceau et à chaque essai (audit 0.4.12). Un fichier modifié est relu.
static PROBES: Mutex<Vec<(String, Option<f64>, Option<Vec<StreamInfo>>)>> = Mutex::new(Vec::new());

fn probe_key(path: &Path) -> Option<String> {
    let m = std::fs::metadata(path).ok()?;
    let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    Some(format!("{}|{}|{t}", path.to_string_lossy().to_lowercase(), m.len()))
}

fn remember(key: &str, f: impl FnOnce(&mut (String, Option<f64>, Option<Vec<StreamInfo>>))) {
    let mut c = PROBES.lock();
    if let Some(e) = c.iter_mut().find(|e| e.0 == key) {
        f(e);
        return;
    }
    if c.len() >= 256 {
        c.remove(0);
    }
    let mut e = (key.to_string(), None, None);
    f(&mut e);
    c.push(e);
}

/// Durée d'un fichier vidéo en secondes.
pub fn duration(path: &Path) -> Option<f64> {
    let key = probe_key(path);
    if let Some(k) = &key
        && let Some(d) = PROBES.lock().iter().find(|e| &e.0 == k).and_then(|e| e.1)
    {
        return Some(d);
    }
    let d = duration_uncached(path);
    if let (Some(k), Some(v)) = (&key, d) {
        remember(k, |e| e.1 = Some(v));
    }
    d
}

fn duration_uncached(path: &Path) -> Option<f64> {
    let tools = tools().ok()?;
    let out = util::command(&tools.ffprobe)
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "default=nw=1:nk=1"])
        .arg(path)
        .stdin(Stdio::null())
        .output_timeout(std::time::Duration::from_secs(30))
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// Une piste d'un fichier (contrôles automatiques).
#[derive(Clone, Debug)]
pub struct StreamInfo {
    /// « video » ou « audio »
    pub kind: String,
    pub start: f64,
    pub duration: f64,
    /// Image (vidéo seulement ; 0 sinon)
    pub width: u32,
    pub height: u32,
}

/// Pistes d'un fichier, avec leur début et leur durée. Sert aux contrôles automatiques.
pub fn streams(path: &Path) -> Vec<StreamInfo> {
    let key = probe_key(path);
    if let Some(k) = &key
        && let Some(s) = PROBES.lock().iter().find(|e| &e.0 == k).and_then(|e| e.2.clone())
    {
        return s;
    }
    let s = streams_uncached(path);
    if let Some(k) = &key
        && !s.is_empty()
    {
        remember(k, |e| e.2 = Some(s.clone()));
    }
    s
}

fn streams_uncached(path: &Path) -> Vec<StreamInfo> {
    let Ok(tools) = tools() else { return Vec::new() };
    let Ok(out) = util::command(&tools.ffprobe)
        .args(["-v", "error", "-show_entries", "stream=codec_type,start_time,duration,width,height", "-of", "json"])
        .arg(path)
        .stdin(Stdio::null())
        .output_timeout(std::time::Duration::from_secs(30))
    else {
        return Vec::new();
    };
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    let num = |v: &serde_json::Value| v.as_str().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
    json["streams"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|s| StreamInfo {
                    kind: s["codec_type"].as_str().unwrap_or_default().to_string(),
                    start: num(&s["start_time"]),
                    duration: num(&s["duration"]),
                    width: s["width"].as_u64().unwrap_or(0) as u32,
                    height: s["height"].as_u64().unwrap_or(0) as u32,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Miniature JPEG prise à `at` secondes.
pub fn thumbnail(video: &Path, at: f64, out: &Path) -> Result<()> {
    thumbnail_seek(video, &format!("{at:.2}"), out)
}

/// Comme `thumbnail`, à la milliseconde près : miniature prise dans un segment du tampon pendant l'assemblage du
/// clip (recorder::export, audit de performances du 2026-12-20). Mêmes réglages, donc même image JPEG.
pub fn thumbnail_ms(video: &Path, at_ms: i64, out: &Path) -> Result<()> {
    thumbnail_seek(video, &format!("{:.3}", at_ms.max(0) as f64 / 1000.0), out)
}

fn thumbnail_seek(video: &Path, seek: &str, out: &Path) -> Result<()> {
    let tools = tools()?;
    let output = util::command(&tools.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-y", "-ss", seek, "-i"])
        .arg(video)
        .args(["-frames:v", "1", "-vf", "scale=480:-2,format=yuvj420p", "-q:v", "4"])
        .arg(out)
        .stdin(Stdio::null())
        .output_timeout(std::time::Duration::from_secs(60))?;
    checked(output, "Miniature")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// L'encodeur essayé d'abord suit l'ordre de préférence : NVIDIA, puis AMD, puis Intel (portable hybride compris).
    #[test]
    fn encodeur_de_la_marque_de_la_carte() {
        let name = |v: &[u32]| vendor_choice(v).map(|i| CANDIDATES[i]);
        assert_eq!(name(&[0x10DE]), Some("h264_nvenc"));
        assert_eq!(name(&[0x8086, 0x10DE]), Some("h264_nvenc"), "portable Intel + NVIDIA");
        assert_eq!(name(&[0x8086, 0x1002]), Some("h264_amf"));
        assert_eq!(name(&[0x1022]), Some("h264_amf"));
        assert_eq!(name(&[0x8086]), Some("h264_qsv"));
        assert_eq!(name(&[0x1414]), None, "carte inconnue : tout est essayé, comme avant");
        assert_eq!(name(&[]), None);
    }
}
