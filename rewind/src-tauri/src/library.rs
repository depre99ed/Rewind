//! Bibliothèque : index des clips et captures (`%LOCALAPPDATA%\Rewind\library.json`).

use crate::{ffmpeg, util};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Marker {
    /// Position dans le clip (secondes)
    pub time: f64,
    /// kill, headshot, onetap, ace, manual…
    pub kind: String,
    pub label: String,
}

impl Default for Marker {
    fn default() -> Self {
        Self { time: 0.0, kind: "manual".into(), label: String::new() }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct Clip {
    pub id: String,
    pub path: String,
    pub thumb: String,
    pub title: String,
    pub game: String,
    pub created: f64,
    pub duration: f64,
    pub size: u64,
    /// manual, auto, edit, screenshot
    pub kind: String,
    pub markers: Vec<Marker>,
    pub favorite: bool,
    pub tags: Vec<String>,
}

pub struct Library {
    pub clips: Vec<Clip>,
}

/// Taille des lots du fil `fill_missing_later` : chaque lot est reporté dans l'index (et l'interface
/// prévenue) sans attendre la fin d'un gros import.
const FILL_LOT: usize = 50;

/// Résultat d'un parcours du dossier des clips.
struct Walk {
    /// Fichiers rencontrés, chemins en minuscules (même forme que l'index des chemins connus) : clips déjà
    /// dans l'index, retrouvés après un déplacement ou ajoutés. Ils existent : inutile de rouvrir leur fichier.
    seen: HashSet<String>,
    /// L'index a changé (clip ajouté, ou retrouvé à un nouvel emplacement)
    changed: bool,
}

fn index_path() -> PathBuf {
    util::data_dir().join("library.json")
}

/// Copie de secours : la version précédente de library.json, relue s'il est absent, abîmé ou illisible.
fn backup_path(index: &Path) -> PathBuf {
    index.with_extension("json.bak")
}

/// library.json n'a pas pu être lu ni mis de côté au démarrage : il ne doit pas être écrasé, `save` refuse
/// d'écrire jusqu'au prochain lancement (qui le relira).
static INDEX_HOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Le library.json du disque a été lu ou écrit sans erreur par Rewind : il peut devenir la copie de secours à
/// la prochaine écriture (jamais un fichier abîmé ou illisible ne remplace une bonne copie de secours).
static INDEX_GOOD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// L'index n'a pas pu être lu au démarrage et il est gardé tel quel jusqu'au prochain lancement (voir
/// `open_index`) : rien ne doit alors modifier un fichier de clip d'une façon que l'index ne retiendrait pas.
pub fn index_held() -> bool {
    #[cfg(test)]
    if HELD_IN_THIS_TEST.with(|h| h.get()) {
        return true;
    }
    INDEX_HOLD.load(std::sync::atomic::Ordering::SeqCst)
}

// Tests : index « gardé tel quel » pour le seul fil du test (les autres tests, en parallèle, écrivent l'index)
#[cfg(test)]
thread_local! {
    static HELD_IN_THIS_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub fn hold_in_this_test(on: bool) {
    HELD_IN_THIS_TEST.with(|h| h.set(on));
}

/// Refus des actions qui modifient un fichier de clip pendant ce temps (renommer, raccourcir).
pub const INDEX_HELD: &str = "La bibliothèque n'a pas pu être lue au démarrage (library.json, gardé tel quel) : renommer ou raccourcir un clip est impossible jusqu'au prochain lancement de Rewind, pour ne perdre ni favoris ni repères";

/// Index lu au démarrage.
struct Opened {
    clips: Vec<Clip>,
    /// À écrire (absent, repris de la copie de secours ou reconstruit après une mise de côté)
    dirty: bool,
    /// Fichier présent mais ni lisible ni mis de côté : ne jamais l'écraser pendant cette session
    hold: bool,
    /// library.json lu sans erreur (voir `INDEX_GOOD`)
    good: bool,
}

/// Lit l'index sans jamais perdre l'ancien (audit du 2026-12-20). Avant, toute erreur de lecture (fichier
/// verrouillé un instant par un antivirus, une sauvegarde…) valait « pas d'index » : reconstruit avec de
/// nouveaux identifiants puis écrit par-dessus l'ancien (favoris, collections et repères perdus).
/// - absent : la copie de secours si elle existe, sinon premier lancement, index vide ;
/// - autre erreur : `tries` essais espacés de `pause` ; toujours illisible, il est mis de côté
///   (library.illisible-<date>.json) ou, si même ça échoue, gardé tel quel sans rien écrire jusqu'au
///   prochain lancement ;
/// - lu mais abîmé (vide, rempli de zéros après une coupure de courant, pas du JSON valide) : règle d'avant,
///   mis de côté (library.abime-<date>.json) ; si le renommage échoue, une copie de ce qui a été lu est
///   gardée, et si même ça échoue, rien n'est écrit pendant cette session.
/// Dans les deux derniers cas, la bibliothèque est reprise de la copie de secours (library.json.bak, la
/// version d'avant), sinon reconstruite depuis le dossier des clips.
fn open_index(path: &Path, tries: u32, pause: std::time::Duration) -> Opened {
    let from_backup = |dirty: bool, hold: bool| {
        let bak = backup_path(path);
        let clips = match std::fs::read(&bak).map(|b| serde_json::from_slice::<Vec<Clip>>(&b)) {
            Ok(Ok(clips)) => {
                log::warn!("bibliothèque reprise de la copie de secours {} ({} éléments)", bak.display(), clips.len());
                clips
            }
            Ok(Err(e)) => {
                log::warn!("copie de secours de la bibliothèque abîmée ({e}) : reconstruite depuis le dossier");
                Vec::new()
            }
            // Pas de copie de secours (premier lancement)
            Err(_) => Vec::new(),
        };
        Opened { clips, dirty, hold, good: false }
    };
    let mut last = None;
    for attempt in 0..tries.max(1) {
        match std::fs::read(path) {
            Ok(bytes) => {
                return match serde_json::from_slice::<Vec<Clip>>(&bytes) {
                    Ok(clips) => Opened { clips, dirty: false, hold: false, good: true },
                    Err(e) => {
                        log::warn!("index de la bibliothèque abîmé ({e})");
                        let kept = set_aside(path, "abime", Some(&bytes));
                        from_backup(kept, !kept)
                    }
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return from_backup(true, false),
            Err(e) => {
                last = Some(e);
                if attempt + 1 < tries {
                    std::thread::sleep(pause);
                }
            }
        }
    }
    let e = last.map(|e| e.to_string()).unwrap_or_default();
    log::warn!("index de la bibliothèque illisible ({e}) après {tries} essais");
    let kept = set_aside(path, "illisible", None);
    from_backup(kept, !kept)
}

/// Écrit l'index sans jamais laisser un library.json vide ou à moitié écrit (audit du 2026-12-20) : fichier
/// temporaire mis sur le disque (`sync_all`) avant de remplacer l'index ; avant, une coupure de courant juste
/// après un clip pouvait laisser un library.json vide ou rempli de zéros. `keep_previous` : la version
/// actuelle (bonne) devient d'abord la copie de secours library.json.bak.
fn write_index(path: &Path, clips: &[Clip], keep_previous: bool) -> Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("json.tmp");
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(&serde_json::to_vec(clips)?)?;
    file.sync_all()?;
    drop(file);
    if keep_previous {
        // Échec possible (copie de secours ouverte ailleurs) : l'index est écrit quand même, l'ancienne copie reste
        let _ = std::fs::rename(path, backup_path(path));
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Met l'index de côté sous un nom libre (`library.<raison>-<date>.json`), jamais effacé : renommé ou, si le
/// renommage échoue, recopié depuis `bytes` (ce qui a été lu). Renvoie false si aucune copie n'a pu être
/// gardée : l'ancien ne doit alors pas être écrasé.
fn set_aside(path: &Path, why: &str, bytes: Option<&[u8]>) -> bool {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let mut aside = path.with_extension(format!("{why}-{stamp}.json"));
    let mut n = 2;
    while aside.exists() {
        aside = path.with_extension(format!("{why}-{stamp}-{n}.json"));
        n += 1;
    }
    let kept = std::fs::rename(path, &aside).is_ok()
        || bytes.is_some_and(|b| {
            use std::io::Write;
            std::fs::OpenOptions::new().write(true).create_new(true).open(&aside).and_then(|mut f| f.write_all(b)).is_ok()
        });
    if kept {
        log::warn!("ancien index gardé dans {}", aside.display());
    } else {
        log::error!("index de la bibliothèque impossible à mettre de côté : gardé tel quel, rien ne sera écrit avant le prochain lancement");
    }
    kept
}

pub fn thumbs_dir() -> PathBuf {
    let dir = util::data_dir().join("thumbs");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn new_id() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    format!("{:x}{:03x}", (util::now() * 1000.0) as u64, COUNTER.fetch_add(1, Ordering::Relaxed) % 4096)
}

/// `c` est-il le clip `path` qui a changé de dossier ? Son ancien fichier n'existe plus, même nom, même taille.
fn moved_here(c: &Clip, path: &Path, size: u64) -> bool {
    let same_name = Path::new(&c.path)
        .file_name()
        .zip(path.file_name())
        .is_some_and(|(a, b)| a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()));
    same_name && (c.size == 0 || size == 0 || c.size == size) && !Path::new(&c.path).is_file()
}

/// Le disque (ou le partage réseau) qui contient ce chemin est-il là ?
fn drive_available(path: &Path) -> bool {
    use std::path::Component;
    let mut root = PathBuf::new();
    for c in path.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => root.push(c.as_os_str()),
            _ => break,
        }
    }
    root.as_os_str().is_empty() || root.exists()
}

/// `path` est-il dans `folder` (ou un de ses sous-dossiers) ? Sans tenir compte des majuscules ni des
/// séparateurs, comme Windows.
fn inside(path: &Path, folder: &Path) -> bool {
    let key = |c: std::path::Component| c.as_os_str().to_string_lossy().to_lowercase();
    let mut parts = path.components();
    folder.components().next().is_some() && folder.components().all(|f| parts.next().is_some_and(|p| key(p) == key(f)))
}

/// Fiches introuvables à partir desquelles on parle de disparition en masse dans un même dossier.
const VANISHED_MIN: usize = 10;

/// Fiches dont le fichier manque et qui ont disparu ensemble, groupées par dossier (audit du 2026-12-20).
/// Un dossier des clips renommé ou déplacé est vite recréé par le clip suivant (F8, clip auto CS2, capture) :
/// au démarrage d'après il existe de nouveau, et toutes les anciennes fiches semblaient supprimées.
/// Groupes : le dossier des clips (sous-dossiers compris : un renommage à l'intérieur est déjà retrouvé par
/// le parcours), et chaque dossier situé ailleurs (anciens emplacements, où le parcours ne passe pas).
/// Disparition en masse dans un groupe : au moins 10 fiches introuvables, ET soit plus de la moitié des
/// fiches du groupe, soit un dossier créé après toutes ces fiches (2 s de marge). Un fichier ne peut pas être
/// plus ancien que le dossier où il a été enregistré : le dossier a donc été recréé, même si plus de nouveaux
/// clips que d'anciens ont été faits depuis. Une suppression de quelques clips par l'Explorateur reste en
/// dessous de ces seuils : ses fiches partent comme avant.
fn vanished_together(clips: &[Clip], missing: &[bool], clip_folder: &Path, created_at: &dyn Fn(&Path) -> Option<f64>) -> Vec<(PathBuf, Vec<usize>)> {
    // (dossier, nombre de fiches, fiches introuvables)
    let mut groups: Vec<(PathBuf, usize, Vec<usize>)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for (i, c) in clips.iter().enumerate() {
        let p = Path::new(&c.path);
        let folder = if inside(p, clip_folder) {
            clip_folder.to_path_buf()
        } else {
            match p.parent() {
                Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
                _ => continue,
            }
        };
        let g = *index.entry(folder.to_string_lossy().to_lowercase()).or_insert_with(|| {
            groups.push((folder, 0, Vec::new()));
            groups.len() - 1
        });
        groups[g].1 += 1;
        if missing[i] {
            groups[g].2.push(i);
        }
    }
    groups
        .into_iter()
        .filter(|(folder, total, gone)| {
            if gone.len() < VANISHED_MIN {
                return false;
            }
            if gone.len() * 2 > *total {
                return true;
            }
            let newest = gone.iter().map(|&i| clips[i].created).fold(f64::NEG_INFINITY, f64::max);
            newest.is_finite() && created_at(folder).is_some_and(|t| t > newest + 2.0)
        })
        .map(|(folder, _, gone)| (folder, gone))
        .collect()
}

/// Date de création d'un dossier, en secondes depuis 1970 (comme `Clip::created`).
fn dir_created(dir: &Path) -> Option<f64> {
    std::fs::metadata(dir).ok()?.created().ok()?.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs_f64())
}

/// Nom de collection propre : espaces réduits, 40 caractères au plus (vide = refusé).
pub fn collection_name(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(40).collect()
}

impl Library {
    /// Toutes les collections existantes (orthographe d'origine), triées.
    pub fn collections(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for t in self.clips.iter().flat_map(|c| c.tags.iter()) {
            if !out.iter().any(|o| o.eq_ignore_ascii_case(t)) {
                out.push(t.clone());
            }
        }
        out.sort_by_key(|a| a.to_lowercase());
        out
    }

    /// Ajoute (ou retire) plusieurs clips d'une collection en une fois. « Edit » et « edit » sont la même
    /// collection : l'orthographe déjà utilisée est gardée. Renvoie les clips modifiés (à enregistrer avec `save`).
    pub fn set_collection(&mut self, ids: &[String], name: &str, add: bool) -> Result<Vec<Clip>> {
        let wanted = collection_name(name);
        if wanted.is_empty() {
            bail!("Nom de collection vide");
        }
        let name = self.collections().into_iter().find(|c| c.eq_ignore_ascii_case(&wanted)).unwrap_or(wanted);
        let mut changed = Vec::new();
        for id in ids {
            let Some(c) = self.get_mut(id) else { continue };
            let has = c.tags.iter().any(|t| t.eq_ignore_ascii_case(&name));
            if add && !has {
                c.tags.push(name.clone());
            } else if !add && has {
                c.tags.retain(|t| !t.eq_ignore_ascii_case(&name));
            } else {
                continue;
            }
            changed.push(c.clone());
        }
        Ok(changed)
    }

    /// Renomme une collection sur tous ses clips (fusionne si le nouveau nom existe déjà).
    pub fn rename_collection(&mut self, old: &str, new: &str) -> Result<Vec<Clip>> {
        let new = collection_name(new);
        if new.is_empty() {
            bail!("Nom de collection vide");
        }
        let new = self.collections().into_iter().find(|c| c.eq_ignore_ascii_case(&new) && !c.eq_ignore_ascii_case(old)).unwrap_or(new);
        let mut changed = Vec::new();
        for c in self.clips.iter_mut() {
            if !c.tags.iter().any(|t| t.eq_ignore_ascii_case(old)) {
                continue;
            }
            c.tags.retain(|t| !t.eq_ignore_ascii_case(old) && !t.eq_ignore_ascii_case(&new));
            c.tags.push(new.clone());
            changed.push(c.clone());
        }
        Ok(changed)
    }

    /// Supprime une collection (les clips restent, seule l'étiquette part).
    pub fn delete_collection(&mut self, name: &str) -> Vec<Clip> {
        let mut changed = Vec::new();
        for c in self.clips.iter_mut() {
            if c.tags.iter().any(|t| t.eq_ignore_ascii_case(name)) {
                c.tags.retain(|t| !t.eq_ignore_ascii_case(name));
                changed.push(c.clone());
            }
        }
        changed
    }

    pub fn load(clip_folder: &Path) -> Self {
        let opened = open_index(&index_path(), 8, std::time::Duration::from_millis(200));
        if opened.hold {
            INDEX_HOLD.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        INDEX_GOOD.store(opened.good, std::sync::atomic::Ordering::SeqCst);
        let mut lib = Self { clips: opened.clips };
        let dirty = opened.dirty | lib.check_folder(clip_folder);
        // library.json réécrit seulement s'il a changé (audit de performances du 2026-12-20 : avant, à
        // chaque démarrage) ; jamais tant qu'il est gardé de côté (`INDEX_HOLD`)
        if dirty && !opened.hold {
            let _ = lib.save();
        }
        lib
    }

    /// Au démarrage : retrouve les clips déplacés, ajoute les fichiers nouveaux, oublie les disparus et
    /// trie. Renvoie true si l'index a changé (à réécrire).
    fn check_folder(&mut self, clip_folder: &Path) -> bool {
        // D'abord retrouver les clips déplacés (dossier changé, fichiers copiés ailleurs) : ils gardent leur
        // identifiant, leurs repères de kills et leurs touches. Ensuite seulement on oublie les fichiers disparus.
        // Sans FFprobe au démarrage (audit 0.4.12) : les durées manquantes sont calculées juste après par
        // le fil des miniatures, l'enregistrement démarre sans attendre un FFprobe par fichier découvert.
        let walk = self.walk(clip_folder, false);
        let mut dirty = walk.changed;
        // Un disque absent (clé, disque externe pas encore monté) ne doit pas effacer ses clips de l'index :
        // ils perdraient leurs collections, favoris et repères quand le disque revient.
        // Audit de performances du 2026-12-20 : un clip vu pendant le parcours existe, son fichier n'est pas
        // rouvert ; seuls les autres (hors du dossier, disparus…) sont vérifiés un par un. Avant : une
        // ouverture de fichier par clip à chaque démarrage (2 000 clips : plusieurs secondes sur un disque dur
        // froid, avant la fenêtre et avant le moteur d'enregistrement).
        // Dossier des clips introuvable alors que son disque est là (renommé ou déplacé pendant que Rewind était
        // fermé, audit du 2026-12-20) : ses fiches sont gardées comme pour un disque débranché, avec leurs
        // favoris, collections et repères. Avant, elles étaient toutes retirées et les fichiers revenaient comme
        // de nouveaux clips. Quand le nouveau dossier est choisi, `moved_here` les y rattache.
        let folder_gone = clip_folder.is_absolute() && !clip_folder.is_dir();
        let mut missing: Vec<bool> = self
            .clips
            .iter()
            .map(|c| {
                let p = Path::new(&c.path);
                !(walk.seen.contains(&c.path.to_lowercase()) || p.is_file() || !drive_available(p) || (folder_gone && inside(p, clip_folder)))
            })
            .collect();
        // Disparition en masse (le dossier a été renommé puis recréé par un nouveau clip, voir `vanished_together`) :
        // gardées aussi, comme pour un disque débranché
        for (folder, kept) in vanished_together(&self.clips, &missing, clip_folder, &dir_created) {
            log::warn!(
                "bibliothèque : {} clips introuvables d'un coup sous {} (dossier renommé ou déplacé ?) : fiches gardées, rattachées dès que le dossier des clips sera le bon",
                kept.len(),
                folder.display()
            );
            for i in kept {
                missing[i] = false;
            }
        }
        let count = self.clips.len();
        let mut i = 0;
        self.clips.retain(|_| {
            i += 1;
            !missing[i - 1]
        });
        dirty |= self.clips.len() != count;
        if !self.is_sorted() {
            self.sort();
            dirty = true;
        }
        dirty
    }

    /// Ajoute les vidéos/images du dossier qui ne sont pas encore dans l'index (ex. copiées à la main).
    /// `probe` : lire tout de suite la durée des vidéos trouvées (FFprobe), sinon plus tard.
    /// Parcours (audit 0.4.12, reproduit : 199 photos sur 205 dossiers) : l'ancien compteur de
    /// « profondeur » comptait en fait les dossiers ouverts et arrêtait tout au 200e. Maintenant :
    /// profondeur réelle de 16 niveaux, jusqu'à 50 000 dossiers, sans suivre les liens ni les jonctions
    /// (pas de boucle), et un index des chemins déjà connus (plus de recherche dans toute la liste).
    /// Sous le verrou de la bibliothèque, toujours `probe = false` (audit de performances du 2026-12-20 :
    /// un FFprobe par vidéo bloquait la bibliothèque des minutes) ; durées et miniatures ensuite, hors
    /// verrou, par `fill_missing_later`.
    pub fn scan_with(&mut self, folder: &Path, probe: bool) {
        self.walk(folder, probe);
    }

    /// Parcours de `scan_with` ; renvoie aussi les fichiers vus et si l'index a changé (pour `load`).
    fn walk(&mut self, folder: &Path, probe: bool) -> Walk {
        let mut known: HashSet<String> = self.clips.iter().map(|c| c.path.to_lowercase()).collect();
        let mut walk = Walk { seen: HashSet::new(), changed: false };
        let mut stack = vec![(folder.to_path_buf(), 0u32)];
        let mut opened = 0u32;
        while let Some((dir, depth)) = stack.pop() {
            opened += 1;
            if opened > 50_000 {
                log::warn!("bibliothèque : plus de 50 000 dossiers, parcours arrêté");
                break;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(kind) = entry.file_type() else { continue };
                if kind.is_symlink() || is_reparse_point(&entry) {
                    continue;
                }
                if kind.is_dir() {
                    if depth < 16 && path.file_name().is_some_and(|n| n != ".rewind-tmp") {
                        stack.push((path, depth + 1));
                    }
                    continue;
                }
                let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
                let is_video = matches!(ext.as_str(), "mp4" | "mkv" | "mov" | "webm");
                let is_image = matches!(ext.as_str(), "png" | "jpg" | "jpeg");
                if !(is_video || is_image) || path.to_string_lossy().contains(".partial.") {
                    continue;
                }
                let p = path.to_string_lossy().to_string();
                let key = p.to_lowercase();
                if known.contains(&key) {
                    walk.seen.insert(key);
                    continue;
                }
                let meta = entry.metadata().ok();
                // Fichier vide = nom réservé par un export en cours : il sera ajouté une fois fini
                if meta.as_ref().is_some_and(|m| m.len() == 0) {
                    continue;
                }
                // Clip déplacé : même nom de fichier (et même taille si connue) qu'un clip dont le fichier a disparu
                let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                if let Some(old) = self.clips.iter_mut().find(|c| moved_here(c, &path, size)) {
                    log::info!("clip retrouvé après déplacement : {} -> {}", old.path, p);
                    known.insert(key.clone());
                    walk.seen.insert(key);
                    // Une capture d'écran est sa propre miniature : elle suit le fichier (sinon image cassée dans
                    // la bibliothèque, jamais refaite puisque la miniature n'est pas vide)
                    if old.thumb.eq_ignore_ascii_case(&old.path) {
                        old.thumb = p.clone();
                    }
                    old.path = p;
                    walk.changed = true;
                    continue;
                }
                known.insert(key.clone());
                walk.seen.insert(key);
                walk.changed = true;
                let created = meta
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs_f64())
                    .unwrap_or_else(util::now);
                let game = path
                    .parent()
                    .filter(|p| p != &folder)
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                self.clips.push(Clip {
                    id: new_id(),
                    title: path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
                    path: p,
                    game,
                    created,
                    size: meta.map(|m| m.len()).unwrap_or(0),
                    // Durée lue tout de suite (sinon le clip s'affichait « 0:00 » jusqu'au prochain démarrage)
                    duration: if is_video && probe { ffmpeg::duration(&path).unwrap_or(0.0) } else { 0.0 },
                    kind: if is_image { "screenshot".into() } else { "manual".into() },
                    ..Default::default()
                });
            }
        }
        walk
    }

    pub fn sort(&mut self) {
        self.clips.sort_by(|a, b| b.created.total_cmp(&a.created));
    }

    /// Déjà dans l'ordre de `sort()` (du plus récent au plus ancien) ?
    fn is_sorted(&self) -> bool {
        self.clips.is_sorted_by(|a, b| a.created.total_cmp(&b.created).is_ge())
    }

    pub fn save(&self) -> Result<()> {
        if index_held() {
            bail!("library.json était illisible au démarrage : il est gardé tel quel et la bibliothèque ne sera enregistrée qu'au prochain lancement");
        }
        write_index(&index_path(), &self.clips, INDEX_GOOD.load(std::sync::atomic::Ordering::SeqCst))?;
        INDEX_GOOD.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    /// Ajoute (ou remplace, même identifiant) un clip et réécrit l'index tout de suite : un plantage juste
    /// après ne doit pas perdre le clip.
    pub fn add(&mut self, clip: Clip) -> Result<()> {
        self.clips.retain(|c| c.id != clip.id);
        self.insert_sorted(clip);
        self.save()
    }

    /// Range un clip à sa place au lieu de retrier tout l'index (audit de performances du 2026-12-20 : tri
    /// complet à chaque clip, sous le verrou, avant la notification). Même ordre que `sort()` : du plus
    /// récent au plus ancien et, à date égale, après ceux déjà là (le tri stable laissait derrière le
    /// dernier ajouté). Index pas trié (ne devrait pas arriver) : tri complet, comme avant.
    fn insert_sorted(&mut self, clip: Clip) {
        if self.is_sorted() {
            let at = self.clips.partition_point(|c| c.created.total_cmp(&clip.created).is_ge());
            self.clips.insert(at, clip);
        } else {
            self.clips.push(clip);
            self.sort();
        }
    }

    pub fn get(&self, id: &str) -> Option<&Clip> {
        self.clips.iter().find(|c| c.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Clip> {
        self.clips.iter_mut().find(|c| c.id == id)
    }

    /// Renomme le fichier sur le disque en même temps que le titre.
    pub fn rename(&mut self, id: &str, title: &str) -> Result<()> {
        if Busy::is(id) {
            bail!("Ce clip est en train d'être raccourci : réessaie dans un instant");
        }
        // Index gardé tel quel (illisible au démarrage) : le nouveau nom ne serait pas retenu, et au lancement
        // suivant la fiche (favori, repères) ne retrouverait plus son fichier
        if index_held() {
            bail!(INDEX_HELD);
        }
        let clip = self.get_mut(id).ok_or_else(|| anyhow::anyhow!("Clip introuvable"))?;
        let old = PathBuf::from(&clip.path);
        let ext = old.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_else(|| "mp4".into());
        let mut new = old.with_file_name(format!("{}.{ext}", util::safe_name(title)));
        let mut n = 2;
        while new.exists() && new != old {
            new = old.with_file_name(format!("{} ({n}).{ext}", util::safe_name(title)));
            n += 1;
        }
        if new != old {
            std::fs::rename(&old, &new)?;
        }
        clip.path = new.to_string_lossy().to_string();
        clip.title = title.to_string();
        self.save()
    }

    /// Reporte les durées et miniatures calculées sur une copie (`before` → `after`) sans écraser un clip
    /// modifié entre-temps (raccourci, remplacé, déplacé : audit 0.4.12). Renvoie true si quelque chose a changé.
    pub fn merge_filled(&mut self, before: &[Clip], after: Vec<Clip>) -> bool {
        let mut changed = false;
        for (b, a) in before.iter().zip(after) {
            if a.id != b.id || (a.duration == b.duration && a.thumb == b.thumb) {
                continue;
            }
            let Some(x) = self.get_mut(&a.id) else { continue };
            // Le clip a changé depuis la copie : on garde la version actuelle
            if x.path != b.path || x.size != b.size || x.duration != b.duration || x.thumb != b.thumb {
                continue;
            }
            x.duration = a.duration;
            x.thumb = a.thumb;
            changed = true;
        }
        changed
    }

    /// Durées et miniatures manquantes (appelé par `fill_missing_later`, sur une copie). Ne sauvegarde pas :
    /// l'appelant enregistre sous le verrou de la vraie bibliothèque (2026-11-24 : la copie écrivait l'index
    /// hors verrou, risque d'écraser un clip ajouté pendant le calcul). Pendant un jeu, attend qu'il ne soit
    /// plus devant (10 min au plus). Depuis le 2026-12-20, le fil du démarrage passe lui aussi par
    /// `fill_missing_later` (tous les clips à compléter, par lots, un seul calcul à la fois).
    ///
    /// Complète au plus `max` clips qui ne sont pas dans `tried` (complété ici : un fichier illisible n'est
    /// essayé qu'une fois par série). Renvoie (quelque chose a changé, il en reste peut-être d'autres).
    fn fill_some(&mut self, max: usize, tried: &mut HashSet<String>) -> (bool, bool) {
        let mut changed = false;
        let mut waited = std::time::Duration::ZERO;
        let mut wait_game = || {
            while crate::util::game_active() && waited < std::time::Duration::from_secs(600) {
                std::thread::sleep(std::time::Duration::from_secs(5));
                waited += std::time::Duration::from_secs(5);
            }
        };
        let thumb_ok = thumb_check();
        // D'abord les clips à compléter, PUIS les 400 premiers d'entre eux (audit de performances du
        // 2026-12-20) : avant, `take(400)` portait sur toute la liste, du plus récent au plus ancien, et les
        // clips importés plus anciens que les 400 derniers n'avaient jamais ni durée ni miniature par ici.
        let todo = to_fill(&self.clips, max, tried, &thumb_ok, &|p| Path::new(p).is_file());
        let more = todo.len() == max;
        for i in todo {
            let clip = &mut self.clips[i];
            tried.insert(clip.id.clone());
            let path = PathBuf::from(&clip.path);
            if clip.kind == "screenshot" {
                if clip.thumb.is_empty() {
                    clip.thumb = clip.path.clone();
                    changed = true;
                }
                continue;
            }
            if clip.duration <= 0.0 {
                wait_game();
                clip.duration = ffmpeg::duration(&path).unwrap_or(0.0);
                changed = true;
            }
            if clip.thumb.is_empty() || !thumb_ok(&clip.thumb) {
                let out = thumbs_dir().join(format!("{}.jpg", clip.id));
                wait_game();
                if ffmpeg::thumbnail(&path, (clip.duration * 0.5).min(3.0), &out).is_ok() {
                    clip.thumb = out.to_string_lossy().to_string();
                    changed = true;
                }
            }
        }
        (changed, more)
    }

    /// Clips demandés à la suppression (dans l'ordre, sans doublon), relevés sous le verrou. Un identifiant
    /// inconnu donne « Clip introuvable », comme avant, sans empêcher les autres d'être supprimés.
    fn doomed(&self, ids: &[String]) -> (Vec<Doomed>, Option<(usize, anyhow::Error)>) {
        let mut by_id: HashMap<&str, &Clip> = HashMap::with_capacity(self.clips.len());
        for c in &self.clips {
            // Le premier, comme `get`
            by_id.entry(c.id.as_str()).or_insert(c);
        }
        let mut asked = HashSet::new();
        let mut doomed = Vec::new();
        let mut error = None;
        for (pos, id) in ids.iter().enumerate() {
            if !asked.insert(id.as_str()) {
                continue;
            }
            match by_id.get(id.as_str()) {
                Some(c) => doomed.push(Doomed { pos, id: c.id.clone(), path: c.path.clone() }),
                None => {
                    if error.is_none() {
                        error = Some((pos, anyhow::anyhow!("Clip introuvable")));
                    }
                }
            }
        }
        (doomed, error)
    }

    /// Retire les fiches dont le fichier est parti, en une seule écriture de l'index. Seulement si la fiche
    /// pointe encore vers le fichier relevé (un clip renommé ou déplacé entre-temps est gardé). Renvoie le
    /// nombre de fiches retirées, leurs miniatures (à effacer hors verrou) et le résultat de l'écriture.
    fn forget(&mut self, gone: &[&Doomed]) -> (usize, Vec<String>, Result<()>) {
        let gone: HashMap<&str, &str> = gone.iter().map(|d| (d.id.as_str(), d.path.as_str())).collect();
        let own = thumbs_dir().to_string_lossy().to_lowercase();
        let mut thumbs = Vec::new();
        let count = self.clips.len();
        self.clips.retain(|c| {
            let drop = gone.get(c.id.as_str()).is_some_and(|p| *p == c.path);
            // Seulement les miniatures du dossier des miniatures de Rewind (effacées pour de bon, comme avant) :
            // jamais le fichier d'un clip. Une capture d'écran est sa propre miniature, et sa fiche garde
            // l'ancien chemin de l'image après un déplacement.
            let cached = Path::new(&c.thumb).parent().is_some_and(|d| d.to_string_lossy().to_lowercase() == own);
            if drop && cached && !c.thumb.eq_ignore_ascii_case(&c.path) {
                thumbs.push(c.thumb.clone());
            }
            !drop
        });
        let removed = count - self.clips.len();
        let saved = if removed > 0 { self.save() } else { Ok(()) };
        (removed, thumbs, saved)
    }
}

/// Clip à envoyer à la Corbeille : relevé sous le verrou, la Corbeille se fait ensuite hors verrou.
struct Doomed {
    /// Rang dans la demande : la première erreur dans l'ordre de la demande est renvoyée, comme avant
    pos: usize,
    id: String,
    path: String,
}

/// Envoie des clips à la Corbeille de Windows (jamais d'effacement définitif) et retire leurs fiches.
/// Audit de performances du 2026-12-20 : le verrou n'est tenu que pour relever les chemins, puis pour
/// retirer les fiches avec une seule écriture de library.json ; la Corbeille, lente, se fait hors verrou
/// et en un seul envoi. Avant : une Corbeille et une réécriture de l'index par clip, sous le verrou
/// (100 clips : 5 à 15 s pendant lesquelles un clip au raccourci attendait pour s'enregistrer).
/// Échec partiel : les fiches dont le fichier existe encore sont gardées et la première erreur est
/// renvoyée. Renvoie aussi le nombre de fiches retirées.
pub fn delete_clips(lib: &parking_lot::Mutex<Library>, ids: &[String]) -> (usize, Result<()>) {
    let (doomed, mut error) = lib.lock().doomed(ids);
    let paths: Vec<&Path> = doomed.iter().map(|d| Path::new(d.path.as_str())).collect();
    let results = trash_files(&paths, &|p| p.exists(), &recycle_all);
    let mut gone = Vec::new();
    for (d, r) in doomed.iter().zip(results) {
        match r {
            Ok(()) => gone.push(d),
            Err(e) => {
                log::warn!("clip pas envoyé à la Corbeille : {} ({e:#})", d.path);
                if error.as_ref().is_none_or(|(pos, _)| d.pos < *pos) {
                    error = Some((d.pos, e));
                }
            }
        }
    }
    let (removed, thumbs, saved) = lib.lock().forget(&gone);
    for t in thumbs {
        let _ = std::fs::remove_file(t);
    }
    if removed > 0 {
        log::info!("{removed} clip(s) envoyé(s) à la Corbeille");
    }
    let res = match (error, saved) {
        (Some((_, e)), saved) => {
            if let Err(s) = saved {
                log::warn!("bibliothèque non écrite après la suppression : {s:#}");
            }
            Err(e)
        }
        (None, saved) => saved,
    };
    (removed, res)
}

/// Corbeille pour `delete_clips` (hors verrou) : les fichiers encore là partent en un seul envoi ; ceux qui
/// restent après (fichier ouvert dans un lecteur…) sont réessayés seuls, pour garder l'erreur exacte sans
/// bloquer les autres ; jamais après une annulation (`Cancelled`). Pour chaque fichier : Ok si le fichier
/// n'existe plus (envoyé, ou déjà absent : disque débranché, supprimé à la main… sa fiche part, comme
/// avant), sinon l'erreur.
fn trash_files(paths: &[&Path], exists: &dyn Fn(&Path) -> bool, recycle: &dyn Fn(&[&Path]) -> Result<()>) -> Vec<Result<()>> {
    let present: Vec<bool> = paths.iter().map(|p| exists(p)).collect();
    let batch: Vec<&Path> = paths.iter().zip(&present).filter(|(_, here)| **here).map(|(p, _)| *p).collect();
    let mut batch_error = if batch.is_empty() { None } else { recycle(&batch).err() };
    // Annulé (« Non » à la question de Windows) : les fichiers encore là sont gardés, sans nouvel essai
    let mut cancelled = batch_error.as_ref().is_some_and(|e| e.is::<Cancelled>());
    // Un seul fichier (suppression depuis le lecteur) : l'erreur du lot est la sienne, pas de second essai
    if batch.len() > 1
        && !cancelled
        && let Some(e) = batch_error.take()
    {
        log::warn!("Corbeille : envoi groupé de {} fichier(s) incomplet ({e:#}), essai fichier par fichier", batch.len());
    }
    paths
        .iter()
        .zip(present)
        .map(|(p, here)| {
            if !here || !exists(p) {
                return Ok(());
            }
            if cancelled {
                return Err(Cancelled.into());
            }
            if let Some(e) = batch_error.take() {
                return Err(e);
            }
            if let Err(e) = recycle(&[*p]) {
                cancelled = e.is::<Cancelled>();
                return Err(e);
            }
            if exists(p) {
                bail!("Impossible d'envoyer le fichier à la Corbeille");
            }
            Ok(())
        })
        .collect()
}

/// Clips à compléter, du plus récent au plus ancien, `max` au plus : capture sans miniature, vidéo sans durée
/// ou sans miniature. Une vidéo dont le fichier est introuvable (disque débranché) est laissée : FFmpeg
/// échouerait à chaque fois et prendrait la place d'un clip à compléter.
fn to_fill(clips: &[Clip], max: usize, tried: &HashSet<String>, thumb_ok: &dyn Fn(&str) -> bool, file_ok: &dyn Fn(&str) -> bool) -> Vec<usize> {
    clips
        .iter()
        .enumerate()
        .filter(|(_, c)| !tried.contains(&c.id) && needs_fill(c, thumb_ok))
        .filter(|(_, c)| c.kind == "screenshot" || file_ok(&c.path))
        .map(|(i, _)| i)
        .take(max)
        .collect()
}

/// Même test que le calcul lui-même (`fill_some`).
fn needs_fill(c: &Clip, thumb_ok: &dyn Fn(&str) -> bool) -> bool {
    if c.kind == "screenshot" {
        c.thumb.is_empty()
    } else {
        c.duration <= 0.0 || c.thumb.is_empty() || !thumb_ok(&c.thumb)
    }
}

/// « Cette miniature existe-t-elle ? » sans ouvrir chaque fichier : le dossier des miniatures est lu une
/// fois (audit de performances du 2026-12-20 : la sélection regarde maintenant toute la bibliothèque, pas
/// seulement les 400 premiers clips). Une miniature rangée ailleurs est vérifiée directement.
fn thumb_check() -> impl Fn(&str) -> bool {
    let dir = thumbs_dir();
    let names: Option<HashSet<String>> = std::fs::read_dir(&dir).ok().map(|rd| {
        rd.flatten()
            .filter(|e| e.file_type().is_ok_and(|t| !t.is_dir()))
            .map(|e| e.file_name().to_string_lossy().to_lowercase())
            .collect()
    });
    let dir = dir.to_string_lossy().to_lowercase();
    move |thumb: &str| {
        let p = Path::new(thumb);
        match (&names, p.parent(), p.file_name()) {
            (Some(names), Some(parent), Some(name)) if parent.to_string_lossy().to_lowercase() == dir => names.contains(&name.to_string_lossy().to_lowercase()),
            _ => p.is_file(),
        }
    }
}

/// Un seul calcul des durées et miniatures à la fois : (en cours, redemandé pendant le calcul).
static FILLING: parking_lot::Mutex<(bool, bool)> = parking_lot::Mutex::new((false, false));

/// Durées et miniatures manquantes calculées dans un fil, HORS verrou (audit de performances du
/// 2026-12-20 : l'import Medal et le changement de dossier des clips lançaient un FFprobe par vidéo en
/// tenant la bibliothèque, de 30 s à plusieurs minutes, pendant lesquelles un clip au raccourci attendait :
/// son et notification en retard, clips auto CS2 empilés). Calcul sur une copie, par lots de 50, chaque lot
/// reporté avec `merge_filled` (un clip raccourci ou déplacé entre-temps n'est pas écrasé) ; `changed` est
/// appelé après chaque lot qui a modifié l'index (« library-changed » : l'interface relit la liste). Tous
/// les clips à compléter y passent, chacun une fois par série. Un seul fil à la fois : une demande pendant
/// le calcul le relance une fois à la fin (clips importés entre-temps).
pub fn fill_missing_later(lib: Arc<parking_lot::Mutex<Library>>, changed: impl Fn() + Send + 'static) {
    {
        let mut f = FILLING.lock();
        if f.0 {
            f.1 = true;
            return;
        }
        *f = (true, false);
    }
    std::thread::spawn(move || {
        // Plantage pendant le calcul (version de test) : les prochaines demandes doivent pouvoir repartir
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    *FILLING.lock() = (false, false);
                }
            }
        }
        let _reset = Reset;
        loop {
            let mut tried = HashSet::new();
            loop {
                let before = lib.lock().clips.clone();
                let mut copy = Library { clips: before.clone() };
                let (filled, more) = copy.fill_some(FILL_LOT, &mut tried);
                if filled {
                    let mut l = lib.lock();
                    if l.merge_filled(&before, copy.clips) {
                        let _ = l.save();
                        drop(l);
                        changed();
                    }
                }
                if !more {
                    break;
                }
            }
            let mut f = FILLING.lock();
            if !f.1 {
                *f = (false, false);
                break;
            }
            f.1 = false;
        }
    });
}

/// Clips en cours de traitement sur place (« Raccourcir ») : pas de renommage pendant ce temps.
static BUSY: parking_lot::Mutex<Vec<String>> = parking_lot::Mutex::new(Vec::new());

pub struct Busy(String);

impl Busy {
    pub fn begin(id: &str) -> Self {
        BUSY.lock().push(id.to_string());
        Busy(id.to_string())
    }

    pub fn is(id: &str) -> bool {
        BUSY.lock().iter().any(|x| x == id)
    }

    pub fn any() -> bool {
        !BUSY.lock().is_empty()
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        let mut b = BUSY.lock();
        if let Some(i) = b.iter().position(|x| *x == self.0) {
            b.remove(i);
        }
    }
}

/// Jonction ou lien de dossier Windows (peut boucler sur un dossier parent) : jamais suivi.
/// Attributs lus avec l'entrée du dossier (FindNextFile) : aucun appel système de plus (audit de
/// performances du 2026-12-20 ; avant, `symlink_metadata` ouvrait chaque fichier du dossier des clips à
/// chaque démarrage, ouvertures vues par l'antivirus). Mêmes attributs, donc même résultat.
fn is_reparse_point(entry: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    entry.metadata().is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

/// Corbeille Windows (annulable), jamais de suppression définitive.
pub fn recycle(path: &Path) -> Result<()> {
    recycle_all(&[path])
}

/// Plusieurs fichiers à la Corbeille en un seul envoi (même réglage que pour un seul fichier).
/// Jamais d'effacement définitif (audit du 2026-12-20) : avec « pas de confirmation », Windows efface pour
/// de bon, sans rien dire, un fichier qu'il ne peut pas mettre à la Corbeille (lecteur réseau, clé USB,
/// Corbeille désactivée, fichier plus gros qu'elle). Ces cas sont maintenant refusés AVANT l'envoi, avec un
/// message clair, et le fichier reste. Filet de sécurité pour un cas qui aurait échappé à ce contrôle :
/// FOF_WANTNUKEWARNING, Windows demande alors avant d'effacer ce fichier-là (et le garde si on refuse).
fn recycle_all(paths: &[&Path]) -> Result<()> {
    use windows_sys::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW,
    };
    if paths.is_empty() {
        return Ok(());
    }
    let from = shell_list(paths)?;
    for path in paths {
        if let Some(why) = bin_refusal(path) {
            bail!(why);
        }
    }
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = from.as_ptr();
    op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_WANTNUKEWARNING) as u16;
    let r = unsafe { SHFileOperationW(&mut op) };
    shell_result(r, op.fAnyOperationsAborted != 0)
}

/// Envoi à la Corbeille annulé (« Non » à la question de Windows, ou arrêt) : le fichier est gardé, et rien
/// n'est réessayé fichier par fichier (la question reviendrait).
#[derive(Debug)]
struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Suppression annulée : fichier gardé")
    }
}

