//! Capture audio (WASAPI) envoyée à FFmpeg par des tuyaux nommés.
//!
//! Chaque source écrit un flux continu de PCM 48 kHz stéréo float, cadencé sur l'horloge du PC :
//! si l'application (ex. Discord) n'est pas lancée ou se tait, on envoie du silence. Ainsi FFmpeg
//! reçoit toujours un flux régulier et le son reste synchronisé avec l'image.

use crate::{settings::AudioSource, util};
use anyhow::{Context, Result};
use serde::Serialize;
use std::{
    collections::VecDeque,
    fs::File,
    io::Write,
    os::windows::io::FromRawHandle,
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{Receiver, TryRecvError, channel},
    },
    thread,
    time::{Duration, Instant},
};
use wasapi::{AudioCaptureClient, AudioClient, DeviceEnumerator, Direction, SampleType, SessionState, StreamMode, WaveFormat};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, GetLastError, HANDLE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::PIPE_ACCESS_OUTBOUND,
    System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_NOWAIT, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE, PIPE_WAIT, SetNamedPipeHandleState,
    },
};

pub const RATE: u32 = 48_000;
const PACKET: Duration = Duration::from_millis(10);
const BYTES: usize = RATE as usize / 100 * 2 * 4; // 10 ms stéréo f32
/// Les fils audio vérifient leur source (appli lancée, jeu, sortie par défaut…) toutes les 2 s.
const CHECK: Duration = Duration::from_secs(2);

/// Messagerie privée ouverte ou fermée : regardé plus souvent, son son ne doit pas avoir le temps d'entrer.
const WATCH: Duration = Duration::from_millis(500);
/// Les deux captures tournent ensemble ce temps-là avant le passage de l'une à l'autre (la nouvelle se remplit).
const OVERLAP: Duration = Duration::from_millis(100);

/// Prochain contrôle des sources, sur une grille commune à tous les fils audio (toutes les 2 s depuis le premier
/// appel) : ils regardent la liste des processus au même moment et partagent la même photo
/// (`util::processes_cached`). Avant (audit de performances du 2026-12-20), chaque fil avait son propre rythme,
/// qui dérivait de quelques ms à chaque tour : ~3 photos de tous les processus toutes les 2 s pendant une partie.
fn next_check(now: Instant) -> Instant {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    grid_after(*EPOCH.get_or_init(Instant::now), now, CHECK)
}

/// Premier point de la grille `epoch + k × step` strictement après `now`.
fn grid_after(epoch: Instant, now: Instant, step: Duration) -> Instant {
    let step_ms = (step.as_millis() as u64).max(1);
    let since = now.saturating_duration_since(epoch).as_millis() as u64;
    epoch + Duration::from_millis((since / step_ms + 1) * step_ms)
}

#[derive(Clone, Debug, Serialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub default: bool,
}

/// Liste des sorties (input = false) ou des micros (input = true).
pub fn devices(input: bool) -> Vec<Device> {
    let run = move || -> Result<Vec<Device>> {
        let _ = wasapi::initialize_mta().ok();
        let enumerator = DeviceEnumerator::new()?;
        let direction = if input { Direction::Capture } else { Direction::Render };
        let default = enumerator.get_default_device(direction).and_then(|d| d.get_id()).unwrap_or_default();
        let collection = enumerator.get_device_collection(direction)?;
        let mut list = Vec::new();
        for i in 0..collection.get_nbr_devices()? {
            if let Ok(device) = collection.get_device_at_index(i)
                && let (Ok(id), Ok(name)) = (device.get_id(), device.get_friendlyname())
            {
                list.push(Device { default: id == default, id, name });
            }
        }
        Ok(list)
    };
    // COM doit être initialisé dans un fil dédié
    thread::spawn(run).join().ok().and_then(Result::ok).unwrap_or_default()
}

/// Son du micro choisi dans Rewind (vide = micro par défaut de Windows) en PCM mono 16 bits à `rate` Hz,
/// par paquets d'environ 20 ms (commande vocale : 16 kHz ; voix off du Studio : 48 kHz). S'arrête quand
/// `sink` renvoie false ou que `stop` passe à vrai. Micro ouvert en mode partagé : l'enregistrement continue à côté.
pub fn mic_stream(device: &str, rate: u32, stop: &AtomicBool, mut sink: impl FnMut(&[u8]) -> bool) -> Result<()> {
    let _ = wasapi::initialize_mta().ok();
    let enumerator = DeviceEnumerator::new()?;
    let dev = if device.is_empty() { enumerator.get_default_device(Direction::Capture)? } else { enumerator.get_device(device)? };
    let mut client = dev.get_iaudioclient()?;
    // Windows convertit lui-même vers mono 16 bits à la bonne fréquence (autoconvert)
    let format = WaveFormat::new(16, 16, SampleType::Int, rate as usize, 1, None);
    let mode = StreamMode::PollingShared { autoconvert: true, buffer_duration_hns: 2_000_000 };
    client.initialize_client(&format, Direction::Capture, mode, None)?;
    let packets = client.get_audiocaptureclient()?;
    client.start_stream()?;
    let mut queue: VecDeque<u8> = VecDeque::with_capacity(16_000);
    let mut out = Vec::with_capacity(1280);
    let result = (|| -> Result<()> {
        while !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(20));
            while packets.get_next_packet_size()?.unwrap_or_default() > 0 {
                packets.read_from_device_to_deque(&mut queue)?;
            }
            if queue.len() >= 640 {
                out.clear();
                out.extend(queue.drain(..queue.len() / 2 * 2));
                if !sink(&out) {
                    break;
                }
            }
        }
        Ok(())
    })();
    let _ = client.stop_stream();
    result
}