impl std::error::Error for Cancelled {}

/// Résultat de SHFileOperationW. Un « Non » à la question de Windows (FOF_WANTNUKEWARNING) renvoie 0 avec
/// `fAnyOperationsAborted` : sans ce drapeau, le fichier était cru parti (audit du 2026-12-20). 1223
/// (ERROR_CANCELLED) et 0x75 (DE_OPCANCELLED, ancien code du Shell) sont aussi des annulations.
fn shell_result(code: i32, aborted: bool) -> Result<()> {
    match code {
        0 if !aborted => Ok(()),
        0 | 1223 | 0x75 => Err(Cancelled.into()),
        _ => bail!("Impossible d'envoyer le fichier à la Corbeille (code {code})"),
    }
}

/// Ce qui décide si Windows met un fichier à la Corbeille, lu sur son vrai emplacement.
#[derive(Debug, Default, PartialEq)]
struct BinFacts {
    /// Type du disque (GetDriveTypeW : 2 amovible, 3 disque fixe, 4 réseau…) ; None : pas de volume Windows
    /// (lecteur réseau, partage), donc pas de Corbeille
    drive: Option<u32>,
    /// « Ne pas déplacer les fichiers vers la Corbeille » coché pour ce disque
    nuke: bool,
    /// Taille maximale de la Corbeille de ce disque, en Mo (None : réglage de Windows par défaut)
    max_mb: Option<u64>,
    /// Corbeille désactivée par une règle de Windows (stratégie « NoRecycleFiles »)
    policy: bool,
}

/// Raison pour laquelle Windows effacerait ce fichier pour de bon (None : il ira à la Corbeille).
fn refusal(f: &BinFacts, size: u64) -> Option<&'static str> {
    const REMOVABLE: u32 = 2;
    const FIXED: u32 = 3;
    const REMOTE: u32 = 4;
    match f.drive {
        None | Some(REMOTE) => return Some("ce disque n'a pas de Corbeille (lecteur réseau)"),
        Some(REMOVABLE) => return Some("Windows n'a pas de Corbeille sur les clés USB et les cartes mémoire"),
        Some(FIXED) => {}
        Some(_) => return Some("ce disque n'a pas de Corbeille"),
    }
    if f.policy {
        return Some("la Corbeille est désactivée par une règle de Windows");
    }
    if f.nuke {
        return Some("la Corbeille est désactivée pour ce disque");
    }
    if f.max_mb.is_some_and(|mb| size > mb.saturating_mul(1024 * 1024)) {
        return Some("le fichier est plus gros que la Corbeille de ce disque");
    }
    None
}

/// Message clair si ce fichier ne peut pas aller à la Corbeille (None : il le peut).
fn bin_refusal(path: &Path) -> Option<String> {
    let why = match bin_facts(path) {
        Ok((facts, size)) => refusal(&facts, size)?.to_string(),
        Err(e) => format!("emplacement illisible ({e})"),
    };
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    Some(format!("« {name} » pas envoyé à la Corbeille : {why}. Le fichier est gardé ; pour l'effacer définitivement, supprime-le depuis l'Explorateur"))
}