pub struct Pipe {
    pub name: String,
    pub label: String,
    /// "system", "mic" ou "app"
    pub kind: String,
    pub level: Arc<AtomicU32>,
    pub active: Arc<AtomicBool>,
}

pub struct Inputs {
    pub pipes: Vec<Pipe>,
    stop: Arc<AtomicBool>,
}

impl Inputs {
    pub fn start(sources: &[AudioSource], muted: Arc<AtomicBool>) -> Result<Self> {
        let mut inputs = Self { pipes: Vec::new(), stop: Arc::new(AtomicBool::new(false)) };
        let stamp = (util::now() * 1000.0) as u64;
        // « Son du PC » exclut ce qui a déjà sa propre piste (Discord, le jeu…),
        // sinon ce serait entendu deux fois dans le mixage.
        // Seulement les sources vraiment enregistrées (8 au plus) : une appli au-delà n'a pas de piste,
        // elle doit rester dans « Son du PC » (audit 0.4.12).
        let admitted: Vec<&AudioSource> = sources.iter().filter(|s| s.enabled).take(8).collect();
        let actives: Vec<Arc<AtomicBool>> = admitted.iter().map(|_| Arc::new(AtomicBool::new(false))).collect();
        let split = Split {
            apps: admitted.iter().zip(&actives).filter(|(s, _)| s.kind == "app").map(|(s, a)| (s.app.clone(), Arc::clone(a))).collect(),
            game_track: admitted.iter().any(|s| s.kind == "game"),
            game_live: Arc::new(AtomicU32::new(0)),
            private: Vec::new(),
        };
        for (index, source) in admitted.into_iter().enumerate() {
            let name = format!(r"\\.\pipe\rewind-audio-{stamp}-{index}");
            let path = util::wide(&name);
            let handle = unsafe {
                CreateNamedPipeW(
                    path.as_ptr(),
                    PIPE_ACCESS_OUTBOUND,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    1,
                    (BYTES * 8) as u32,
                    0,
                    0,
                    null(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error()).context("Création de la liaison audio");
            }
            let pipe = PipeHandle(handle as usize);
            let stop = Arc::clone(&inputs.stop);
            let muted = Arc::clone(&muted);
            let level = Arc::new(AtomicU32::new(0));
            let active = Arc::clone(&actives[index]);
            let (worker_level, worker_active) = (Arc::clone(&level), Arc::clone(&active));
            let src = source.clone();
            let split = split.clone();
            thread::Builder::new().name(format!("audio {}", source.label)).spawn(move || {
                if let Err(e) = pipe.run(&src, split, &stop, &muted, &worker_level, &worker_active) {
                    log::warn!("audio {} : {e:#}", src.label);
                }
            })?;
            inputs.pipes.push(Pipe { name, label: source.label.clone(), kind: source.kind.clone(), level, active });
        }
        Ok(inputs)
    }
}

impl Drop for Inputs {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Partage du son du PC entre les pistes (2026-11-24 : piste « Jeu » séparée de la musique, du navigateur…).
#[derive(Clone)]
struct Split {
    /// Applications qui ont leur propre piste (ex. Discord.exe), avec l'état de cette piste : une appli
    /// n'est retirée de « Son du PC » que si sa piste la capte vraiment (sinon son son serait perdu).
    apps: Vec<(String, Arc<AtomicBool>)>,
    /// Une piste « Jeu » est active
    game_track: bool,
    /// Jeu dont la piste « Jeu » reçoit vraiment le son (0 = aucun) : « Son du PC » ne l'enlève
    /// qu'à cette condition, pour ne jamais perdre le son du jeu si sa capture échoue.
    game_live: Arc<AtomicU32>,
    /// Processus qui font le son des messageries privées ouvertes (`util::private_pids`), jamais enregistrés.
    /// Tenu à jour par la piste « Son du PC » elle-même.
    private: Vec<u32>,
}

impl Split {
    /// Applications à piste propre dont la piste capte en ce moment.
    fn live_apps(&self) -> Vec<&str> {
        self.apps.iter().filter(|(_, a)| a.load(Ordering::Relaxed)).map(|(e, _)| e.as_str()).collect()
    }

    /// « Son du PC » en une seule capture : toute la sortie, sauf ce processus (messagerie privée ouverte, ou
    /// première application à piste propre).
    fn excluded(&self, source: &AudioSource) -> Option<u32> {
        if source.kind != "system" || !source.device.is_empty() {
            return None;
        }
        self.private.first().copied().or_else(|| self.live_apps().first().and_then(|a| util::root_process(a)))
    }

    /// Jeu à retirer de « Son du PC » (0 = aucun).
    fn game(&self) -> u32 {
        if self.game_track { self.game_live.load(Ordering::Relaxed) } else { 0 }
    }

    /// « Son du PC » doit-il être la somme des applis (sans le jeu ni les pistes propres) ? Oui dès que
    /// Windows ne sait pas faire l'exclusion en une capture : jeu capté, deux applis ou plus à écarter
    /// (pistes propres et messageries privées), ou sortie choisie à la main (la capture d'un périphérique précis ne sait rien exclure).
    fn others_for(&self, source: &AudioSource) -> Option<u32> {
        if source.kind != "system" {
            return None;
        }
        let apps = self.live_apps().len() + self.private.len();
        let game = self.game();
        (game != 0 || apps >= 2 || (!source.device.is_empty() && apps >= 1)).then_some(game)
    }

    /// Signature de l'état : quand elle change, la piste « Son du PC » se réorganise tout de suite.
    fn signature(&self) -> (u32, Vec<bool>) {
        (self.game(), self.apps.iter().map(|(_, a)| a.load(Ordering::Relaxed)).collect())
    }
}

struct PipeHandle(usize);

impl Drop for PipeHandle {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe { CloseHandle(self.0 as HANDLE) };
        }
    }
}

impl PipeHandle {
    fn run(
        mut self,
        source: &AudioSource,
        mut split: Split,
        stop: &AtomicBool,
        muted: &AtomicBool,
        level: &AtomicU32,
        active: &AtomicBool,
    ) -> Result<()> {
        let handle = self.0 as HANDLE;
        // Attendre que FFmpeg ouvre le tuyau
        loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let ok = unsafe { ConnectNamedPipe(handle, null_mut()) };
            let code = unsafe { GetLastError() };
            if ok != 0 || code == ERROR_PIPE_CONNECTED {
                break;
            }
            if code != ERROR_PIPE_LISTENING {
                return Err(std::io::Error::from_raw_os_error(code as i32).into());
            }
            thread::sleep(Duration::from_millis(5));
        }
        let mode = PIPE_WAIT;
        unsafe { SetNamedPipeHandleState(handle, &mode, null(), null()) };
        let mut output = unsafe { File::from_raw_handle(handle as _) };
        self.0 = 0;
        let _ = wasapi::initialize_mta().ok();
        let mut stream: Option<Stream> = None;
        let mut retry = Instant::now();
        let mut recheck = next_check(retry);
        let mut deadline = Instant::now();
        let mut packet = vec![0u8; BYTES];
        let is_mic = source.kind == "mic";
        let is_game = source.kind == "game";
        // Piste « Jeu » : le son du jeu a-t-il vraiment été reçu depuis l'ouverture ?
        let mut heard = false;
        let gain = source.volume as f32 / 100.0;
        let is_system = source.kind == "system";
        let mut sig = split.signature();
        let mut watch = Instant::now();
        let mut swap = Swap::None;
        let mut fade = vec![0u8; BYTES];
        while !stop.load(Ordering::Relaxed) {
            let now = Instant::now();
            // Jeu ou appli qui gagne / perd sa piste : « Son du PC » suit sans attendre 2 s
            if is_system {
                let s = split.signature();
                if s != sig {
                    sig = s;
                    recheck = now;
                    retry = now;
                }
            }
            // Messagerie privée ouverte, fermée ou relancée : la nouvelle capture s'ouvre à côté (sans arrêter
            // celle-ci) puis prend la suite, sans trou ni décalage.
            if is_system && now >= watch {
                watch = now + WATCH;
                let private = util::private_pids(&util::processes_within(WATCH / 2));
                if private != split.private {
                    log::info!("son du PC : {} messagerie(s) privée(s) à écarter", private.len());
                    split.private = private;
                    match &stream {
                        // Somme des applications : la liste suit, sans rien rouvrir
                        Some(Stream::Others(o)) if split.others_for(source) == Some(o.game) => recheck = now,
                        Some(_) => swap = Swap::open(source, &split),
                        None => retry = now,
                    }
                }
            }
            if let Swap::Opening(rx) = &swap {
                match rx.try_recv() {
                    Ok(Some(mut s)) => {
                        // Le son arrivé pendant l'ouverture ferait 30 à 40 ms de retard sur l'image
                        s.0.flush();
                        swap = Swap::Ready(s.0, now + OVERLAP);
                    }
                    Err(TryRecvError::Empty) => {}
                    // Ouverture impossible : plutôt du silence que le son d'une messagerie privée
                    _ => {
                        swap = Swap::None;
                        stream = None;
                        retry = now;
                    }
                }
            }
            if now >= recheck && matches!(swap, Swap::None) {
                recheck = next_check(now);
                if stream.as_mut().is_some_and(|c| !c.still_valid(source, &split)) {
                    stream = None;
                }
            }
            if stream.is_none() && now >= retry && matches!(swap, Swap::None) {
                retry = next_check(now);
                heard = false;
                stream = Stream::open(source, &split).unwrap_or_else(|e| {
                    log::debug!("source {} indisponible : {e:#}", source.label);
                    None
                });
            }
            active.store(stream.is_some(), Ordering::Relaxed);
            packet.fill(0);
            if let Some(c) = stream.as_mut()
                && c.read(&mut packet).is_err()
            {
                stream = None;
                packet.fill(0);
            }
            if let Swap::Ready(new, at) = &mut swap {
                fade.fill(0);
                let ok = new.read(&mut fade).is_ok();
                if !ok || now >= *at || stream.is_none() {
                    crossfade(&mut packet, &fade);
                    stream = match std::mem::replace(&mut swap, Swap::None) {
                        Swap::Ready(new, _) if ok => Some(new),
                        _ => None,
                    };
                    recheck = now;
                }
            }
            if is_game {
                if !heard && stream.is_some() && packet.iter().any(|b| *b != 0) {
                    heard = true;
                }
                let pid = match &stream {
                    Some(Stream::One(c)) if heard => c.pid,
                    _ => 0,
                };
                split.game_live.store(pid, Ordering::Relaxed);
            }
            let g = if is_mic && muted.load(Ordering::Relaxed) { 0.0 } else { gain };
            let mut peak = 0.0f32;
            for chunk in packet.chunks_exact_mut(4) {
                let v = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) * g;
                let v = if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 };
                peak = peak.max(v.abs());
                chunk.copy_from_slice(&v.to_le_bytes());
            }
            let old = f32::from_bits(level.load(Ordering::Relaxed));
            level.store((peak.max(old * 0.85)).to_bits(), Ordering::Relaxed);
            if let Err(e) = output.write_all(&packet) {
                // 109/232/233 : FFmpeg a fermé le tuyau (arrêt normal)
                if matches!(e.raw_os_error(), Some(109 | 232 | 233)) {
                    return Ok(());
                }
                return Err(e.into());
            }
            deadline += PACKET;
            if deadline + Duration::from_millis(200) < now {
                deadline = now;
            }
            thread::sleep(deadline.saturating_duration_since(Instant::now()));
        }
        if is_game {
            split.game_live.store(0, Ordering::Relaxed);
        }
        Ok(())
    }
}