/// Vrai emplacement du fichier (liens, jonctions et dossiers montés suivis : c'est lui que Windows met à la
/// Corbeille), type de son disque et réglages de sa Corbeille, avec sa taille. Lecture seule : le fichier
/// est ouvert sans accès à son contenu et sans gêner personne.
fn bin_facts(path: &Path) -> Result<(BinFacts, u64)> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, GetDriveTypeW, GetFinalPathNameByHandleW, VOLUME_NAME_GUID};
    let file = std::fs::OpenOptions::new().access_mode(0).share_mode(7).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path)?;
    let size = file.metadata()?.len();
    let mut buf = vec![0u16; 512];
    let mut n = 0;
    for _ in 0..2 {
        // SAFETY : poignée ouverte ci-dessus ; tampon et taille cohérents
        n = unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, VOLUME_NAME_GUID) } as usize;
        if n < buf.len() {
            break;
        }
        // Tampon trop petit : `n` est la taille nécessaire
        buf = vec![0u16; n + 1];
    }
    let mut facts = BinFacts { policy: policy_no_recycle(), ..Default::default() };
    // « \\?\Volume{GUID}\… » ; échec ou autre forme : pas de volume Windows (lecteur réseau)
    let full = if n > 0 && n < buf.len() { String::from_utf16_lossy(&buf[..n]) } else { String::new() };
    let Some(guid) = full.strip_prefix(r"\\?\Volume").and_then(|r| r.split_once('\\')).map(|(g, _)| g.to_string()).filter(|g| g.starts_with('{') && g.ends_with('}')) else {
        return Ok((facts, size));
    };
    let root: Vec<u16> = format!(r"\\?\Volume{guid}\").encode_utf16().chain(Some(0)).collect();
    // SAFETY : chaîne terminée par 0
    facts.drive = Some(unsafe { GetDriveTypeW(root.as_ptr()) });
    let key = format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid}");
    facts.nuke = reg_dword(false, &key, "NukeOnDelete") == Some(1);
    facts.max_mb = reg_dword(false, &key, "MaxCapacity").map(u64::from);
    Ok((facts, size))
}