/// Passage d'une capture à une autre, sans arrêter la première tant que la seconde n'est pas prête.
enum Swap {
    None,
    /// Ouverture en cours dans un fil à part (Windows peut y mettre plusieurs dizaines de ms)
    Opening(Receiver<Option<Handover>>),
    /// Ouverte : lue en même temps que l'ancienne jusqu'à cette heure
    Ready(Stream, Instant),
}

/// SAFETY : les objets WASAPI sont créés et utilisés dans des fils du même appartement COM (multifil) ; un seul fil
/// s'en sert à la fois, celui qui ouvre les donne à celui qui lit.
struct Handover(Stream);
unsafe impl Send for Handover {}

impl Swap {
    fn open(source: &AudioSource, split: &Split) -> Self {
        let (tx, rx) = channel();
        let (source, split) = (source.clone(), split.clone());
        let started = thread::Builder::new().name("audio bascule".into()).spawn(move || {
            let _ = wasapi::initialize_mta().ok();
            let stream = Stream::open(&source, &split).unwrap_or_else(|e| {
                log::warn!("son du PC sans la messagerie privée : {e:#}");
                None
            });
            let _ = tx.send(stream.map(Handover));
        });
        // Fil impossible à lancer : `rx` est déjà fermé, traité comme une ouverture ratée
        drop(started);
        Self::Opening(rx)
    }
}

/// Fondu de `packet` (ancienne capture) vers `new` sur la durée du paquet.
fn crossfade(packet: &mut [u8], new: &[u8]) {
    let n = (packet.len() / 8).max(1) as f32;
    for (i, (o, w)) in packet.chunks_exact_mut(4).zip(new.chunks_exact(4)).enumerate() {
        let k = (i / 2 + 1) as f32 / n;
        let v = f32::from_le_bytes([o[0], o[1], o[2], o[3]]) * (1.0 - k) + f32::from_le_bytes([w[0], w[1], w[2], w[3]]) * k;
        o.copy_from_slice(&v.to_le_bytes());
    }
}

/// Ce qu'une piste lit : une seule capture, ou (« Son du PC » quand le jeu a sa piste) la somme des
/// applications qui font du son, sauf le jeu et les applications à piste propre. Windows ne sait
/// exclure qu'UN processus par capture : impossible d'enlever à la fois le jeu et Discord autrement.
enum Stream {
    One(Capture),
    Others(Others),
    Guarded(Guarded),
}

impl Stream {
    fn open(source: &AudioSource, split: &Split) -> Result<Option<Self>> {
        match source.kind.as_str() {
            "game" => {
                let procs = util::processes_cached();
                let Some(pid) = util::game_pid(&procs) else { return Ok(None) };
                let c = Capture::loopback(pid, format!("g{pid}"))?;
                log::info!("piste Jeu : {}#{pid}", procs.iter().find(|p| p.pid == pid).map_or("?", |p| p.exe.as_str()));
                Ok(Some(Self::One(c)))
            }
            "system" if !split.private.is_empty() && !can_exclude() => Ok(Some(Self::Guarded(Guarded::open(source)?))),
            _ if split.others_for(source).is_some() => {
                let game = split.others_for(source).unwrap_or(0);
                let mut o = Others { game, device: source.device.clone(), parts: Vec::new(), last: Vec::new(), scratch: vec![0u8; BYTES] };
                o.refresh(&split.live_apps());
                Ok(Some(Self::Others(o)))
            }
            _ => Ok(Capture::open(source, split.excluded(source))?.map(Self::One)),
        }
    }

    fn still_valid(&mut self, source: &AudioSource, split: &Split) -> bool {
        let want = split.others_for(source);
        match self {
            Self::One(c) if source.kind == "game" => {
                let procs = util::processes_cached();
                util::game_pid(&procs) == Some(c.pid)
            }
            // Le jeu ou une 2e appli vient d'avoir sa piste : on passe à « tout sauf ces pistes »
            Self::One(_) if want.is_some() => false,
            Self::One(c) => c.still_valid(source, split.excluded(source)),
            Self::Guarded(g) => !split.private.is_empty() && g.capture.still_valid(source, None),
            Self::Others(o) => {
                if want != Some(o.game) {
                    return false;
                }
                o.refresh(&split.live_apps());
                true
            }
        }
    }

    fn read(&mut self, out: &mut [u8]) -> Result<()> {
        match self {
            Self::One(c) => c.read(out),
            Self::Others(o) => o.read(out),
            Self::Guarded(g) => g.read(out),
        }
    }

    /// Jette ce qui attend déjà (sauf 10 ms), pour repartir au plus près du direct.
    fn flush(&mut self) {
        match self {
            Self::One(c) => c.flush(),
            Self::Others(o) => o.parts.iter_mut().for_each(Capture::flush),
            Self::Guarded(g) => g.capture.flush(),
        }
    }
}

/// Windows sait-il capter le son par processus ? Non avant Windows 10 2004 : rien ne peut alors être retiré.
fn can_exclude() -> bool {
    static YES: AtomicBool = AtomicBool::new(false);
    if cfg!(debug_assertions) && std::env::var_os("REWIND_TEST_NO_EXCLUDE").is_some() {
        return false;
    }
    if !YES.load(Ordering::Relaxed) && Capture::loopback(std::process::id(), String::new()).is_ok() {
        YES.store(true, Ordering::Relaxed);
    }
    YES.load(Ordering::Relaxed)
}

/// Repli des Windows qui ne savent rien exclure : toute la sortie, coupée tant qu'une messagerie privée joue.
struct Guarded {
    capture: Capture,
    device: String,
    check: Instant,
    playing: bool,
}

impl Guarded {
    fn open(source: &AudioSource) -> Result<Self> {
        let capture = Capture::open(source, None)?.context("sortie introuvable")?;
        Ok(Self { capture, device: source.device.clone(), check: Instant::now(), playing: true })
    }

    fn read(&mut self, out: &mut [u8]) -> Result<()> {
        let now = Instant::now();
        if now >= self.check {
            self.check = now + Duration::from_millis(50);
            let procs = util::processes_cached();
            let private = util::private_pids(&procs);
            // Sessions illisibles, ou processus trop récent pour être connu : dans le doute, coupé
            self.playing = session_list(&self.device, true).is_none_or(|sessions| {
                sessions.iter().any(|s| {
                    !procs.iter().any(|p| p.pid == *s) || private.contains(s) || ancestors(&procs, *s).iter().any(|a| private.contains(a))
                })
            });
        }
        self.capture.read(out)?;
        if self.playing {
            out.fill(0);
        }
        Ok(())
    }
}

/// Somme des applications qui font du son, sauf le jeu et les applications à piste propre.
struct Others {
    /// Jeu exclu (0 = aucun)
    game: u32,
    /// Sortie choisie (vide = sortie par défaut de Windows) : ses sessions donnent la liste des applis
    device: String,
    parts: Vec<Capture>,
    /// Dernière liste d'applications captées (journal quand elle change)
    last: Vec<u32>,
    scratch: Vec<u8>,
}