/// Stratégie de Windows « Ne pas déplacer les fichiers supprimés vers la Corbeille ».
fn policy_no_recycle() -> bool {
    let key = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
    [false, true].into_iter().any(|machine| reg_dword(machine, key, "NoRecycleFiles") == Some(1))
}

/// Valeur DWORD du registre (None : absente). `machine` : HKLM, sinon HKCU.
fn reg_dword(machine: bool, key: &str, value: &str) -> Option<u32> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (key, value) = (wide(key), wide(value));
    let mut data = 0u32;
    let mut size = 4u32;
    let root = if machine { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER };
    // SAFETY : chaînes terminées par 0, tampon de 4 octets annoncé tel quel
    let rc = unsafe { RegGetValueW(root, key.as_ptr(), value.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), (&mut data as *mut u32).cast(), &mut size) };
    (rc == 0).then_some(data)
}

/// Liste de fichiers pour le Shell : chemins séparés par un zéro, terminée par deux. Chemins complets
/// seulement : un chemin relatif viserait le dossier courant, et un zéro ou un chemin vide couperait la liste.
fn shell_list(paths: &[&Path]) -> Result<Vec<u16>> {
    let mut from: Vec<u16> = Vec::new();
    for path in paths {
        let wide = path.as_os_str().encode_wide_vec();
        if wide.is_empty() || wide.contains(&0) || !path.is_absolute() {
            bail!("Chemin refusé pour la Corbeille : {}", path.display());
        }
        from.extend(wide);
        from.push(0);
    }
    from.push(0);
    Ok(from)
}

trait WideVec {
    fn encode_wide_vec(&self) -> Vec<u16>;
}