impl Others {
    /// Met à jour la liste des applications captées (toutes les 2 s) sans couper les autres.
    fn refresh(&mut self, apps: &[&str]) {
        // Liste des sessions illisible (sortie débranchée, erreur passagère) : on garde ce qui est capté
        let Some(sessions) = session_pids(&self.device) else { return };
        let procs = util::processes_cached();
        let mut excluded = util::private_pids(&procs);
        excluded.extend((self.game != 0).then_some(self.game));
        for a in apps {
            if let Some(pid) = root_of(&procs, a) {
                excluded.push(pid);
            }
        }
        let want = pick_others(&procs, &sessions, &excluded);
        if want != self.last {
            let name = |pid: &u32| procs.iter().find(|p| p.pid == *pid).map_or_else(|| pid.to_string(), |p| format!("{}#{pid}", p.exe));
            log::info!(
                "son du PC sans le jeu ni les pistes propres (jeu : {}) : {} (sessions : {})",
                if self.game == 0 { "aucun".to_string() } else { name(&self.game) },
                want.iter().map(name).collect::<Vec<_>>().join(", "),
                sessions.iter().map(name).collect::<Vec<_>>().join(", ")
            );
            self.last = want.clone();
        }
        self.parts.retain(|c| want.contains(&c.pid));
        for pid in want {
            if self.parts.len() >= 24 {
                break;
            }
            if self.parts.iter().any(|c| c.pid == pid) {
                continue;
            }
            match Capture::loopback(pid, pid.to_string()) {
                Ok(c) => self.parts.push(c),
                Err(e) => log::debug!("son de l'application {pid} indisponible : {e:#}"),
            }
        }
    }

    fn read(&mut self, out: &mut [u8]) -> Result<()> {
        let mut i = 0;
        while i < self.parts.len() {
            self.scratch.fill(0);
            if self.parts[i].read(&mut self.scratch).is_err() {
                self.parts.swap_remove(i);
                continue;
            }
            for (o, s) in out.chunks_exact_mut(4).zip(self.scratch.chunks_exact(4)) {
                let v = f32::from_le_bytes([o[0], o[1], o[2], o[3]]) + f32::from_le_bytes([s[0], s[1], s[2], s[3]]);
                o.copy_from_slice(&v.to_le_bytes());
            }
            i += 1;
        }
        Ok(())
    }
}

/// Processus qui ont une session son sur la sortie (Chrome, Spotify, Discord, le jeu…). `device` vide =
/// sortie par défaut. None si Windows ne répond pas.
fn session_pids(device: &str) -> Option<Vec<u32>> {
    session_list(device, false)
}

/// Comme `session_pids` ; `active` : seulement ceux qui jouent en ce moment.
fn session_list(device: &str, active: bool) -> Option<Vec<u32>> {
    let run = || -> Result<Vec<u32>> {
        let e = DeviceEnumerator::new()?;
        let device = if device.is_empty() { e.get_default_device(Direction::Render)? } else { e.get_device(device)? };
        let list = device.get_iaudiosessionmanager()?.get_audiosessionenumerator()?;
        let mut pids = Vec::new();
        for i in 0..list.get_count()? {
            if let Ok(session) = list.get_session(i)
                && let Ok(pid) = session.get_process_id()
                && pid != 0
                && (!active || matches!(session.get_state(), Ok(SessionState::Active)))
                && !pids.contains(&pid)
            {
                pids.push(pid);
            }
        }
        Ok(pids)
    };
    run().ok()
}

/// Premier processus de l'arbre d'une application (comme `util::root_process`, sur une liste déjà lue).
fn root_of(procs: &[util::ProcessInfo], exe: &str) -> Option<u32> {
    let exe = exe.to_ascii_lowercase();
    let exe = if exe.ends_with(".exe") { exe } else { format!("{exe}.exe") };
    let matching: Vec<&util::ProcessInfo> = procs.iter().filter(|p| p.exe.to_ascii_lowercase() == exe).collect();
    matching.iter().find(|p| !matching.iter().any(|q| q.pid == p.parent)).or(matching.first()).map(|p| p.pid)
}

/// Processus de la piste d'une application. Jamais une messagerie privée, même visée par son WebView2.
fn app_pid(exe: &str) -> Option<u32> {
    if util::is_private_app(exe) {
        return None;
    }
    let pid = util::root_process(exe)?;
    (!util::private_pids(&util::processes_cached()).contains(&pid)).then_some(pid)
}

/// Parents d'un processus (au plus 64, sans boucle).
fn ancestors(procs: &[util::ProcessInfo], pid: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let mut cur = pid;
    while out.len() < 64 {
        let Some(p) = procs.iter().find(|p| p.pid == cur) else { break };
        if p.parent == 0 || p.parent == cur || out.contains(&p.parent) || p.parent == pid {
            break;
        }
        out.push(p.parent);
        cur = p.parent;
    }
    out
}

/// Applications à capter pour « tout sauf le jeu et les pistes propres » : chaque processus qui a une
/// session son, sauf ceux dans l'arbre d'un exclu, et sauf ceux dont l'arbre CONTIENT un exclu
/// (Steam a une session et lance le jeu : capter son arbre doublerait le jeu). Un processus dont un
/// parent est déjà capté est couvert par l'arbre de ce parent.
fn pick_others(procs: &[util::ProcessInfo], sessions: &[u32], excluded: &[u32]) -> Vec<u32> {
    let candidates: Vec<u32> = sessions
        .iter()
        .copied()
        .filter(|s| procs.iter().any(|p| p.pid == *s))
        .filter(|s| !excluded.contains(s) && !ancestors(procs, *s).iter().any(|a| excluded.contains(a)))
        .filter(|s| !excluded.iter().any(|e| ancestors(procs, *e).contains(s)))
        .collect();
    candidates.iter().copied().filter(|c| !ancestors(procs, *c).iter().any(|a| candidates.contains(a))).collect()
}

struct Capture {
    client: AudioClient,
    packets: AudioCaptureClient,
    queue: VecDeque<u8>,
    key: String,
    /// Processus capté (capture d'application), 0 pour un périphérique
    pid: u32,
}

impl Capture {
    /// Son d'un processus et de ses enfants seulement.
    fn loopback(pid: u32, key: String) -> Result<Self> {
        let client = AudioClient::new_application_loopback_client(pid, true)?;
        Self::start(client, key, pid)
    }

    fn start(mut client: AudioClient, key: String, pid: u32) -> Result<Self> {
        let format = WaveFormat::new(32, 32, SampleType::Float, RATE as usize, 2, None);
        let mode = StreamMode::PollingShared { autoconvert: true, buffer_duration_hns: 1_000_000 };
        client.initialize_client(&format, Direction::Capture, mode, None)?;
        let packets = client.get_audiocaptureclient()?;
        client.start_stream()?;
        Ok(Self { client, packets, queue: VecDeque::with_capacity(BYTES * 8), key, pid })
    }

    /// `exclude` : processus retiré de « Son du PC » (voir `Split::excluded`).
    fn open(source: &AudioSource, exclude: Option<u32>) -> Result<Option<Self>> {
        let (client, key, pid) = match source.kind.as_str() {
            "system" if exclude.is_some() => {
                let pid = exclude.unwrap_or_default();
                (AudioClient::new_application_loopback_client(pid, false)?, format!("x{pid}"), 0)
            }
            "app" => {
                let Some(pid) = app_pid(&source.app) else { return Ok(None) };
                (AudioClient::new_application_loopback_client(pid, true)?, pid.to_string(), pid)
            }
            kind => {
                let direction = if kind == "mic" { Direction::Capture } else { Direction::Render };
                let enumerator = DeviceEnumerator::new()?;
                let device = if source.device.is_empty() {
                    enumerator.get_default_device(direction)?
                } else {
                    enumerator.get_device(&source.device)?
                };
                (device.get_iaudioclient()?, device.get_id()?, 0)
            }
        };
        Ok(Some(Self::start(client, key, pid)?))
    }

    fn still_valid(&self, source: &AudioSource, exclude: Option<u32>) -> bool {
        // Capture « sauf X » alors que X n'est plus à retirer : sa clé n'est jamais un périphérique, donc rouverte
        if source.kind == "system"
            && let Some(pid) = exclude
        {
            return self.key == format!("x{pid}");
        }
        match source.kind.as_str() {
            "app" => app_pid(&source.app).is_some_and(|pid| pid.to_string() == self.key),
            kind if source.device.is_empty() => {
                let direction = if kind == "mic" { Direction::Capture } else { Direction::Render };
                DeviceEnumerator::new()
                    .and_then(|e| e.get_default_device(direction))
                    .and_then(|d| d.get_id())
                    .is_ok_and(|id| id == self.key)
            }
            _ => true,
        }
    }

    fn flush(&mut self) {
        while self.packets.get_next_packet_size().is_ok_and(|n| n.unwrap_or_default() > 0) {
            if self.packets.read_from_device_to_deque(&mut self.queue).is_err() {
                break;
            }
        }
        // 10 ms de réserve, pour ne pas manquer de son au premier retard de Windows
        self.queue.drain(..self.queue.len().saturating_sub(BYTES) / 8 * 8);
    }

    fn read(&mut self, out: &mut [u8]) -> Result<()> {
        while self.packets.get_next_packet_size()?.unwrap_or_default() > 0 {
            self.packets.read_from_device_to_deque(&mut self.queue)?;
        }
        // Si on a trop de retard (horloges différentes), on jette l'excédent
        // File courte (latence 10-30 ms) : au-delà, on jette le plus ancien pour rester calé sur l'image
        if self.queue.len() > BYTES * 3 {
            let excess = (self.queue.len() - BYTES) / 8 * 8;
            self.queue.drain(..excess);
        }
        let n = self.queue.len().min(out.len()) / 8 * 8;
        for (b, s) in out.iter_mut().zip(self.queue.drain(..n)) {
            *b = s;
        }
        Ok(())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.client.stop_stream();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, parent: u32, exe: &str) -> util::ProcessInfo {
        util::ProcessInfo { pid, parent, exe: exe.into() }
    }