impl WideVec for std::ffi::OsStr {
    fn encode_wide_vec(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collections_fiables() {
        let clip = |id: &str, tags: &[&str]| Clip { id: id.into(), tags: tags.iter().map(|t| t.to_string()).collect(), ..Default::default() };
        let mut lib = Library { clips: vec![clip("a", &["Edit"]), clip("b", &[]), clip("c", &[])] };
        let ids: Vec<String> = ["a", "b", "c", "absent"].iter().map(|s| s.to_string()).collect();
        // « edit » rejoint « Edit », le clip absent est ignoré sans bloquer les autres
        let changed = lib.set_collection(&ids, "  edit ", true).unwrap();
        assert_eq!(changed.len(), 2);
        assert!(lib.clips.iter().all(|c| c.tags == vec!["Edit".to_string()]));
        assert_eq!(lib.collections(), vec!["Edit".to_string()]);
        assert!(lib.set_collection(&ids, "   ", true).is_err());
        lib.set_collection(&["b".into()], "EDIT", false).unwrap();
        assert!(lib.clips[1].tags.is_empty());
        lib.rename_collection("edit", "Montage  CS2").unwrap();
        assert_eq!(lib.collections(), vec!["Montage CS2".to_string()]);
        assert_eq!(lib.delete_collection("montage cs2").len(), 2);
        assert!(lib.collections().is_empty());
        assert_eq!(collection_name(&"x".repeat(60)).chars().count(), 40);
        assert!(drive_available(Path::new(r"C:\Windows\nope.mp4")));
        if !Path::new(r"Q:\").exists() {
            assert!(!drive_available(Path::new(r"Q:\clips\a.mp4")), "disque absent");
        }
    }

    #[test]
    fn clip_deplace_garde_ses_reperes() {
        let root = std::env::temp_dir().join(format!("rewind-test-lib-{}", new_id()));
        let (a, b) = (root.join("ancien").join("Counter-Strike 2"), root.join("nouveau").join("Counter-Strike 2"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let old = a.join("CS2 3K · 100 % HS 2026-11-15 01h48-36.mp4");
        std::fs::write(&old, b"0123456789").unwrap();
        let clip = Clip {
            id: "abc".into(), path: old.to_string_lossy().to_string(), title: "CS2 3K".into(), size: 10, kind: "auto".into(),
            markers: vec![Marker { time: 5.1, kind: "headshot".into(), label: "Headshot".into() }], ..Default::default()
        };
        let mut lib = Library { clips: vec![clip] };
        // Le fichier change de dossier (comme un déplacement vers un autre disque)
        let new = b.join("CS2 3K · 100 % HS 2026-11-15 01h48-36.mp4");
        std::fs::rename(&old, &new).unwrap();
        lib.scan_with(&root.join("nouveau"), false);
        assert_eq!(lib.clips.len(), 1, "pas de doublon");
        assert_eq!(lib.clips[0].id, "abc", "même identifiant");
        assert_eq!(lib.clips[0].path, new.to_string_lossy());
        assert_eq!(lib.clips[0].markers.len(), 1, "repères gardés");
        // Un autre fichier de même nom mais de taille différente n'est pas confondu
        assert!(!moved_here(&lib.clips[0], &new, 99));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Audit 0.4.12 : 205 dossiers voisins, 205 photos trouvées (avant : 199, arrêt au 200e dossier).
    #[test]
    fn parcours_de_nombreux_dossiers() {
        let root = std::env::temp_dir().join(format!("rewind-test-scan-{}", new_id()));
        for i in 0..205 {
            let d = root.join(format!("d{i}"));
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("photo.png"), b"x").unwrap();
        }
        let mut lib = Library { clips: vec![] };
        lib.scan_with(&root, false);
        assert_eq!(lib.clips.len(), 205);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Une miniature calculée sur une copie ne remplace pas un clip raccourci entre-temps.
    #[test]
    fn fusion_des_miniatures_sans_ecraser() {
        let clip = |id: &str, d: f64| Clip { id: id.into(), path: format!("{id}.mp4"), duration: d, ..Default::default() };
        let before = vec![clip("a", 0.0), clip("b", 0.0)];
        let mut after = before.clone();
        after[0].duration = 30.0;
        after[1].duration = 40.0;
        let mut lib = Library { clips: before.clone() };
        lib.get_mut("b").unwrap().duration = 12.0; // raccourci pendant le calcul
        assert!(lib.merge_filled(&before, after));
        assert_eq!(lib.get("a").unwrap().duration, 30.0);
        assert_eq!(lib.get("b").unwrap().duration, 12.0, "la version raccourcie est gardée");
    }

    /// Audit de performances du 2026-12-20 : l'insertion à sa place donne exactement l'ordre de l'ancien
    /// « ajout à la fin puis tri complet » (tri stable : à date égale, le dernier ajouté passe derrière).
    #[test]
    fn insertion_triee_comme_le_tri_complet() {
        let clip = |id: String, created: f64| Clip { id, created, ..Default::default() };
        // Dates pseudo-aléatoires avec beaucoup d'égalités, zéros signés et valeurs extrêmes
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let special = [0.0, -0.0, f64::INFINITY, f64::NEG_INFINITY, 1e300, -1e-300];
        let mut new_way = Library { clips: vec![] };
        let mut old_way = Library { clips: vec![] };
        for n in 0..600u32 {
            let r = next();
            let created = if r % 11 == 0 { special[(r / 11 % 6) as usize] } else { (r % 40) as f64 + 1.7e9 };
            // Un identifiant sur dix déjà utilisé : la fiche est remplacée, comme `add`
            let id = if n > 0 && r % 10 == 0 { format!("c{}", r % n as u64) } else { format!("c{n}") };
            let c = clip(id, created);
            new_way.clips.retain(|x| x.id != c.id);
            new_way.insert_sorted(c.clone());
            old_way.clips.retain(|x| x.id != c.id);
            old_way.clips.push(c);
            old_way.sort();
            let ids = |l: &Library| l.clips.iter().map(|c| c.id.clone()).collect::<Vec<_>>();
            assert_eq!(ids(&new_way), ids(&old_way), "ordre différent après l'ajout n° {n}");
        }
        assert!(new_way.is_sorted());
        // Index pas trié (ne devrait pas arriver) : tri complet, comme avant
        let mut odd = Library { clips: vec![clip("x".into(), 1.0), clip("y".into(), 3.0)] };
        odd.insert_sorted(clip("z".into(), 2.0));
        assert_eq!(odd.clips.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["y", "z", "x"]);
    }

    /// Audit de performances du 2026-12-20 : les clips à compléter sont choisis d'abord, puis les 400
    /// premiers (avant : les 400 premiers de toute la liste, les vieux clips importés n'étaient jamais faits).
    #[test]
    fn selection_des_clips_a_completer() {
        let video = |i: usize, done: bool| Clip {
            id: format!("v{i}"),
            path: format!(r"C:\clips\v{i}.mp4"),
            thumb: if done { format!(r"C:\thumbs\v{i}.jpg") } else { String::new() },
            duration: if done { 30.0 } else { 0.0 },
            kind: "manual".into(),
            ..Default::default()
        };
        let all_ok = |_: &str| true;
        let none = HashSet::new();
        // 450 clips récents complets, puis 50 vieux clips importés sans durée ni miniature
        let clips: Vec<Clip> = (0..500).map(|i| video(i, i < 450)).collect();
        let todo = to_fill(&clips, 400, &none, &all_ok, &all_ok);
        assert_eq!(todo, (450..500).collect::<Vec<_>>(), "les vieux clips importés sont choisis");
        // 1 000 clips à faire : les 400 plus récents d'abord
        let clips: Vec<Clip> = (0..1000).map(|i| video(i, false)).collect();
        assert_eq!(to_fill(&clips, 400, &none, &all_ok, &all_ok), (0..400).collect::<Vec<_>>());
        // Déjà essayés pendant la série : on passe aux suivants
        let tried: HashSet<String> = (0..400).map(|i| format!("v{i}")).collect();
        assert_eq!(to_fill(&clips, 400, &tried, &all_ok, &all_ok), (400..800).collect::<Vec<_>>());
        // Durée connue mais miniature effacée : à refaire ; fichier vidéo introuvable : laissé (FFmpeg échouerait)
        let mut clips: Vec<Clip> = (0..4).map(|i| video(i, true)).collect();
        clips[1].duration = f64::NAN; // comme avant : NaN n'est pas « ≤ 0 », pas refait
        clips[3].duration = 0.0;
        let thumb_ok = |t: &str| !t.ends_with("v2.jpg");
        let file_ok = |p: &str| !p.ends_with("v3.mp4");
        assert_eq!(to_fill(&clips, 400, &none, &thumb_ok, &file_ok), vec![2]);
        // Capture d'écran sans miniature : choisie même si son fichier manque (elle est sa propre miniature)
        let shot = Clip { id: "s".into(), path: r"C:\clips\s.png".into(), kind: "screenshot".into(), ..Default::default() };
        assert_eq!(to_fill(&[shot.clone()], 400, &none, &all_ok, &|_| false), vec![0]);
        assert!(!needs_fill(&Clip { thumb: shot.path.clone(), ..shot }, &all_ok));
    }

    /// Le dossier des miniatures est lu une fois ; une miniature rangée ailleurs est vérifiée directement.
    #[test]
    fn miniatures_existantes_sans_ouvrir_chaque_fichier() {
        let here = thumbs_dir().join(format!("test-{}.jpg", new_id()));
        std::fs::write(&here, b"jpg").unwrap();
        let elsewhere = std::env::temp_dir().join(format!("rewind-test-thumb-{}.jpg", new_id()));
        std::fs::write(&elsewhere, b"jpg").unwrap();
        let ok = thumb_check();
        assert!(ok(&here.to_string_lossy()));
        assert!(ok(&here.to_string_lossy().to_uppercase()), "même comparaison sans casse que Windows");
        assert!(!ok(&thumbs_dir().join("absente.jpg").to_string_lossy()));
        assert!(ok(&elsewhere.to_string_lossy()));
        assert!(!ok(&std::env::temp_dir().join("rewind-absente.jpg").to_string_lossy()));
        let _ = std::fs::remove_file(&here);
        let _ = std::fs::remove_file(&elsewhere);
    }

    /// Démarrage : les clips vus pendant le parcours sont gardés sans rouvrir leur fichier, l'index n'est à
    /// réécrire que s'il a changé (audit de performances du 2026-12-20).
    #[test]
    fn demarrage_sans_reecriture_inutile() {
        let root = std::env::temp_dir().join(format!("rewind-test-start-{}", new_id()));
        let game = root.join("Counter-Strike 2");
        std::fs::create_dir_all(&game).unwrap();
        let file = |name: &str| {
            let p = game.join(name);
            std::fs::write(&p, b"0123456789").unwrap();
            p
        };
        let (a, b) = (file("a.mp4"), file("b.mp4"));
        let outside = std::env::temp_dir().join(format!("rewind-test-ailleurs-{}.mp4", new_id()));
        std::fs::write(&outside, b"x").unwrap();
        let clip = |id: &str, path: String, created: f64| Clip { id: id.into(), path, created, size: 10, kind: "manual".into(), ..Default::default() };
        let mut lib = Library {
            clips: vec![
                // Casse différente du fichier : même clip (comparaison sans casse, comme avant)
                clip("a", a.to_string_lossy().to_uppercase(), 3.0),
                clip("b", b.to_string_lossy().to_string(), 2.0),
                // Hors du dossier des clips mais présent : gardé (vérifié un par un)
                clip("o", outside.to_string_lossy().to_string(), 1.0),
            ],
        };
        assert!(!lib.check_folder(&root), "rien n'a changé : pas de réécriture");
        assert_eq!(lib.clips.len(), 3);
        let walk = lib.walk(&root, false);
        assert!(walk.seen.contains(&a.to_string_lossy().to_lowercase()) && walk.seen.contains(&b.to_string_lossy().to_lowercase()));
        assert!(!walk.changed);
        // Un fichier copié à la main : ajouté, index à réécrire, trié (le nouveau est daté du fichier : le plus récent)
        let c = file("c.mp4");
        assert!(lib.check_folder(&root));
        assert_eq!(lib.clips.len(), 4);
        assert_eq!(lib.clips[0].path, c.to_string_lossy());
        assert!(!lib.check_folder(&root), "deuxième passage : plus rien à faire");
        // Un fichier supprimé (disque présent) : sa fiche part ; disque absent : gardée
        std::fs::remove_file(&b).unwrap();
        let absent = !Path::new(r"Q:\").exists();
        if absent {
            lib.clips.push(clip("q", r"Q:\clips\q.mp4".into(), 0.5));
        }
        assert!(lib.check_folder(&root));
        assert!(lib.get("b").is_none());
        assert_eq!(lib.get("q").is_some(), absent);
        // Index pas trié : trié et à réécrire
        lib.clips.reverse();
        assert!(lib.check_folder(&root));
        assert!(lib.is_sorted());
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_file(&outside);
    }

    /// Suppression groupée (audit de performances du 2026-12-20) : un seul envoi à la Corbeille, les fichiers
    /// refusés réessayés seuls, l'erreur gardée et les fiches dont le fichier existe encore conservées.
    #[test]
    fn suppression_groupee() {
        use std::cell::RefCell;
        let disk: RefCell<HashSet<String>> = RefCell::new(["a", "b", "d", "e"].iter().map(|s| format!(r"C:\c\{s}.mp4")).collect());
        let locked = r"C:\c\b.mp4";
        let calls = RefCell::new(Vec::new());
        // Comme le Shell : s'arrête au premier fichier refusé (ceux d'après ne sont pas traités)
        let recycle = |paths: &[&Path]| -> Result<()> {
            calls.borrow_mut().push(paths.len());
            for p in paths {
                let p = p.to_string_lossy().to_string();
                if p == locked {
                    bail!("fichier ouvert (code 32)");
                }
                disk.borrow_mut().remove(&p);
            }
            Ok(())
        };
        let exists = |p: &Path| disk.borrow().contains(&p.to_string_lossy().to_string());
        let names = ["a", "b", "c", "d"].map(|s| format!(r"C:\c\{s}.mp4"));
        let paths: Vec<&Path> = names.iter().map(|s| Path::new(s.as_str())).collect();
        let res = trash_files(&paths, &exists, &recycle);
        assert!(res[0].is_ok(), "envoyé avec le lot");
        assert!(res[1].as_ref().unwrap_err().to_string().contains("code 32"), "erreur exacte du fichier ouvert");
        assert!(res[2].is_ok(), "déjà absent : la fiche part, comme avant");
        assert!(res[3].is_ok(), "réessayé seul après l'arrêt du lot");
        assert_eq!(*calls.borrow(), vec![3, 1, 1], "un lot (a, b, d), puis b et d seuls");
        assert!(disk.borrow().contains(locked) && disk.borrow().contains(r"C:\c\e.mp4"), "rien d'autre n'est touché");
        // Un seul fichier refusé (suppression depuis le lecteur) : son erreur, sans second essai
        calls.borrow_mut().clear();
        let res = trash_files(&[Path::new(locked), Path::new(r"C:\c\a.mp4")], &exists, &recycle);
        assert!(res[0].as_ref().unwrap_err().to_string().contains("code 32"));
        assert!(res[1].is_ok(), "déjà parti");
        assert_eq!(*calls.borrow(), vec![1]);
        // Lot accepté mais fichier encore là : erreur, la fiche sera gardée
        let stubborn = |_: &[&Path]| -> Result<()> { Ok(()) };
        let res = trash_files(&[Path::new(r"C:\c\e.mp4")], &exists, &stubborn);
        assert!(res[0].is_err());

        // Relevé sous le verrou : ordre de la demande, doublon ignoré, identifiant inconnu = « Clip introuvable »
        let clip = |id: &str, thumb: &str| Clip { id: id.into(), path: format!(r"C:\c\{id}.mp4"), thumb: thumb.into(), ..Default::default() };
        let own = |name: &str| thumbs_dir().join(name).to_string_lossy().to_string();
        let mut lib = Library {
            clips: vec![
                clip("a", &own("a.jpg")),
                clip("b", ""),
                // Capture d'écran : sa propre miniature
                clip("c", r"C:\c\c.mp4"),
                clip("d", &own("d.jpg")),
                // Capture déplacée : sa fiche garde l'ancien chemin de l'image comme miniature
                clip("e", r"C:\ancien\e.png"),
            ],
        };
        let ids: Vec<String> = ["a", "x", "a", "c", "d", "e"].iter().map(|s| s.to_string()).collect();
        let (doomed, error) = lib.doomed(&ids);
        assert_eq!(doomed.iter().map(|d| (d.pos, d.id.as_str())).collect::<Vec<_>>(), [(0, "a"), (3, "c"), (4, "d"), (5, "e")]);
        assert_eq!(error.map(|(pos, e)| (pos, e.to_string())), Some((1, "Clip introuvable".to_string())));
        // « d » renommé pendant la Corbeille : sa fiche (nouveau chemin) est gardée
        lib.get_mut("d").unwrap().path = r"C:\c\d2.mp4".into();
        let (removed, thumbs, saved) = lib.forget(&doomed.iter().collect::<Vec<_>>());
        assert!(saved.is_ok());
        assert_eq!(removed, 3);
        assert_eq!(lib.clips.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["b", "d"]);
        // Miniatures effacées : seulement celles du dossier des miniatures, jamais une image de l'utilisateur
        assert_eq!(thumbs, vec![own("a.jpg")]);
    }

    /// Liste du Shell pour la Corbeille : chemins séparés par un zéro, terminée par deux ; chemins douteux refusés
    /// (sans jamais appeler le Shell dans ce test).
    #[test]
    fn liste_pour_la_corbeille() {
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let one = shell_list(&[Path::new(r"C:\c\a.mp4")]).unwrap();
        assert_eq!(one, [w(r"C:\c\a.mp4"), vec![0, 0]].concat(), "un fichier : comme l'ancien envoi");
        let two = shell_list(&[Path::new(r"C:\c\a.mp4"), Path::new(r"D:\é\b c.mkv")]).unwrap();
        assert_eq!(two, [w(r"C:\c\a.mp4"), vec![0], w(r"D:\é\b c.mkv"), vec![0, 0]].concat());
        assert!(shell_list(&[Path::new(r"C:\c\a.mp4"), Path::new("relatif.mp4")]).is_err(), "chemin relatif refusé");
        assert!(shell_list(&[Path::new("")]).is_err(), "chemin vide refusé");
        assert!(recycle_all(&[]).is_ok(), "rien à faire");
    }

    /// Audit du 2026-12-20 : un fichier que Windows effacerait pour de bon au lieu de le mettre à la
    /// Corbeille est refusé avant l'envoi (jamais d'appel au Shell dans ce test).
    #[test]
    fn jamais_d_effacement_definitif() {
        const MB: u64 = 1024 * 1024;
        let fixed = BinFacts { drive: Some(3), max_mb: Some(100), ..Default::default() };
        assert_eq!(refusal(&fixed, 50 * MB), None, "disque fixe, Corbeille active, fichier qui y tient");
        assert_eq!(refusal(&fixed, 100 * MB), None);
        assert!(refusal(&fixed, 100 * MB + 1).unwrap().contains("plus gros"), "plus gros que la Corbeille");
        assert_eq!(refusal(&BinFacts { max_mb: None, ..fixed }, u64::MAX), None, "taille de Corbeille par défaut : Windows demandera si besoin");
        assert!(refusal(&BinFacts { drive: None, ..Default::default() }, 1).unwrap().contains("réseau"), "pas de volume Windows : lecteur réseau");
        assert!(refusal(&BinFacts { drive: Some(4), ..Default::default() }, 1).unwrap().contains("réseau"));
        assert!(refusal(&BinFacts { drive: Some(2), ..Default::default() }, 1).unwrap().contains("clés USB"));
        for other in [0, 1, 5, 6] {
            assert!(refusal(&BinFacts { drive: Some(other), ..Default::default() }, 1).is_some(), "lecteur CD, disque en mémoire, inconnu : {other}");
        }
        assert!(refusal(&BinFacts { drive: Some(3), nuke: true, ..Default::default() }, 1).unwrap().contains("désactivée pour ce disque"));
        assert!(refusal(&BinFacts { drive: Some(3), policy: true, ..Default::default() }, 1).unwrap().contains("règle de Windows"));

        // Vrai fichier sur un disque local : son volume et sa Corbeille sont bien lus
        let dir = std::env::temp_dir().join(format!("rewind-test-corbeille-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("clip.mp4");
        std::fs::write(&file, b"0123456789").unwrap();
        let (facts, size) = bin_facts(&file).unwrap();
        assert_eq!((facts.drive, size), (Some(3), 10), "disque fixe, taille lue");
        assert_eq!(bin_refusal(&file).is_none(), refusal(&facts, size).is_none());
        // Introuvable : refusé avant tout appel au Shell, message clair
        let absent = dir.join("absent.mp4");
        let err = recycle_all(&[absent.as_path()]).unwrap_err().to_string();
        assert!(err.contains("« absent.mp4 » pas envoyé à la Corbeille") && err.contains("gardé"), "{err}");
        // Même fichier vu par un partage réseau (partage administratif local, s'il est ouvert) : refusé
        let unc = PathBuf::from(format!(r"\\localhost\{}$\{}", &file.to_string_lossy()[..1], &file.to_string_lossy()[3..]));
        if unc.is_file() {
            let (facts, _) = bin_facts(&unc).unwrap();
            assert_eq!(facts.drive, None, "pas de volume Windows par le réseau");
            let err = recycle_all(&[unc.as_path()]).unwrap_err().to_string();
            assert!(err.contains("lecteur réseau"), "{err}");
            assert!(file.is_file(), "le fichier est toujours là");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dans_le_dossier() {
        assert!(inside(Path::new(r"C:\Videos\Rewind\CS2\a.mp4"), Path::new(r"c:\videos\rewind")));
        assert!(inside(Path::new(r"C:\Videos\Rewind\a.mp4"), Path::new("C:/Videos/Rewind/")), "séparateurs et barre finale");
        assert!(!inside(Path::new(r"C:\Videos\Rewind2\a.mp4"), Path::new(r"C:\Videos\Rewind")), "dossier voisin au nom proche");
        assert!(!inside(Path::new(r"D:\Videos\Rewind\a.mp4"), Path::new(r"C:\Videos\Rewind")));
        assert!(!inside(Path::new(r"C:\a.mp4"), Path::new("")), "dossier vide : jamais");
    }

    /// Audit du 2026-12-20 : dossier des clips renommé pendant que Rewind était fermé. Ses fiches sont gardées
    /// (favoris, collections, repères), puis rattachées au nouveau dossier quand il est choisi.
    #[test]
    fn dossier_des_clips_deplace_pendant_la_fermeture() {
        let root = std::env::temp_dir().join(format!("rewind-test-renomme-{}", new_id()));
        let (old, new) = (root.join("Rewind"), root.join("Rewind ancien"));
        std::fs::create_dir_all(old.join("Counter-Strike 2")).unwrap();
        std::fs::create_dir_all(old.join("Captures")).unwrap();
        let (a, s) = (old.join("Counter-Strike 2").join("CS2 3K 2026-11-15 01h48-36.mp4"), old.join("Captures").join("Bureau 2026-11-15 01h50-00.png"));
        std::fs::write(&a, b"0123456789").unwrap();
        std::fs::write(&s, b"png").unwrap();
        let text = |p: &Path| p.to_string_lossy().to_string();
        let mut lib = Library {
            clips: vec![
                Clip {
                    id: "a".into(), path: text(&a), size: 10, kind: "auto".into(), created: 3.0, favorite: true, tags: vec!["Top".into()],
                    markers: vec![Marker { time: 5.1, kind: "headshot".into(), label: "Headshot".into() }], ..Default::default()
                },
                // Capture d'écran : sa propre miniature
                Clip { id: "s".into(), path: text(&s), thumb: text(&s), size: 3, kind: "screenshot".into(), created: 2.0, ..Default::default() },
                // Fichier supprimé à la main avant le déplacement
                Clip { id: "z".into(), path: text(&old.join("Counter-Strike 2").join("supprime.mp4")), size: 7, created: 1.0, ..Default::default() },
            ],
        };
        std::fs::rename(&old, &new).unwrap();
        // Démarrage : dossier introuvable, disque présent → rien n'est retiré, l'index n'est pas réécrit
        assert!(!lib.check_folder(&old));
        assert_eq!(lib.clips.len(), 3, "fiches gardées comme pour un disque débranché");
        // Une fiche hors du dossier dont le fichier a disparu part toujours
        lib.clips.push(Clip { id: "x".into(), path: text(&root.join("ailleurs").join("x.mp4")), created: 0.5, ..Default::default() });
        assert!(lib.check_folder(&old));
        assert!(lib.get("x").is_none());
        // Nouveau dossier choisi dans les Réglages : mêmes fiches, rattachées
        lib.scan_with(&new, false);
        lib.sort();
        assert_eq!(lib.clips.len(), 3, "pas de doublon");
        let a2 = lib.get("a").unwrap();
        assert_eq!(a2.path, text(&new.join("Counter-Strike 2").join("CS2 3K 2026-11-15 01h48-36.mp4")));
        assert!(a2.favorite && a2.tags == vec!["Top".to_string()] && a2.markers.len() == 1, "favori, collection et repères gardés");
        let s2 = lib.get("s").unwrap();
        assert_eq!(s2.path, text(&new.join("Captures").join("Bureau 2026-11-15 01h50-00.png")));
        assert_eq!(s2.thumb, s2.path, "la miniature d'une capture suit son fichier");
        // Démarrage suivant (nouveau dossier) : la fiche du fichier vraiment supprimé part, les autres restent
        assert!(lib.check_folder(&new));
        assert_eq!(lib.clips.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["a", "s"]);
        assert!(!lib.check_folder(&new));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Audit du 2026-12-20 : library.json n'est jamais écrasé s'il n'a pas pu être lu ; un index abîmé est
    /// toujours gardé de côté avant la reconstruction.
    #[test]
    fn index_illisible_jamais_ecrase() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("rewind-test-index-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("library.json");
        let pause = std::time::Duration::from_millis(10);
        let aside = |why: &str| -> Vec<PathBuf> {
            std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.to_string_lossy().contains(&format!("library.{why}-"))).collect()
        };
        let clear = || {
            for e in std::fs::read_dir(&dir).unwrap().flatten() {
                let _ = std::fs::remove_file(e.path());
            }
        };
        // Absent : premier lancement
        let o = open_index(&path, 3, pause);
        assert!(o.clips.is_empty() && o.dirty && !o.hold);
        // Lisible
        let good = serde_json::to_vec(&vec![Clip { id: "a".into(), favorite: true, ..Default::default() }]).unwrap();
        std::fs::write(&path, &good).unwrap();
        let o = open_index(&path, 3, pause);
        assert!(o.clips.len() == 1 && o.clips[0].favorite && !o.dirty && !o.hold);
        // Verrouillé un instant (antivirus, sauvegarde) : relu après quelques essais, rien n'est perdu
        let lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        let unlock = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(60));
            drop(lock);
        });
        let o = open_index(&path, 40, pause);
        unlock.join().unwrap();
        assert!(o.clips.len() == 1 && !o.dirty && !o.hold, "relu après le verrou");
        // Verrouillé tout du long, impossible à renommer : gardé tel quel, rien ne sera écrit
        let lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        let o = open_index(&path, 3, pause);
        assert!(o.clips.is_empty() && !o.dirty && o.hold);
        drop(lock);
        assert_eq!(std::fs::read(&path).unwrap(), good, "ancien index intact");
        assert!(aside("illisible").is_empty());
        // Illisible mais renommable (partagé seulement pour la suppression) : mis de côté, puis reconstruit
        let lock = std::fs::OpenOptions::new().read(true).share_mode(4).open(&path).unwrap();
        let o = open_index(&path, 3, pause);
        drop(lock);
        assert!(o.clips.is_empty() && o.dirty && !o.hold);
        assert!(!path.exists());
        let kept = aside("illisible");
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read(&kept[0]).unwrap(), good, "ancien index gardé à côté");
        clear();
        // Abîmé : mis de côté (règle d'avant), reconstruit
        std::fs::write(&path, b"[{\"id\":\"a\",").unwrap();
        let o = open_index(&path, 3, pause);
        assert!(o.clips.is_empty() && o.dirty && !o.hold);
        assert_eq!(std::fs::read(&aside("abime")[0]).unwrap(), b"[{\"id\":\"a\",");
        clear();
        // Abîmé et impossible à renommer : une copie de ce qui a été lu est gardée
        std::fs::write(&path, b"pas du json").unwrap();
        let lock = std::fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
        let o = open_index(&path, 3, pause);
        drop(lock);
        assert!(o.dirty && !o.hold);
        assert!(path.exists(), "pas pu être renommé");
        assert_eq!(std::fs::read(&aside("abime")[0]).unwrap(), b"pas du json", "copie gardée");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Audit du 2026-12-20 : disparition en masse sous un même dossier (fiches gardées) contre suppressions
    /// isolées par l'Explorateur (fiches retirées comme avant).
    #[test]
    fn disparition_en_masse() {
        let folder = Path::new(r"C:\Videos\Rewind");
        let clip = |dir: &str, i: usize, created: f64| Clip { id: format!("{dir}{i}"), path: format!(r"{dir}\c{i}.mp4"), created, ..Default::default() };
        let cs2 = r"C:\Videos\Rewind\Counter-Strike 2";
        // Dossier recréé à 1 000 s ; anciens clips de 1 à 12 s, nouveaux à partir de 2 000 s
        let recreated = |d: &Path| (d == folder).then_some(1000.0);
        let old_folder = |_: &Path| Some(0.5);
        let run = |clips: &[Clip], missing: &[bool], created_at: &dyn Fn(&Path) -> Option<f64>| {
            vanished_together(clips, missing, folder, created_at).into_iter().map(|(f, kept)| (f.to_string_lossy().to_string(), kept.len())).collect::<Vec<_>>()
        };
        // 12 anciens introuvables, 1 nouveau (le clip qui a recréé le dossier) : plus de la moitié → gardés
        let mut clips: Vec<Clip> = (0..12).map(|i| clip(cs2, i, 1.0 + i as f64)).collect();
        clips.push(clip(cs2, 99, 2000.0));
        let mut missing: Vec<bool> = (0..13).map(|i| i < 12).collect();
        assert_eq!(run(&clips, &missing, &old_folder), vec![(folder.to_string_lossy().to_string(), 12)]);
        // Plus de nouveaux clips que d'anciens (longue session avant le redémarrage) : gardés car le dossier
        // a été créé après eux ; s'il est plus vieux que les clips, c'est un vrai ménage, retirés
        clips.extend((100..120).map(|i| clip(r"C:\Videos\Rewind\Valorant", i, 2000.0 + i as f64)));
        missing.extend([false; 20]);
        assert_eq!(run(&clips, &missing, &recreated).len(), 1, "dossier recréé après les clips disparus");
        assert!(run(&clips, &missing, &old_folder).is_empty(), "12 sur 33 dans un dossier plus ancien : ménage");
        // Moins de 10 : suppression isolée, toujours retirée (même si c'est tout le dossier)
        let few: Vec<Clip> = (0..9).map(|i| clip(cs2, i, 1.0)).collect();
        assert!(run(&few, &[true; 9], &recreated).is_empty());
        // Ancien emplacement hors du dossier des clips, renommé : son propre groupe
        let mut elsewhere: Vec<Clip> = (0..10).map(|i| clip(r"D:\Ancien\Counter-Strike 2", i, 5.0)).collect();
        elsewhere.extend((0..2).map(|i| clip(r"D:\Autre", i, 5.0)));
        let got = run(&elsewhere, &[true; 12], &old_folder);
        assert_eq!(got, vec![(r"D:\Ancien\Counter-Strike 2".to_string(), 10)], "les 2 de D:\\Autre restent des suppressions isolées");
        // Dates illisibles : seule la règle de la moitié joue
        let nan: Vec<Clip> = (0..10).map(|i| clip(cs2, i, f64::NAN)).chain((10..40).map(|i| clip(cs2, i, 3000.0))).collect();
        let missing: Vec<bool> = (0..40).map(|i| i < 10).collect();
        assert!(run(&nan, &missing, &recreated).is_empty());
    }

    /// Le scénario complet de l'audit du 2026-12-20 : dossier renommé pendant que Rewind tourne, recréé par le
    /// clip suivant, deuxième démarrage, puis rattachement quand le bon dossier est choisi.
    #[test]
    fn dossier_renomme_puis_recree_par_un_clip() {
        let root = std::env::temp_dir().join(format!("rewind-test-recree-{}", new_id()));
        let (folder, renamed) = (root.join("Rewind"), root.join("Rewind ancien"));
        let game = folder.join("Counter-Strike 2");
        std::fs::create_dir_all(&game).unwrap();
        let text = |p: &Path| p.to_string_lossy().to_string();
        let hour_ago = util::now() - 3600.0;
        let mut lib = Library { clips: vec![] };
        for i in 0..12 {
            let p = game.join(format!("CS2 kill {i}.mp4"));
            std::fs::write(&p, b"0123456789").unwrap();
            lib.clips.push(Clip {
                id: format!("old{i}"), path: text(&p), size: 10, kind: "auto".into(), created: hour_ago + i as f64, favorite: i == 0,
                markers: vec![Marker { time: 2.0, kind: "kill".into(), label: "Kill".into() }], ..Default::default()
            });
        }
        lib.sort();
        std::fs::rename(&folder, &renamed).unwrap();
        // 1er démarrage : dossier introuvable, tout est gardé
        assert!(!lib.check_folder(&folder));
        assert_eq!(lib.clips.len(), 12);
        // Pendant la session, 15 clips recréent le dossier (plus que les anciens : la moitié ne suffit plus)
        std::fs::create_dir_all(&game).unwrap();
        for i in 0..15 {
            let p = game.join(format!("CS2 nouveau {i}.mp4"));
            std::fs::write(&p, b"abc").unwrap();
            lib.insert_sorted(Clip { id: format!("new{i}"), path: text(&p), size: 3, created: util::now() + i as f64, ..Default::default() });
        }
        // 2e démarrage : le dossier existe de nouveau ; les 12 anciennes fiches sont gardées, rien n'est réécrit
        assert!(!lib.check_folder(&folder), "aucune fiche retirée");
        assert_eq!(lib.clips.len(), 27);
        // Le bon dossier est choisi : les anciennes fiches sont rattachées, avec favori et repères
        lib.scan_with(&renamed, false);
        lib.sort();
        assert_eq!(lib.clips.len(), 27, "pas de doublon");
        let first = lib.get("old0").unwrap();
        assert_eq!(first.path, text(&renamed.join("Counter-Strike 2").join("CS2 kill 0.mp4")));
        assert!(first.favorite && first.markers.len() == 1);
        // Démarrage suivant avec ce dossier : tout est là, rien ne part
        assert!(!lib.check_folder(&renamed));
        assert_eq!(lib.clips.len(), 27);
        // Une suppression isolée par l'Explorateur, elle, part comme avant
        std::fs::remove_file(renamed.join("Counter-Strike 2").join("CS2 kill 5.mp4")).unwrap();
        assert!(lib.check_folder(&renamed));
        assert!(lib.get("old5").is_none() && lib.clips.len() == 26);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Audit du 2026-12-20 : un « Non » à la question de Windows (renvoie 0 avec `fAnyOperationsAborted`) n'est
    /// plus pris pour une réussite, et rien n'est réessayé après une annulation.
    #[test]
    fn corbeille_annulee() {
        assert!(shell_result(0, false).is_ok());
        for (code, aborted) in [(0, true), (1223, false), (0x75, false)] {
            let e = shell_result(code, aborted).unwrap_err();
            assert!(e.is::<Cancelled>() && e.to_string().contains("fichier gardé"), "{code}");
        }
        let e = shell_result(32, true).unwrap_err();
        assert!(!e.is::<Cancelled>() && e.to_string().contains("code 32"), "erreur (fichier ouvert) : réessayée seule comme avant");

        use std::cell::RefCell;
        let disk: RefCell<HashSet<String>> = RefCell::new(["a", "b", "c"].iter().map(|s| format!(r"C:\c\{s}.mp4")).collect());
        let calls = RefCell::new(Vec::new());
        let exists = |p: &Path| disk.borrow().contains(&p.to_string_lossy().to_string());
        let names = ["a", "b", "c"].map(|s| format!(r"C:\c\{s}.mp4"));
        let paths: Vec<&Path> = names.iter().map(|s| Path::new(s.as_str())).collect();
        // « Non » pendant l'envoi groupé, après « a » : b et c gardés, sans nouvel essai
        let refuse_b = |batch: &[&Path]| -> Result<()> {
            calls.borrow_mut().push(batch.len());
            for p in batch {
                if p.ends_with("b.mp4") {
                    return Err(Cancelled.into());
                }
                disk.borrow_mut().remove(&p.to_string_lossy().to_string());
            }
            Ok(())
        };
        let res = trash_files(&paths, &exists, &refuse_b);
        assert!(res[0].is_ok(), "parti avant l'annulation");
        assert!(res[1].as_ref().unwrap_err().is::<Cancelled>() && res[2].as_ref().unwrap_err().is::<Cancelled>());
        assert_eq!(*calls.borrow(), vec![3], "aucun essai fichier par fichier");
        assert!(disk.borrow().contains(r"C:\c\b.mp4") && disk.borrow().contains(r"C:\c\c.mp4"));
        // Annulation pendant les essais un par un (après une autre erreur) : le reste n'est plus tenté
        calls.borrow_mut().clear();
        let busy_then_no = |batch: &[&Path]| -> Result<()> {
            calls.borrow_mut().push(batch.len());
            if batch.len() > 1 {
                bail!("code 32");
            }
            Err(Cancelled.into())
        };
        let res = trash_files(&paths[1..], &exists, &busy_then_no);
        assert!(res.iter().all(|r| r.as_ref().unwrap_err().is::<Cancelled>()));
        assert_eq!(*calls.borrow(), vec![2, 1], "le lot, puis « b » seul (« Non »), et plus rien");
    }

    /// Audit du 2026-12-20 : index gardé tel quel (illisible au démarrage) : renommer est refusé d'emblée, et
    /// rien n'est écrit (le fichier du clip garde son nom).
    #[test]
    fn index_garde_tel_quel_renommer_refuse() {
        let dir = std::env::temp_dir().join(format!("rewind-test-garde-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("clip.mp4");
        std::fs::write(&file, b"x").unwrap();
        let mut lib = Library { clips: vec![Clip { id: "a".into(), path: file.to_string_lossy().to_string(), title: "clip".into(), ..Default::default() }] };
        hold_in_this_test(true);
        let err = lib.rename("a", "nouveau nom").unwrap_err().to_string();
        let saved = lib.save();
        hold_in_this_test(false);
        assert!(err.contains("prochain lancement"), "{err}");
        assert!(file.is_file() && !dir.join("nouveau nom.mp4").exists(), "fichier pas renommé");
        assert_eq!(lib.clips[0].title, "clip");
        assert!(saved.is_err(), "rien n'est écrit");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Audit du 2026-12-20 : écriture mise sur le disque avant le remplacement, et copie de secours de la
    /// version d'avant, relue si library.json est absent, vide, rempli de zéros (coupure de courant) ou abîmé.
    #[test]
    fn copie_de_secours_de_l_index() {
        let dir = std::env::temp_dir().join(format!("rewind-test-secours-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("library.json");
        let bak = backup_path(&path);
        let pause = std::time::Duration::from_millis(10);
        let v1 = vec![Clip { id: "a".into(), favorite: true, ..Default::default() }];
        let v2 = vec![Clip { id: "a".into(), favorite: true, ..Default::default() }, Clip { id: "b".into(), ..Default::default() }];
        let ids = |o: &Opened| o.clips.iter().map(|c| c.id.clone()).collect::<Vec<_>>();
        // Premier enregistrement (pas encore de version bonne sur le disque) : pas de copie de secours
        write_index(&path, &v1, false).unwrap();
        assert!(!bak.exists());
        let o = open_index(&path, 3, pause);
        assert!(o.good && !o.dirty && ids(&o) == ["a"]);
        // Enregistrement suivant : la version d'avant devient la copie de secours
        write_index(&path, &v2, true).unwrap();
        assert_eq!(serde_json::from_slice::<Vec<Clip>>(&std::fs::read(&bak).unwrap()).unwrap(), v1);
        assert_eq!(ids(&open_index(&path, 3, pause)), ["a", "b"]);
        assert!(!path.with_extension("json.tmp").exists());
        // Coupure de courant : library.json vide, puis rempli de zéros → mis de côté (jamais effacé), copie relue
        for broken in [Vec::new(), vec![0u8; 4096]] {
            std::fs::write(&path, &broken).unwrap();
            let o = open_index(&path, 3, pause);
            assert!(o.dirty && !o.hold && !o.good);
            assert_eq!(ids(&o), ["a"], "repris de la copie de secours");
            let aside: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.to_string_lossy().contains("library.abime-")).collect();
            assert!(aside.iter().any(|p| std::fs::read(p).unwrap() == broken), "original abîmé gardé de côté");
            for p in aside {
                std::fs::remove_file(p).unwrap();
            }
        }
        // Absent (coupure entre deux renommages) : copie relue
        assert!(!path.exists());
        let o = open_index(&path, 3, pause);
        assert!(o.dirty && ids(&o) == ["a"]);
        // Illisible et impossible à renommer : gardé tel quel, la copie sert pendant la session
        write_index(&path, &v2, false).unwrap();
        {
            use std::os::windows::fs::OpenOptionsExt;
            let lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
            let o = open_index(&path, 3, pause);
            drop(lock);
            assert!(o.hold && ids(&o) == ["a"]);
        }
        // Copie de secours abîmée elle aussi : reconstruction depuis le dossier, les deux fichiers restent
        std::fs::write(&path, b"{").unwrap();
        std::fs::write(&bak, b"[").unwrap();
        let o = open_index(&path, 3, pause);
        assert!(o.clips.is_empty() && o.dirty);
        assert_eq!(std::fs::read(&bak).unwrap(), b"[");
        let _ = std::fs::remove_dir_all(&dir);
    }
}