    /// « Son du PC » quand le jeu a sa piste : jamais le jeu ni Discord, jamais deux fois la même appli.
    #[test]
    fn autres_sons_sans_le_jeu_ni_discord() {
        let procs = vec![
            p(4, 1, "explorer.exe"),
            p(10, 4, "steam.exe"),
            p(11, 10, "steamwebhelper.exe"),
            p(20, 10, "cs2.exe"),
            p(30, 4, "chrome.exe"),
            p(31, 30, "chrome.exe"),
            p(40, 4, "Discord.exe"),
            p(41, 40, "Discord.exe"),
            p(50, 4, "Spotify.exe"),
        ];
        let discord = root_of(&procs, "discord").unwrap();
        assert_eq!(discord, 40);
        // sessions : Steam lui-même, son navigateur, le jeu, Chrome (parent ET enfant), Discord, Spotify
        let got = pick_others(&procs, &[10, 11, 20, 30, 31, 41, 50], &[20, discord]);
        // Steam a lancé le jeu : son arbre est écarté (le jeu serait doublé), mais son navigateur reste
        assert!(!got.contains(&10) && !got.contains(&20), "{got:?}");
        assert!(got.contains(&11), "{got:?}");
        // Chrome une seule fois (l'arbre du parent couvre l'enfant)
        assert!(got.contains(&30) && !got.contains(&31), "{got:?}");
        assert!(!got.contains(&41), "Discord a sa piste : {got:?}");
        assert!(got.contains(&50), "{got:?}");
    }

    /// Messagerie privée : retirée de « Son du PC » avec tout l'arbre de son WebView2, sans toucher au reste.
    #[test]
    fn messagerie_privee_jamais_dans_le_son_du_pc() {
        let procs = vec![
            p(4, 1, "explorer.exe"),
            p(20, 4, "cs2.exe"),
            p(30, 4, "chrome.exe"),
            p(50, 4, "declined.exe"),
            p(51, 50, "msedgewebview2.exe"),
            p(52, 51, "msedgewebview2.exe"),
            p(60, 4, "autre.exe"),
            p(61, 60, "msedgewebview2.exe"),
        ];
        let mut excluded = util::private_pids(&procs);
        excluded.push(20);
        assert_eq!(pick_others(&procs, &[20, 30, 52, 61], &excluded), vec![30, 61]);

        let split = |private: &[u32], discord: bool| Split {
            apps: vec![("Discord.exe".into(), Arc::new(AtomicBool::new(discord)))],
            game_track: true,
            game_live: Arc::new(AtomicU32::new(0)),
            private: private.to_vec(),
        };
        let pc = AudioSource::default();
        let chosen = AudioSource { device: "casque".into(), ..Default::default() };
        // Fermée : rien ne change
        assert_eq!((split(&[], false).others_for(&pc), split(&[], false).excluded(&pc)), (None, None));
        // Seule à écarter : une capture « tout sauf elle »
        assert_eq!((split(&[51], false).others_for(&pc), split(&[51], false).excluded(&pc)), (None, Some(51)));
        // Avec Discord, ou sur une sortie choisie à la main : somme des autres applications
        assert_eq!(split(&[51], true).others_for(&pc), Some(0));
        assert_eq!(split(&[51], false).others_for(&chosen), Some(0));
        // Le micro ne change jamais
        let mic = AudioSource { kind: "mic".into(), ..Default::default() };
        assert_eq!((split(&[51], false).others_for(&mic), split(&[51], false).excluded(&mic)), (None, None));
    }

    /// Fondu : part de l'ancienne capture, arrive pile sur la nouvelle.
    #[test]
    fn fondu_entre_deux_captures() {
        let flat = |v: f32| v.to_le_bytes().repeat(BYTES / 4);
        let mut packet = flat(1.0);
        crossfade(&mut packet, &flat(-1.0));
        let at = |i: usize| f32::from_le_bytes(packet[i * 4..i * 4 + 4].try_into().unwrap());
        assert!(at(0) > 0.99 && at(0) == at(1), "gauche et droite ensemble");
        assert_eq!(at(BYTES / 4 - 1), -1.0);
    }

    /// Contrôles des sources calés sur une grille commune : deux fils décalés visent le même instant.
    #[test]
    fn controles_sur_une_grille_commune() {
        let e = Instant::now();
        let ms = Duration::from_millis;
        assert_eq!(grid_after(e, e, CHECK), e + CHECK);
        assert_eq!(grid_after(e, e + ms(1999), CHECK), e + CHECK);
        assert_eq!(grid_after(e, e + ms(2000), CHECK), e + ms(4000), "toujours strictement après");
        assert_eq!(grid_after(e, e + ms(4003), CHECK), grid_after(e, e + ms(5990), CHECK));
        let _ = next_check(Instant::now()); // grille commune fixée au premier appel
        let t = Instant::now();
        assert!(next_check(t) > t && next_check(t) <= t + CHECK);
    }
}
