// Studio v2 : état du projet ouvert, actions d'édition avec annuler / rétablir, projets enregistrés.
import { api, type Clip, type Filmstrip, type InputEvent, type MediaInfo, type Waveform } from "../api";
import { app } from "../state.svelte";
import { t } from "../i18n.svelte";
import {
  type AudioItem, type Format, type FxKind, type FxLayer, type Kf, type Layer, type Piece, type Project, type Track, type Transition, type TextStyle, type VideoLayer,
  clampSpeed, defaultKeys, frameSize, fromLegacy, layout, newAudio, newBlur, newFx, newMediaLayer, newProject, newText,
  localAt, normalizePiece, outLen, projectTotal, srcAt, uid,
} from "./model";
import { anchorItems, reanchor, remapZoom, timingKey, type Anchor } from "./ripple";
import { KEEP_KILLS_DEFAULT, killPassages, killTimes, momentsOf, type KeepKills, type KillFx, type Moment } from "./killfx";

export const TRANSITIONS: { id: Transition; label: string; hint: string }[] = [
  { id: "none", label: "Aucune", hint: "Coupe sèche" },
  { id: "fade", label: "Fondu", hint: "Les deux images se mélangent" },
  { id: "black", label: "Noir", hint: "Passage par le noir" },
  { id: "white", label: "Flash", hint: "Éclair blanc" },
  { id: "zoom", label: "Zoom", hint: "Plongée dans l'image" },
  { id: "slide", label: "Glisser", hint: "L'image suivante pousse la précédente" },
  { id: "wipe", label: "Balayage", hint: "Rideau de droite à gauche" },
];
export const SPEEDS = [0.25, 0.5, 0.75, 1, 1.25, 1.5, 2, 3, 4];

export function fmtTime(s: number, precise = false): string {
  if (!isFinite(s) || s < 0) s = 0;
  const m = Math.floor(s / 60);
  const sec = s - m * 60;
  if (precise) return `${m}:${sec.toFixed(2).padStart(5, "0")}`;
  return `${m}:${Math.floor(sec).toString().padStart(2, "0")}`;
}

const IMG = ["png", "jpg", "jpeg", "webp", "bmp"];
const VID = ["mp4", "mkv", "mov", "webm", "avi"];
const AUD = ["mp3", "wav", "ogg", "m4a", "aac", "flac", "opus", "wma"];
export const extOf = (p: string) => (p.split(".").pop() ?? "").toLowerCase();
export const baseName = (p: string) => (p.split(/[\\/]/).pop() ?? "").replace(/\.[^.]+$/, "");

// ---------------------------------------------------------------------------
// Infos des médias (pistes, vignettes, forme d'onde, touches), chargées une fois par fichier
// ---------------------------------------------------------------------------
class MediaCache {
  info = $state.raw<Record<string, MediaInfo>>({});
  strips = $state.raw<Record<string, Filmstrip>>({});
  waves = $state.raw<Record<string, Waveform>>({});
  inputs = $state.raw<Record<string, InputEvent[]>>({});
  labels = $state.raw<Record<string, string>>({});
  private asked = new Set<string>();
  /** Analyses lancées au plus deux à la fois, dans l'ordre de la frise (audit 0.4.12 : ouvrir le
   *  Studio demandait d'un coup infos, formes d'onde, vignettes et kill feed de tous les morceaux). */
  private queue: (() => void)[] = [];
  private running = 0;
  private run<T>(job: () => Promise<T>): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      const go = () => {
        this.running++;
        job().then(resolve, reject).finally(() => {
          this.running--;
          this.queue.shift()?.();
        });
      };
      if (this.running < 2) go();
      else this.queue.push(go);
    });
  }
  /** Échec : la demande pourra être refaite plus tard (avant, l'échec restait gardé pour toujours). */
  private retryLater(key: string) {
    setTimeout(() => this.asked.delete(key), 30_000);
  }
  /** Fichier modifié sur place (« Raccourcir ») : ses infos seront relues. */
  forget(path: string, clipId = "") {
    for (const k of [...this.asked]) if (k === path || k.endsWith(":" + path)) this.asked.delete(k);
    // Touches à l'écran : recoupées avec le fichier, à relire aussi
    if (clipId) {
      this.asked.delete("inputs:" + clipId);
      const { [clipId]: _, ...rest } = this.inputs;
      this.inputs = rest;
    }
    const drop = <T,>(r: Record<string, T>) => {
      if (!(path in r)) return r;
      const c = { ...r };
      delete c[path];
      return c;
    };
    this.info = drop(this.info);
    this.strips = drop(this.strips);
    this.waves = drop(this.waves);
    this.stems = drop(this.stems);
    this.feed = drop(this.feed);
  }

  loadInputs(clipId: string) {
    const key = "inputs:" + clipId;
    if (!clipId || this.asked.has(key)) return;
    this.asked.add(key);
    api.clipInputs(clipId).then((l) => (this.inputs = { ...this.inputs, [clipId]: l ?? [] })).catch(() => {});
    if (!this.asked.has("labels")) {
      this.asked.add("labels");
      api.keyLabels().then((l) => (this.labels = l ?? {})).catch(() => {});
    }
  }
  /** Fichiers introuvables (déplacés ou supprimés) : signalés dans la frise et l'aperçu. */
  missing = $state.raw<Record<string, boolean>>({});
  load(path: string) {
    if (!path || this.asked.has(path)) return;
    this.asked.add(path);
    this.run(() => api.mediaInfo(path))
      .then((i) => i && (this.info = { ...this.info, [path]: i }))
      .catch((e) => {
        if (/introuvable|not found|does not exist/i.test(String(e))) this.missing = { ...this.missing, [path]: true };
        else this.retryLater(path);
      });
    this.run(() => api.mediaWaveform(path)).then((w) => w && (this.waves = { ...this.waves, [path]: w })).catch(() => {});
  }
  loadStrip(path: string) {
    const key = "strip:" + path;
    if (!path || this.asked.has(key)) return;
    this.asked.add(key);
    this.run(() => api.mediaFilmstrip(path)).then((s) => s && (this.strips = { ...this.strips, [path]: s })).catch(() => this.retryLater(key));
  }
  /** Pistes son séparées en fichiers (aperçu des volumes par piste), demandées au premier besoin. */
  stems = $state.raw<Record<string, string[]>>({});
  loadStems(path: string) {
    const key = "stems:" + path;
    if (!path || this.asked.has(key)) return;
    this.asked.add(key);
    this.run(() => api.mediaStems(path)).then((s) => (this.stems = { ...this.stems, [path]: s ?? [] })).catch(() => {
      this.stems = { ...this.stems, [path]: [] };
      this.retryLater(key);
    });
  }
  /** Kill feed de CS2 : moments où tes kills apparaissent (secondes dans le fichier), analysé une fois par clip. */
  feed = $state.raw<Record<string, number[]>>({});
  feedBusy = $state.raw<Record<string, boolean>>({});
  loadFeed(path: string) {
    const key = "feed:" + path;
    if (!path || this.asked.has(key)) return;
    this.asked.add(key);
    this.feedBusy = { ...this.feedBusy, [path]: true };
    this.run(() => api.mediaKillfeed(path))
      .then((k) => (this.feed = { ...this.feed, [path]: k ?? [] }))
      .catch(() => {
        this.feed = { ...this.feed, [path]: [] };
        this.retryLater(key);
      })
      .finally(() => (this.feedBusy = { ...this.feedBusy, [path]: false }));
  }
  /** Pistes séparées d'un clip (sans la piste de mixage) ; vide si une seule piste. */
  separateTracks(path: string): string[] {
    const tr = this.info[path]?.tracks ?? [];
    return tr.length > 1 ? tr.slice(1) : [];
  }
}
export const media = new MediaCache();

export type Sel =
  | { type: "piece"; id: string }
  | { type: "layer"; id: string }
  | { type: "audio"; id: string }
  | { type: "keys" }
  | null;

export type ProjectMeta = { id: string; name: string; updated: number; duration: number; thumb: string; pieces: number };

const LEGACY_KEY = "rewind.studio.v2";
const LAST_KEY = "rewind.studio.last";
const FOLLOW_KEY = "rewind.studio.follow";
/**
 * Geste en cours (glisser, curseur) : accroches prises au début, réutilisées tant qu'il dure.
 * `held` : geste tenu à la souris (rognage…) : il ne s'arrête qu'au lâcher (`endGesture`), même après une pause.
 * `stash` : éléments dont tout le passage a été coupé pendant ce geste (retirés ; ils reviennent si on rallonge).
 */
type Gesture = {
  anchors: Map<string, Anchor>;
  pieces: Map<string, Piece>;
  key: string;
  at: number;
  held: boolean;
  stash: { track: string; index: number; item: Layer | AudioItem }[];
  emptied: Set<string>;
};
function loadFollow(): boolean {
  try { return localStorage.getItem(FOLLOW_KEY) !== "0"; } catch { return true; }
}

class StudioStore {
  project = $state<Project>(newProject());
  /** Tête de lecture (secondes du montage) */
  t = $state(0);
  playing = $state(false);
  sel = $state<Sel>(null);
  /** Jonction choisie (index du morceau qui suit la transition) */
  junction = $state<number | null>(null);
  zoom = $state(1);
  snap = $state(true);
  hint = $state("");
  canUndo = $state(false);
  canRedo = $state(false);
  saved = $state(true);
  loaded = $state(false);
  projects = $state<ProjectMeta[]>([]);
  /** Textes, effets, médias, bruitages et voix off restent sur le même moment de la vidéo quand elle change de durée */
  follow = $state(loadFollow());
  /** Enregistrement de voix off en cours (heure de départ dans le montage) */
  recording = $state<{ at: number; since: number } | null>(null);

  lay = $derived(layout(this.project.pieces));
  total = $derived(projectTotal(this.project, this.lay));
  frame = $derived(frameSize(this.project.format));

  private history: string[] = [];
  private future: string[] = [];
  /** Accroches prises au début d'un geste (glisser, curseur) : réutilisées tant qu'il dure */
  private gesture: Gesture | null = null;
  private hintTimer: ReturnType<typeof setTimeout> | undefined;
  private saveTimer: ReturnType<typeof setTimeout> | undefined;

  get pieces() {
    return this.project.pieces;
  }

  // ----- sélection -----
  get piece(): Piece | null {
    const s = this.sel;
    return s?.type === "piece" ? this.project.pieces.find((p) => p.uid === s.id) ?? null : null;
  }
  get pieceIndex(): number {
    const s = this.sel;
    return s?.type === "piece" ? this.project.pieces.findIndex((p) => p.uid === s.id) : -1;
  }
  get layer(): Layer | null {
    const s = this.sel;
    if (s?.type !== "layer") return null;
    for (const tr of this.project.tracks) if (tr.kind === "layer") for (const l of tr.items) if (l.uid === s.id) return l;
    return null;
  }
  get audio(): AudioItem | null {
    const s = this.sel;
    if (s?.type !== "audio") return null;
    for (const tr of this.project.tracks) if (tr.kind === "audio") for (const a of tr.items) if (a.uid === s.id) return a;
    return null;
  }
  trackOf(id: string): Track | null {
    return this.project.tracks.find((tr) => (tr.items as { uid: string }[]).some((i) => i.uid === id)) ?? null;
  }
  select(sel: Sel) {
    this.sel = sel;
    if (sel) this.junction = null;
  }

  say(text: string) {
    this.hint = t(text);
    clearTimeout(this.hintTimer);
    this.hintTimer = setTimeout(() => (this.hint = ""), 2600);
  }

  // ----- historique -----
  snapshot() {
    this.endGesture();
    this.history.push(JSON.stringify(this.project));
    if (this.history.length > 150) this.history.shift();
    this.future = [];
    this.canUndo = true;
    this.canRedo = false;
  }
  private restore(s: string) {
    this.project = JSON.parse(s);
    const sel = this.sel;
    if (sel && sel.type !== "keys") {
      const id = sel.id;
      const alive = this.project.pieces.some((p) => p.uid === id) || this.project.tracks.some((tr) => (tr.items as { uid: string }[]).some((i) => i.uid === id));
      if (!alive) this.sel = null;
    }
    this.clampT();
    this.changed();
  }
  undo() {
    const prev = this.history.pop();
    if (!prev) return;
    this.future.push(JSON.stringify(this.project));
    this.restore(prev);
    this.canUndo = this.history.length > 0;
    this.canRedo = true;
    this.say("Action annulée");
  }
  redo() {
    const next = this.future.pop();
    if (!next) return;
    this.history.push(JSON.stringify(this.project));
    this.restore(next);
    this.canUndo = true;
    this.canRedo = this.future.length > 0;
    this.say("Action rétablie");
  }
  /** Modification : historique + sauvegarde automatique. */
  edit(f: (p: Project) => void, record = true) {
    if (record) this.snapshot();
    // Accroche des éléments à l'image AVANT le changement (au début du geste s'il y en a un en cours)
    const now = Date.now();
    if (!this.gesture || (!this.gesture.held && now - this.gesture.at > 2000)) {
      this.endGesture();
      this.gesture = this.newGesture(false);
    }
    this.gesture.at = now;
    f(this.project);
    if (timingKey(this.project.pieces) !== this.gesture.key) this.followImage(this.gesture);
    this.project = { ...this.project, updated: Date.now() / 1000 };
    if (record) this.endGesture();
    this.changed();
  }
  private newGesture(held: boolean): Gesture {
    return {
      anchors: this.follow ? anchorItems(this.project) : new Map(),
      pieces: new Map(this.project.pieces.map((x) => [x.uid, { ...x, ramp: x.ramp ? { ...x.ramp } : null, killRamps: (x.killRamps ?? []).map((r) => ({ ...r })), curve: (x.curve ?? []).map((k) => ({ ...k })), zoom: [...x.zoom] }])),
      key: timingKey(this.project.pieces),
      at: Date.now(),
      held,
      stash: [],
      emptied: new Set(),
    };
  }
  /** Début d'un geste tenu à la souris (rognage, glisser) : une seule entrée d'historique jusqu'au lâcher. */
  beginGesture() {
    this.snapshot();
    this.gesture = this.newGesture(true);
  }
  /** Fin du geste : les pistes vidées par un passage coupé disparaissent. */
  endGesture() {
    const g = this.gesture;
    this.gesture = null;
    if (!g?.emptied.size) return;
    const gone = this.project.tracks.filter((tr) => g.emptied.has(tr.id) && !tr.items.length);
    if (!gone.length) return;
    this.project = { ...this.project, tracks: this.project.tracks.filter((tr) => !gone.includes(tr)) };
    this.changed();
  }
  /** La vidéo a changé de durée : zooms des morceaux et éléments liés restent sur la même image. */
  private followImage(g: Gesture) {
    const pr = this.project;
    pr.pieces = pr.pieces.map((x) => {
      const b = g.pieces.get(x.uid);
      const timing = b && (b.speed !== x.speed || b.start !== x.start || JSON.stringify(b.ramp) !== JSON.stringify(x.ramp) || JSON.stringify(b.killRamps) !== JSON.stringify(x.killRamps) || JSON.stringify(b.curve ?? []) !== JSON.stringify(x.curve ?? []));
      return timing ? { ...x, zoom: remapZoom(b, { ...x, zoom: b.zoom }) } : x;
    });
    if (!this.follow) return;
    // Éléments retirés plus tôt dans ce geste : remis à leur place, puis recalés comme les autres
    for (const st of [...g.stash].sort((a, b) => a.index - b.index)) {
      const tr = pr.tracks.find((x) => x.id === st.track);
      if (tr) (tr.items as (Layer | AudioItem)[]).splice(Math.min(st.index, tr.items.length), 0, st.item);
    }
    const had = g.stash.length > 0;
    g.stash = [];
    const cut = new Set(reanchor(pr, g.anchors, new Set(g.pieces.keys())));
    if (!cut.size) {
      if (had) this.hint = ""; // rallongé : plus rien de retiré
      return;
    }
    // Tout leur passage a été coupé (flash, zoom, son d'un kill retiré…) : ils partent avec lui au lieu de
    // s'empiler au bord du morceau. Ctrl+Z les rend (le geste entier est une seule action).
    for (const tr of pr.tracks) {
      const items = tr.items as (Layer | AudioItem)[];
      for (let i = items.length - 1; i >= 0; i--) {
        if (!cut.has(items[i].uid)) continue;
        g.stash.push({ track: tr.id, index: i, item: items[i] });
        items.splice(i, 1);
      }
      if (!items.length) g.emptied.add(tr.id);
    }
    this.say(t(cut.size > 1 ? "{n} éléments du passage coupé retirés · Ctrl+Z pour annuler" : "{n} élément du passage coupé retiré · Ctrl+Z pour annuler", { n: cut.size }));
  }
  setFollow(on: boolean) {
    this.follow = on;
    try { localStorage.setItem(FOLLOW_KEY, on ? "1" : "0"); } catch {}
    this.say(on ? "Textes et effets liés à l'image" : "Textes et effets fixes : ils ne suivent plus la vidéo");
  }

  // ----- projets -----
  private changed() {
    this.saved = false;
    clearTimeout(this.saveTimer);
    this.saveTimer = setTimeout(() => this.saveNow(), 700);
  }
  /** Sauvegardes à la file (audit 0.4.12) : deux sauvegardes du même projet ne se croisent plus. */
  private saveChain: Promise<void> = Promise.resolve();
  /** Projets supprimés : une sauvegarde retardée ne les fait pas revenir. */
  private deleted = new Set<string>();
  /** Projets déjà écrits sur le disque pendant cette session */
  private written = new Set<string>();
  saveNow(): Promise<void> {
    clearTimeout(this.saveTimer);
    const p = this.project;
    const json = JSON.stringify(p);
    const known = this.written.has(p.id) || this.projects.some((x) => x.id === p.id);
    this.saveChain = this.saveChain.then(async () => {
      // Un projet vide et jamais enregistré n'est pas gardé (pas de liste remplie de « Montage » vides).
      // Un projet existant vidé est bien enregistré vide (avant, son ancien contenu revenait).
      if ((!p.pieces.length && !p.tracks.length && !known) || this.deleted.has(p.id)) {
        this.saved = true;
        return;
      }
      try {
        await api.projectSave(p.id, json);
        this.written.add(p.id);
        this.saved = true;
        try { localStorage.setItem(LAST_KEY, p.id); } catch {}
      } catch (e) {
        this.saved = false;
        this.say(t("Projet non enregistré : {e}", { e: String(e) }));
      }
    });
    return this.saveChain;
  }
  async refreshList() {
    this.projects = (await api.projectsList().catch(() => [])) ?? [];
  }
  /** Premier affichage : rouvre le dernier projet (ou reprend l'ancien montage d'avant la 0.3.0). */
  async init() {
    if (this.loaded) return;
    this.loaded = true;
    await this.refreshList();
    try {
      const old = localStorage.getItem(LEGACY_KEY);
      if (old) {
        const p = fromLegacy(JSON.parse(old));
        if (p) {
          await api.projectSave(p.id, JSON.stringify(p));
          await this.refreshList();
        }
        localStorage.removeItem(LEGACY_KEY);
      }
    } catch {}
    let last = "";
    try { last = localStorage.getItem(LAST_KEY) ?? ""; } catch {}
    const pick = this.projects.find((p) => p.id === last) ?? this.projects[0];
    if (pick && !this.project.pieces.length && !this.project.tracks.length) await this.open(pick.id);
  }
  async open(id: string) {
    await this.saveNow();
    try {
      const json = await api.projectLoad(id);
      const p = JSON.parse(json) as Project;
      p.pieces = (p.pieces ?? []).map(normalizePiece);
      p.tracks = p.tracks ?? [];
      p.keys = p.keys ?? defaultKeys(p.format ?? "16:9");
      this.project = p;
      this.resetView();
      try { localStorage.setItem(LAST_KEY, id); } catch {}
    } catch (e) {
      this.say(t("Projet illisible : {e}", { e: String(e) }));
    }
  }
  async create(name = "Montage") {
    await this.saveNow();
    this.project = newProject(name);
    this.resetView();
    await this.refreshList();
  }
  async remove(id: string) {
    this.deleted.add(id);
    if (this.project.id === id) clearTimeout(this.saveTimer);
    // Après les sauvegardes déjà parties : la suppression passe en dernier
    await this.saveChain;
    await api.projectDelete(id).catch(() => {});
    if (this.project.id === id) {
      this.project = newProject();
      this.resetView();
    }
    await this.refreshList();
  }
  private resetView() {
    this.t = 0;
    this.playing = false;
    this.sel = null;
    this.junction = null;
    this.history = [];
    this.future = [];
    this.canUndo = this.canRedo = false;
    this.saved = true;
  }
  rename(name: string) {
    this.edit((p) => (p.name = name || "Montage"), false);
  }
  setFormat(f: Format) {
    if (this.project.format === f) return;
    this.edit((p) => {
      p.format = f;
      p.keys = { ...defaultKeys(f), on: p.keys.on };
    });
    this.say(t("Format {f}", { f }));
  }

  // ----- temps -----
  clampT() {
    this.t = Math.max(0, Math.min(this.t, Math.max(0, this.total - 0.001)));
  }
  seek(t: number) {
    this.t = Math.max(0, Math.min(t, Math.max(0, this.total - 0.001)));
  }
  /** Morceau affiché à l'instant t (pendant une transition : celui qui arrive). */
  indexAt(t: number): number {
    const { offsets } = this.lay;
    let k = -1;
    for (let i = 0; i < offsets.length; i++) if (offsets[i] <= t + 1e-6) k = i;
    if (k >= 0 && t > offsets[k] + this.lay.lens[k] + 1e-6) return -1; // après la fin de la piste principale
    return k;
  }
  /** Heure dans le clip d'origine pour le morceau i à l'instant t du montage. */
  srcTime(i: number, t: number): number {
    const p = this.project.pieces[i];
    if (!p) return 0;
    return srcAt(p, t - this.lay.offsets[i]);
  }
  /** Limites (coupes, débuts et fins de calques) pour sauter de l'une à l'autre. */
  cuts(): number[] {
    const out = new Set<number>([0]);
    this.lay.offsets.forEach((o, i) => {
      out.add(+o.toFixed(3));
      out.add(+(o + this.lay.lens[i]).toFixed(3));
    });
    for (const tr of this.project.tracks) for (const it of tr.items) {
      out.add(+it.at.toFixed(3));
      out.add(+(it.at + it.dur).toFixed(3));
    }
    return [...out].sort((a, b) => a - b);
  }
  jumpCut(dir: 1 | -1) {
    const c = this.cuts();
    const next = dir > 0 ? c.find((x) => x > this.t + 0.02) : [...c].reverse().find((x) => x < this.t - 0.02);
    if (next !== undefined) this.seek(next);
  }

  /**
   * Clips déplacés (autre dossier, autre disque) : le montage retrouve ses fichiers dans la bibliothèque,
   * par l'identifiant du clip, sinon par le nom du fichier. Rien ne change si tout est déjà à sa place.
   */
  relink() {
    const clips = app.clips;
    if (!clips.length) return;
    const fileOf = (p: string) => (p.split(/[\\/]/).pop() ?? "").toLowerCase();
    const known = new Set(clips.map((c) => c.path.toLowerCase()));
    const byId = new Map(clips.map((c) => [c.id, c]));
    const byName = new Map(clips.map((c) => [fileOf(c.path), c]));
    let changed = false;
    const pieces = this.project.pieces.map((p) => {
      if (known.has(p.path.toLowerCase())) return p;
      const c = (p.clipId && byId.get(p.clipId)) || byName.get(fileOf(p.path));
      if (!c || c.path === p.path) return p;
      changed = true;
      return { ...p, path: c.path, clipId: c.id, thumb: c.thumb || p.thumb, markers: p.markers.length ? p.markers : c.markers };
    });
    const tracks = this.project.tracks.map((tr) => {
      if (tr.kind !== "layer") return tr;
      const items = tr.items.map((l) => {
        if (l.kind !== "video" || known.has(l.path.toLowerCase())) return l;
        const c = byName.get(fileOf(l.path));
        if (!c) return l;
        changed = true;
        return { ...l, path: c.path };
      });
      return { ...tr, items };
    });
    if (!changed) return;
    this.edit((pr) => {
      pr.pieces = pieces;
      pr.tracks = tracks as Track[];
    }, false);
    this.say("Clips déplacés retrouvés : le montage utilise leur nouvel emplacement");
  }

  // ----- piste principale -----
  piecesFrom(clips: Clip[]): Piece[] {
    return clips
      .filter((c) => c.kind !== "screenshot" && c.duration > 0.1)
      .map((c) => normalizePiece({ clipId: c.id, path: c.path, title: c.title, game: c.game, thumb: c.thumb, srcDur: c.duration, start: 0, end: c.duration, markers: c.markers }));
  }
  insertClips(clips: Clip[], at = this.project.pieces.length) {
    const pieces = this.piecesFrom(clips);
    if (!pieces.length) return;
    this.edit((p) => {
      const list = [...p.pieces];
      list.splice(Math.max(0, Math.min(at, list.length)), 0, ...pieces);
      p.pieces = list;
      if (list.length === pieces.length && (p.name === "Montage" || !p.name)) p.name = pieces[0].title;
    });
    this.select({ type: "piece", id: pieces[pieces.length - 1].uid });
    for (const pc of pieces) media.load(pc.path);
    this.say(pieces.length > 1 ? t("{n} clips ajoutés", { n: pieces.length }) : t("« {x} » ajouté", { x: pieces[0].title }));
  }
  updatePiece(id: string, patch: Partial<Piece>, record = true) {
    this.edit((p) => (p.pieces = p.pieces.map((x) => (x.uid === id ? { ...x, ...patch } : x))), record);
  }
  movePiece(from: number, to: number) {
    if (from === to || from < 0 || from >= this.project.pieces.length) return;
    this.edit((p) => {
      const list = [...p.pieces];
      const [x] = list.splice(from, 1);
      list.splice(Math.max(0, Math.min(to, list.length)), 0, x);
      p.pieces = list;
    });
    this.say("Morceau déplacé");
  }
  setSpeed(v: number, id = this.piece?.uid) {
    if (!id) return;
    // Une vitesse fixe remplace la courbe de vitesse
    this.updatePiece(id, { speed: clampSpeed(v), curve: [] });
    this.say(t("Vitesse {v}×", { v }));
  }
  setTransition(k: number, type: Transition, dur?: number) {
    const p = this.project.pieces[k - 1];
    if (!p || k >= this.project.pieces.length) return;
    this.updatePiece(p.uid, { transition: type, transitionDur: dur ?? p.transitionDur ?? 0.5 });
    this.say(type === "none" ? t("Transition retirée") : t("Transition « {x} »", { x: t(TRANSITIONS.find((x) => x.id === type)?.label ?? "") }));
  }
  setTransitionAll(type: Transition) {
    if (this.project.pieces.length < 2) return;
    this.edit((p) => (p.pieces = p.pieces.map((x, i) => (i < p.pieces.length - 1 ? { ...x, transition: type } : x))));
    this.say(type === "none" ? "Transitions retirées" : "Transition appliquée partout");
  }
  /** Arrêt sur image : coupe le morceau à la tête de lecture et y insère l'image figée (2 s). */
  freezeFrame(hold = 2) {
    const i = this.indexAt(this.t);
    const p = this.project.pieces[i];
    if (!p || p.kind === "freeze") return;
    const cut = this.srcTime(i, this.t);
    const frozen = normalizePiece({ ...p, uid: uid(), kind: "freeze", start: cut, end: Math.min(p.srcDur, cut + 0.05), hold, ramp: null, killRamps: [], curve: [], zoom: [], transition: "none" });
    this.edit((pr) => {
      const list = [...pr.pieces];
      if (cut - p.start < 0.1) list.splice(i, 0, frozen);
      else if (p.end - cut < 0.1) list.splice(i + 1, 0, frozen);
      else {
        const a: Piece = { ...p, end: cut, transition: "none", ramp: rampIn(p, p.start, cut), killRamps: killRampsIn(p, p.start, cut) };
        const b: Piece = { ...p, uid: uid(), start: cut, ramp: rampIn(p, cut, p.end), killRamps: killRampsIn(p, cut, p.end) };
        list.splice(i, 1, a, frozen, b);
      }
      pr.pieces = list;
    });
    this.select({ type: "piece", id: frozen.uid });
    this.say("Arrêt sur image ajouté");
  }

  /**
   * Garde le morceau sous la tête de lecture à partir d'elle (« start ») ou jusqu'à elle (« end ») :
   * la façon la plus simple de raccourcir (touches Q et W). La tête reste sur l'image de la coupe.
   */
  trimToPlayhead(side: "start" | "end") {
    const i = this.indexAt(this.t);
    const p = this.project.pieces[i];
    if (!p) return this.say("Place la tête de lecture sur un morceau");
    if (p.kind === "freeze") {
      const local = this.t - this.lay.offsets[i];
      const hold = side === "start" ? p.hold - local : local;
      if (hold < 0.1) return this.say("Trop près du bord pour couper");
      this.updatePiece(p.uid, { hold });
    } else {
      const src = this.srcTime(i, this.t);
      if ((side === "start" ? p.end - src : src - p.start) < 0.2) return this.say("Trop près du bord pour couper");
      this.updatePiece(p.uid, side === "start" ? { start: src } : { end: src });
    }
    // Image de la coupe : début du morceau (avant retiré) ou sa dernière image (après retiré)
    this.seek(side === "start" ? this.lay.offsets[i] : this.lay.offsets[i] + this.lay.lens[i] - 0.001);
    this.select({ type: "piece", id: p.uid });
    this.say(side === "start" ? "Début du morceau coupé à la tête de lecture" : "Fin du morceau coupée à la tête de lecture");
  }

  /** Morceaux qui ont des kills (bouton « Garder les kills ») */
  killPieces(): number {
    return this.project.pieces.filter((p) => p.kind === "clip" && killTimes(p, media.feed[p.path]).length > 0).length;
  }
  /** Réglages de « Garder les kills » (gardés d'une fois sur l'autre) */
  keepKills = $state<KeepKills>(loadKeepKills());
  setKeepKills(patch: Partial<KeepKills>) {
    this.keepKills = { ...this.keepKills, ...patch };
    try { localStorage.setItem(KEEP_KILLS_KEY, JSON.stringify(this.keepKills)); } catch {}
  }
  /** Ce que « Garder les kills » ferait avec ces réglages : passages par morceau, blancs coupés, secondes retirées. */
  keepKillsPlan(o: KeepKills = this.keepKills) {
    const plan = new Map<string, { start: number; end: number }[]>();
    let gaps = 0;
    for (const p of this.project.pieces) {
      if (p.kind !== "clip") continue;
      const kills = killTimes(p, media.feed[p.path]);
      if (!kills.length) continue;
      const parts = killPassages(kills, p.start, p.end, o);
      if (!parts.length) continue;
      if (parts.length === 1 && Math.abs(parts[0].start - p.start) < 0.05 && Math.abs(parts[0].end - p.end) < 0.05) continue;
      plan.set(p.uid, parts);
      gaps += parts.length - 1;
    }
    const pieces = this.project.pieces.flatMap((x) => (plan.has(x.uid) ? slicePiece(x, plan.get(x.uid)!, o) : [x]));
    const after = layout(pieces).total;
    return { plan, gaps, pieces, before: this.lay.total, after };
  }
  /**
   * « Garder les kills » (2026-11-26, réglable à la demande de l'utilisateur) : chaque clip ne garde que ses kills,
   * avec les marges choisies avant / après ; les blancs ENTRE deux kills ne sont retirés que si l'option est
   * cochée et que les kills sont séparés d'au moins le blanc minimum choisi (3 s d'écart : rien ne change).
   * Transition choisie à ces coupes. Une seule action pour Ctrl+Z ; textes et effets liés à l'image suivent.
   */
  trimAroundKills(o: KeepKills = this.keepKills): number {
    const { plan, gaps } = this.keepKillsPlan(o);
    if (!plan.size) {
      this.say(this.killPieces() ? "Les clips sont déjà serrés autour de leurs kills" : "Aucun kill trouvé dans ces clips");
      return 0;
    }
    const before = this.total;
    this.edit((pr) => (pr.pieces = pr.pieces.flatMap((x) => (plan.has(x.uid) ? slicePiece(x, plan.get(x.uid)!, o) : [x]))));
    this.seek(0);
    const saved = Math.max(0, before - this.total);
    const n = plan.size;
    this.say(
      gaps
        ? t(n > 1 ? "{n} clips resserrés sur leurs kills · {g} · {s} en moins · Ctrl+Z pour annuler" : "{n} clip resserré sur ses kills · {g} · {s} en moins · Ctrl+Z pour annuler", { n, g: t(gaps > 1 ? "{n} blancs retirés" : "{n} blanc retiré", { n: gaps }), s: fmtTime(saved) })
        : t(n > 1 ? "{n} clips raccourcis autour de leurs kills · {s} retirées · Ctrl+Z pour annuler" : "{n} clip raccourci autour de ses kills · {s} retirées · Ctrl+Z pour annuler", { n, s: fmtTime(saved) }),
    );
    return n;
  }

  // ----- couper / supprimer / dupliquer (élément choisi, sinon morceau sous la tête) -----
  split() {
    const s = this.sel;
    if (s?.type === "layer" || s?.type === "audio") return this.splitItem(s.id);
    const i = this.indexAt(this.t);
    const p = this.project.pieces[i];
    if (!p) return;
    if (p.kind === "freeze") {
      const local = this.t - this.lay.offsets[i];
      if (local < 0.1 || p.hold - local < 0.1) return this.say("Trop près du bord pour couper");
      this.edit((pr) => pr.pieces.splice(i, 1, { ...p, hold: local, transition: "none" }, { ...p, uid: uid(), hold: p.hold - local }));
      return this.say("Morceau coupé en deux");
    }
    const cut = this.srcTime(i, this.t);
    if (cut - p.start < 0.1 || p.end - cut < 0.1) return this.say("Trop près du bord pour couper");
    const local = this.t - this.lay.offsets[i];
    const a: Piece = { ...p, end: cut, transition: "none", ramp: rampIn(p, p.start, cut), killRamps: killRampsIn(p, p.start, cut), zoom: p.zoom.filter((k) => k.t <= local) };
    const b: Piece = { ...p, uid: uid(), start: cut, ramp: rampIn(p, cut, p.end), killRamps: killRampsIn(p, cut, p.end), zoom: p.zoom.filter((k) => k.t >= local).map((k) => ({ ...k, t: k.t - local })) };
    this.edit((pr) => pr.pieces.splice(i, 1, a, b));
    this.select({ type: "piece", id: b.uid });
    this.say("Morceau coupé en deux");
  }
  private splitItem(id: string) {
    const tr = this.trackOf(id);
    const it = (tr?.items as (Layer | AudioItem)[] | undefined)?.find((x) => x.uid === id);
    if (!tr || !it) return;
    const local = this.t - it.at;
    if (local < 0.1 || it.dur - local < 0.1) return this.say("Place la tête de lecture sur l'élément pour le couper");
    const a = { ...it, dur: local, kf: it.kf.filter((k) => k.t <= local), fadeOut: 0 };
    const b: any = { ...it, uid: uid(), at: this.t, dur: it.dur - local, kf: it.kf.filter((k) => k.t >= local).map((k) => ({ ...k, t: k.t - local })), fadeIn: 0 };
    if ("srcStart" in it) b.srcStart = it.srcStart + local * ("speed" in it ? clampSpeed((it as any).speed) : 1);
    this.edit(() => {
      const items = tr.items as (Layer | AudioItem)[];
      items.splice(items.indexOf(it), 1, a as any, b);
    });
    this.select({ type: tr.kind === "audio" ? "audio" : "layer", id: b.uid });
    this.say("Élément coupé en deux");
  }
  removeSel() {
    const s = this.sel;
    if (!s) return;
    if (s.type === "keys") {
      this.edit((p) => (p.keys = { ...p.keys, on: false }));
      this.sel = null;
      return this.say("Touches masquées");
    }
    if (s.type === "piece") {
      const i = this.project.pieces.findIndex((p) => p.uid === s.id);
      if (i < 0) return;
      this.edit((p) => (p.pieces = p.pieces.filter((x) => x.uid !== s.id)));
      const next = this.project.pieces[Math.min(i, this.project.pieces.length - 1)];
      this.sel = next ? { type: "piece", id: next.uid } : null;
      this.clampT();
      return this.say("Morceau supprimé · Ctrl+Z pour annuler");
    }
    this.edit((p) => {
      for (const tr of p.tracks) (tr as any).items = (tr.items as { uid: string }[]).filter((i) => i.uid !== s.id);
      // Pistes vidées : retirées
      p.tracks = p.tracks.filter((tr) => tr.items.length);
    });
    this.sel = null;
    this.clampT();
    this.say("Élément supprimé · Ctrl+Z pour annuler");
  }
  duplicate() {
    const s = this.sel;
    if (!s || s.type === "keys") return;
    if (s.type === "piece") {
      const i = this.project.pieces.findIndex((p) => p.uid === s.id);
      if (i < 0) return;
      const copy = { ...this.project.pieces[i], uid: uid() };
      this.edit((p) => p.pieces.splice(i + 1, 0, copy));
      this.select({ type: "piece", id: copy.uid });
      return this.say("Morceau dupliqué");
    }
    const tr = this.trackOf(s.id);
    const it = (tr?.items as (Layer | AudioItem)[] | undefined)?.find((x) => x.uid === s.id);
    if (!tr || !it) return;
    const copy = { ...structuredClone($state.snapshot(it)), uid: uid(), at: it.at + it.dur };
    this.edit(() => {
      const target = this.freeTrack(tr.kind, copy.at, copy.dur, tr.id);
      (target.items as any[]).push(copy);
    });
    this.select({ type: tr.kind === "audio" ? "audio" : "layer", id: copy.uid });
    this.say("Élément dupliqué");
  }
  clear() {
    if (!this.project.pieces.length && !this.project.tracks.length) return;
    this.edit((p) => {
      p.pieces = [];
      p.tracks = [];
    });
    this.sel = null;
    this.t = 0;
    this.say("Montage vidé · Ctrl+Z pour annuler");
  }

  // ----- pistes -----
  /** Piste du bon type libre sur [at, at+dur] (la préférée d'abord), sinon une nouvelle (en haut pour les calques). */
  freeTrack(kind: "layer" | "audio", at: number, dur: number, prefer?: string, name?: string): Track {
    const free = (tr: Track) => tr.kind === kind && !tr.locked && (tr.items as { at: number; dur: number }[]).every((i) => i.at + i.dur <= at + 1e-3 || i.at >= at + dur - 1e-3);
    const pref = this.project.tracks.find((tr) => tr.id === prefer);
    if (pref && free(pref)) return pref;
    // Une piste libre du même nom d'abord (« Effets », « Musique »…), sinon n'importe laquelle sans nom imposé
    const fxName = t("Effets");
    const found = (kind === "layer" ? this.project.tracks : [...this.project.tracks].reverse()).find((tr) => free(tr) && (name ? tr.name === name : tr.name !== fxName));
    if (found) return found;
    const n = this.project.tracks.filter((x) => x.kind === kind).length + 1;
    const tr: Track = kind === "layer"
      ? { id: uid(), kind: "layer", name: name ?? t("Calque {n}", { n }), hidden: false, locked: false, items: [] }
      : { id: uid(), kind: "audio", name: name ?? t("Son {n}", { n }), muted: false, locked: false, items: [] };
    // Calques : nouvelle piste tout en haut ; son : tout en bas
    if (kind === "layer") this.project.tracks.unshift(tr);
    else this.project.tracks.push(tr);
    return this.project.tracks.find((x) => x.id === tr.id)!;
  }
  moveTrack(id: string, dir: -1 | 1) {
    const i = this.project.tracks.findIndex((tr) => tr.id === id);
    const j = i + dir;
    if (i < 0 || j < 0 || j >= this.project.tracks.length) return;
    this.edit((p) => {
      const list = [...p.tracks];
      [list[i], list[j]] = [list[j], list[i]];
      p.tracks = list;
    });
    this.say(dir < 0 ? "Piste montée : affichée par-dessus" : "Piste descendue : affichée dessous");
  }
  toggleTrack(id: string, key: "hidden" | "muted" | "locked") {
    this.edit((p) => (p.tracks = p.tracks.map((tr) => (tr.id === id ? ({ ...tr, [key]: !(tr as any)[key] } as Track) : tr))), false);
  }
  /** Déplace un calque / son dans le temps et éventuellement sur une autre piste. */
  moveItem(id: string, at: number, trackId?: string, record = true) {
    this.edit((p) => {
      const from = p.tracks.find((tr) => (tr.items as { uid: string }[]).some((i) => i.uid === id));
      if (!from) return;
      const it = (from.items as (Layer | AudioItem)[]).find((i) => i.uid === id)!;
      it.at = Math.max(0, at);
      if (trackId && trackId !== from.id) {
        const to = p.tracks.find((tr) => tr.id === trackId);
        if (to && to.kind === from.kind && !to.locked) {
          (from as any).items = (from.items as any[]).filter((i) => i.uid !== id);
          (to.items as any[]).push(it);
          p.tracks = p.tracks.filter((tr) => tr.items.length);
        }
      }
    }, record);
  }

  // ----- passer d'une piste à l'autre (vidéo principale ↔ calques, nouvelle piste) -----
  /** Un morceau de la piste vidéo monte dans une piste de calques : il devient une vidéo par-dessus. */
  pieceToLayer(pieceId: string, at: number, trackId: string | null) {
    const i = this.project.pieces.findIndex((p) => p.uid === pieceId);
    const p = this.project.pieces[i];
    if (!p || p.kind === "freeze") return this.say("Une image figée reste sur la piste vidéo");
    const info = media.info[p.path];
    const l = newMediaLayer("video", p.path, p.title, info?.width || 1920, info?.height || 1080, Math.max(0, at), outLen(p), this.frame) as VideoLayer;
    l.srcStart = p.start;
    l.srcDur = p.srcDur;
    l.speed = clampSpeed(p.speed);
    l.volume = p.volume;
    this.edit((pr) => {
      pr.pieces = pr.pieces.filter((x) => x.uid !== pieceId);
      const tr = trackId ? this.freeTrack("layer", l.at, l.dur, trackId) : this.newTrack("layer", 0);
      (tr.items as Layer[]).push(l);
    });
    this.select({ type: "layer", id: l.uid });
    this.say("Clip passé par-dessus la vidéo");
  }
  /** Une vidéo par-dessus redescend sur la piste vidéo principale, à la place `index`. */
  layerToPiece(layerId: string, index: number) {
    const l = this.findLayer(layerId);
    if (!l || l.kind !== "video") return this.say("Seules les vidéos peuvent aller sur la piste vidéo");
    const clip = app.clips.find((c) => c.path === l.path);
    const piece = normalizePiece({
      clipId: clip?.id ?? "", path: l.path, title: l.name, game: clip?.game ?? "", thumb: clip?.thumb ?? "", srcDur: l.srcDur,
      start: l.srcStart, end: Math.min(l.srcDur, l.srcStart + l.dur * clampSpeed(l.speed)), speed: l.speed, volume: l.volume, markers: clip?.markers ?? [],
    });
    this.edit((pr) => {
      for (const tr of pr.tracks) if (tr.kind === "layer") tr.items = tr.items.filter((x) => x.uid !== layerId);
      pr.tracks = pr.tracks.filter((tr) => tr.items.length);
      pr.pieces.splice(Math.max(0, Math.min(index, pr.pieces.length)), 0, piece);
    });
    this.select({ type: "piece", id: piece.uid });
    this.say("Clip remis sur la piste vidéo");
  }
  /** Nouvelle piste vide à la position donnée (dans la liste de toutes les pistes). */
  newTrack(kind: "layer" | "audio", index: number): Track {
    const n = this.project.tracks.filter((x) => x.kind === kind).length + 1;
    const tr: Track = kind === "layer"
      ? { id: uid(), kind: "layer", name: t("Calque {n}", { n }), hidden: false, locked: false, items: [] }
      : { id: uid(), kind: "audio", name: t("Son {n}", { n }), muted: false, locked: false, items: [] };
    this.project.tracks.splice(Math.max(0, Math.min(index, this.project.tracks.length)), 0, tr);
    return this.project.tracks.find((x) => x.id === tr.id)!;
  }
  /** Déplace un calque ou un son sur une nouvelle piste (en haut des calques, ou en bas du son). */
  moveToNewTrack(id: string, at: number) {
    const from = this.trackOf(id);
    if (!from) return;
    this.edit((pr) => {
      const src = pr.tracks.find((tr) => tr.id === from.id)!;
      const it = (src.items as (Layer | AudioItem)[]).find((x) => x.uid === id)!;
      (src as any).items = (src.items as any[]).filter((x) => x.uid !== id);
      it.at = Math.max(0, at);
      const tr = this.newTrack(src.kind, src.kind === "layer" ? 0 : pr.tracks.length);
      (tr.items as any[]).push(it);
      pr.tracks = pr.tracks.filter((x) => x.items.length);
    });
    this.say("Nouvelle piste créée");
  }

  // ----- calques -----
  updateLayer(id: string, patch: Partial<Layer>, record = true) {
    // Pseudo écrit dans un texte en chrome : gardé pour le prochain texte « Pseudo »
    const cur = this.findLayer(id);
    if (cur?.kind === "text" && cur.look && typeof (patch as { text?: string }).text === "string") {
      try { localStorage.setItem("rewind.studio.pseudo", (patch as { text: string }).text.trim().slice(0, 40)); } catch {}
    }
    this.edit((p) => {
      for (const tr of p.tracks) if (tr.kind === "layer") tr.items = tr.items.map((l) => (l.uid === id ? ({ ...l, ...patch } as Layer) : l));
    }, record);
  }
  /**
   * Change une propriété animable d'un calque. Sans point clé : la valeur de base change. Avec des points
   * clés : celui sous la tête de lecture est mis à jour, sinon un nouveau est créé (comme CapCut).
   */
  setAnimated(id: string, props: Record<string, number>, record = true) {
    const l = this.findLayer(id);
    if (!l) return;
    if (!l.kf.length) return this.updateLayer(id, props as Partial<Layer>, record);
    const local = Math.max(0, Math.min(l.dur, this.t - l.at));
    this.updateLayer(id, { kf: upsertKf(l.kf, local, props, (p) => (l as any)[p], l) }, record);
  }
  /** Pose ou retire un point clé à la tête de lecture (toutes les valeurs du moment). */
  toggleKf(id: string) {
    const l = this.findLayer(id);
    if (!l) return;
    const local = Math.max(0, Math.min(l.dur, this.t - l.at));
    const near = l.kf.findIndex((k) => Math.abs(k.t - local) < 0.04);
    if (near >= 0) {
      this.updateLayer(id, { kf: l.kf.filter((_, i) => i !== near) });
      return this.say("Point clé retiré");
    }
    const st = { x: l.x, y: l.y, scale: l.scale, rot: l.rot, opacity: l.opacity };
    const cur: Record<string, number> = {};
    for (const k of Object.keys(st)) cur[k] = kfAt(l.kf, k, local, (st as any)[k]);
    this.updateLayer(id, { kf: [...l.kf, { t: local, ...cur }].sort((a, b) => a.t - b.t) });
    this.say("Point clé posé : change la position ou la taille à un autre moment");
  }
  findLayer(id: string): Layer | null {
    for (const tr of this.project.tracks) if (tr.kind === "layer") for (const l of tr.items) if (l.uid === id) return l;
    return null;
  }
  private addLayer(l: Layer, prefer?: string) {
    this.edit(() => {
      // Les effets ont leurs propres pistes « Effets » (comme CapCut)
      const name = l.kind === "fx" ? t("Effets") : undefined;
      const tr = prefer === "new" ? this.newTrack("layer", 0) : this.freeTrack("layer", l.at, l.dur, prefer, name);
      (tr.items as Layer[]).push(l);
    });
    this.select({ type: "layer", id: l.uid });
  }
  addText(style: TextStyle) {
    const l = newText(this.t, style);
    // Pseudo : celui du joueur vu dans ses clips CS2 (sinon « Pseudo »)
    const name = style === "chrome" ? playerName() : "";
    l.text = name || t(style === "title" ? "TITRE" : style === "subtitle" ? "Sous-titre" : style === "gothic" ? "Edit" : style === "chrome" ? "Pseudo" : "Légende");
    this.addLayer(l);
    this.say("Texte ajouté : écris-le à droite, place-le sur l'aperçu");
  }
  addBlur(full: "" | "blur" | "pixel" = "") {
    this.addLayer(newBlur(this.t, Math.max(2, Math.min(5, this.total - this.t || 5)), full));
    this.say(full ? "Effet ajouté à la tête de lecture" : "Zone floutée ajoutée : place-la sur l'aperçu");
  }
  /** Effet (tremblement, flash…) à la tête de lecture, sur sa propre piste s'il le faut. */
  addFx(fx: FxKind) {
    const room = this.total > 0 ? this.total - this.t : 0;
    this.addLayer(newFx(fx, this.t, room));
    this.say("Effet ajouté à la tête de lecture : allonge-le ou déplace-le sur la frise");
  }
  /** Zoom rapide sur le morceau sous la tête de lecture : l'image plonge puis revient (points de zoom). */
  zoomPunch() {
    const i = this.indexAt(this.t);
    const p = this.project.pieces[i];
    if (!p) return this.say("Place la tête de lecture sur un clip");
    const len = outLen(p);
    const a = Math.max(0, Math.min(len - 0.3, this.t - this.lay.offsets[i]));
    const x = kfAt(p.zoom, "x", a, 0.5), y = kfAt(p.zoom, "y", a, 0.5), z0 = kfAt(p.zoom, "z", a, 1);
    const keep = p.zoom.filter((k) => k.t < a - 0.05 || k.t > a + 0.75);
    const add = [{ t: a, z: z0, x, y }, { t: Math.min(len, a + 0.15), z: Math.max(z0, 1) * 1.3, x, y }, { t: Math.min(len, a + 0.7), z: z0, x, y }];
    this.updatePiece(p.uid, { zoom: [...keep, ...add].sort((m, n) => m.t - n.t) });
    this.select({ type: "piece", id: p.uid });
    this.say("Zoom rapide ajouté : le centre se règle dans « Zoom » à droite");
  }
  // ----- kills (kill feed) -----
  /** Repères du morceau, kills recalés sur leur apparition dans le kill feed (temps source). */
  momentsOf(p: Piece): Moment[] {
    return momentsOf(p, media.feed[p.path]);
  }
  /** Nombre de kills trouvés (tout le montage, ou le morceau choisi). */
  killCount(scope: "all" | "piece"): number {
    const list = scope === "piece" && this.piece ? [this.piece] : this.project.pieces;
    return list.reduce((n, p) => n + (p.kind === "clip" ? killTimes(p, media.feed[p.path]).length : 0), 0);
  }
  /** Analyse en cours du kill feed d'un des clips du montage */
  get feedPending(): boolean {
    return this.project.pieces.some((p) => media.feedBusy[p.path]);
  }
  /**
   * Effets à chaque kill : retire ceux posés avant (même portée), pose les mini-ralentis (les textes et effets
   * déjà placés suivent l'image), puis flash, tremblement et zoom punch au moment exact de chaque kill.
   * Une seule action pour Ctrl+Z.
   */
  applyKillFx(cfg: KillFx): number {
    const scope = cfg.scope === "piece" && this.piece ? new Set([this.piece.uid]) : new Set(this.project.pieces.map((p) => p.uid));
    const kills = new Map(this.project.pieces.filter((p) => scope.has(p.uid) && p.kind === "clip").map((p) => [p.uid, killTimes(p, media.feed[p.path])]));
    const total = [...kills.values()].reduce((n, l) => n + l.length, 0);
    if (!total) {
      this.say("Aucun kill trouvé dans ces clips");
      return 0;
    }
    // 1) anciens effets de kills retirés, mini-ralentis posés (la piste principale change de durée)
    this.edit((pr) => {
      const range = this.autoRange(pr, scope);
      for (const tr of pr.tracks) tr.items = (tr.items as (Layer | AudioItem)[]).filter((l) => !(l.auto === "kill" && range(l.at))) as any;
      pr.tracks = pr.tracks.filter((tr) => tr.items.length);
      pr.pieces = pr.pieces.map((p) => {
        if (!scope.has(p.uid)) return p;
        const list = cfg.slow.on ? (kills.get(p.uid) ?? []).map((k) => ({ at: k + 0.05 + cfg.offset, dur: cfg.slow.dur, speed: cfg.slow.speed, ease: Math.min(0.3, cfg.slow.dur * 0.6) })) : [];
        return { ...p, killRamps: list };
      });
    });
    // 2) effets posés sur la nouvelle frise (même action pour Ctrl+Z)
    this.edit((pr) => {
      const lay = layout(pr.pieces);
      const tracks: Record<string, string> = {};
      const put = (fx: FxKind, at: number, dur: number, patch: Partial<FxLayer>) => {
        const l: FxLayer = { ...newFx(fx, at, dur), dur, ...patch, auto: "kill" };
        const tr = this.freeTrack("layer", l.at, l.dur, tracks[fx], t("Kills"));
        tracks[fx] = tr.id;
        (tr.items as Layer[]).push(l);
      };
      pr.pieces.forEach((p, i) => {
        for (const k of kills.get(p.uid) ?? []) {
          const lt = localAt(p, k);
          if (lt === null) continue;
          const at = Math.max(0, lay.offsets[i] + lt + cfg.offset);
          if (cfg.punch.on) put("punch", at, cfg.punch.dur, { strength: cfg.punch.strength });
          if (cfg.shake.on) put("shake", at, cfg.shake.dur, { strength: cfg.shake.strength });
          if (cfg.flash.on) put("flash", at, cfg.flash.dur, { strength: cfg.flash.strength, color: cfg.flash.color, fadeIn: Math.min(0.03, cfg.flash.dur / 4), fadeOut: Math.max(0.05, cfg.flash.dur - 0.03) });
          if (cfg.sound.on && cfg.sound.path) {
            // Son du kill : calé sur le kill (le décalage règle aussi le son), sur sa propre piste « Sons des kills »
            const a: AudioItem = { ...newAudio("sfx", cfg.sound.path, cfg.sound.name, Math.max(0.05, cfg.sound.dur), at, lay.total), volume: cfg.sound.volume, auto: "kill" };
            const tr = this.freeTrack("audio", a.at, a.dur, tracks.sound, t("Sons des kills"));
            tracks.sound = tr.id;
            (tr.items as AudioItem[]).push(a);
          }
        }
      });
    }, false);
    this.say(t(total > 1 ? "Effets posés sur {n} kills" : "Effets posés sur {n} kill", { n: total }));
    return total;
  }
  /** Retire les effets et mini-ralentis posés sur les kills (même portée). */
  removeKillFx(scopeKind: "all" | "piece") {
    const scope = scopeKind === "piece" && this.piece ? new Set([this.piece.uid]) : new Set(this.project.pieces.map((p) => p.uid));
    this.edit((pr) => {
      const range = this.autoRange(pr, scope);
      for (const tr of pr.tracks) tr.items = (tr.items as (Layer | AudioItem)[]).filter((l) => !(l.auto === "kill" && range(l.at))) as any;
      pr.tracks = pr.tracks.filter((tr) => tr.items.length);
      pr.pieces = pr.pieces.map((p) => (scope.has(p.uid) ? { ...p, killRamps: [] } : p));
    });
    this.say("Effets des kills retirés");
  }
  /** Effets automatiques concernés : sur les morceaux choisis (tout le montage : partout). */
  private autoRange(pr: Project, scope: Set<string>): (at: number) => boolean {
    if (scope.size === pr.pieces.length) return () => true;
    const lay = layout(pr.pieces);
    const spans = pr.pieces.map((p, i) => (scope.has(p.uid) ? [lay.offsets[i] - 0.05, lay.offsets[i] + lay.lens[i] + 0.05] : null)).filter((x): x is number[] => !!x);
    return (at) => spans.some(([a, b]) => at >= a && at <= b);
  }
  hasKillFx(): boolean {
    return this.project.tracks.some((tr) => (tr.items as (Layer | AudioItem)[]).some((l) => l.auto === "kill")) || this.project.pieces.some((p) => p.killRamps?.length);
  }

  /** Image, GIF ou vidéo par-dessus (taille de départ raisonnable, à droite en haut). */
  async addMedia(path: string, opts: { at?: number; track?: string; name?: string } = {}) {
    const ext = extOf(path);
    const name = opts.name ?? baseName(path);
    const at = Math.max(0, opts.at ?? this.t);
    try {
      if (VID.includes(ext)) {
        const info = await api.mediaInfo(path);
        const dur = Math.max(0.5, info.duration);
        const l = newMediaLayer("video", path, name, info.width || 1920, info.height || 1080, at, dur, this.frame) as any;
        l.srcDur = dur;
        this.addLayer(l, opts.track);
        media.load(path);
      } else if (IMG.includes(ext) || ext === "gif") {
        const { w, h } = await imageSize(path);
        this.addLayer(newMediaLayer(ext === "gif" ? "gif" : "image", path, name, w, h, at, 4, this.frame), opts.track);
      } else if (AUD.includes(ext)) {
        return this.addAudio(path, "sfx");
      } else return this.say("Format non pris en charge");
      this.say(t("« {x} » ajouté par-dessus la vidéo", { x: name }));
    } catch (e) {
      this.say(t("Fichier illisible : {e}", { e: String(e) }));
    }
  }

  // ----- son -----
  async addAudio(path: string, kind: AudioItem["kind"], at = kind === "music" ? 0 : this.t) {
    try {
      const info = await api.mediaInfo(path);
      if (!info?.tracks.length) return this.say("Ce fichier n'a pas de son");
      const name = baseName(path);
      const item = newAudio(kind, path, name, Math.max(0.2, info.duration), at, Math.max(this.total, 1));
      const label = kind === "music" ? t("Musique") : kind === "voice" ? t("Voix off") : t("Bruitages");
      this.edit(() => {
        const tr = this.freeTrack("audio", item.at, item.dur, undefined, label);
        (tr.items as AudioItem[]).push(item);
      });
      this.select({ type: "audio", id: item.uid });
      media.load(path);
      this.say(t("« {x} » ajouté", { x: name }));
    } catch (e) {
      this.say(t("Son illisible : {e}", { e: String(e) }));
    }
  }
  updateAudio(id: string, patch: Partial<AudioItem>, record = true) {
    this.edit((p) => {
      for (const tr of p.tracks) if (tr.kind === "audio") tr.items = tr.items.map((a) => (a.uid === id ? { ...a, ...patch } : a));
    }, record);
  }
  /** Volume dans le temps : point clé de volume à la tête de lecture. */
  setVolumeAt(id: string, v: number, record = true) {
    const a = this.audio?.uid === id ? this.audio : null;
    if (!a) return;
    if (!a.kf.length) return this.updateAudio(id, { volume: v }, record);
    const local = Math.max(0, Math.min(a.dur, this.t - a.at));
    this.updateAudio(id, { kf: upsertKf(a.kf, local, { v }, () => a.volume, null) }, record);
  }
  toggleVolumeKf(id: string) {
    const a = this.audio;
    if (!a || a.uid !== id) return;
    const local = Math.max(0, Math.min(a.dur, this.t - a.at));
    const near = a.kf.findIndex((k) => Math.abs(k.t - local) < 0.04);
    if (near >= 0) return this.updateAudio(id, { kf: a.kf.filter((_, i) => i !== near) });
    this.updateAudio(id, { kf: [...a.kf, { t: local, v: kfAt(a.kf, "v", local, a.volume) }].sort((x, y) => x.t - y.t) });
    this.say("Point de volume posé : change le volume à un autre moment");
  }

  // ----- zoom animé (morceau) -----
  toggleZoomKf(id: string) {
    const i = this.project.pieces.findIndex((p) => p.uid === id);
    const p = this.project.pieces[i];
    if (!p) return;
    const local = Math.max(0, Math.min(outLen(p), this.t - this.lay.offsets[i]));
    const near = p.zoom.findIndex((k) => Math.abs(k.t - local) < 0.04);
    if (near >= 0) return this.updatePiece(id, { zoom: p.zoom.filter((_, j) => j !== near) });
    const cur = { z: kfAt(p.zoom, "z", local, 1), x: kfAt(p.zoom, "x", local, 0.5), y: kfAt(p.zoom, "y", local, 0.5) };
    this.updatePiece(id, { zoom: [...p.zoom, { t: local, ...cur }].sort((a, b) => a.t - b.t) });
    this.say("Point de zoom posé : avance la lecture et change le zoom");
  }
  setZoomAt(id: string, props: { z?: number; x?: number; y?: number }, record = true) {
    const i = this.project.pieces.findIndex((p) => p.uid === id);
    const p = this.project.pieces[i];
    if (!p) return;
    const local = Math.max(0, Math.min(outLen(p), this.t - this.lay.offsets[i]));
    const base = { z: 1, x: 0.5, y: 0.5 } as Record<string, number>;
    const list = p.zoom.length ? p.zoom : [{ t: 0, z: 1, x: 0.5, y: 0.5 }];
    this.updatePiece(id, { zoom: upsertKf(list, local, props as Record<string, number>, (k) => base[k], null) }, record);
  }

  // ----- touches -----
  setKeys(patch: Partial<Project["keys"]>, record = true) {
    this.edit((p) => (p.keys = { ...p.keys, ...patch }), record);
  }
}

/** Dernier pseudo écrit dans un texte « Pseudo » (repris au suivant) ; vide sinon. */
function playerName(): string {
  try { return localStorage.getItem("rewind.studio.pseudo") ?? ""; } catch { return ""; }
}

/** Rampe gardée si elle tombe dans [a, b] après une coupe. */
const KEEP_KILLS_KEY = "rewind.studio.keepKills";
function loadKeepKills(): KeepKills {
  try {
    const v = JSON.parse(localStorage.getItem(KEEP_KILLS_KEY) ?? "null");
    if (v && typeof v === "object") return { ...KEEP_KILLS_DEFAULT, ...v };
  } catch {}
  return { ...KEEP_KILLS_DEFAULT };
}

function rampIn(p: Piece, a: number, b: number) {
  return p.ramp && p.ramp.at > a && p.ramp.at < b ? p.ramp : null;
}
function killRampsIn(p: Piece, a: number, b: number) {
  return (p.killRamps ?? []).filter((r) => r.at > a && r.at < b);
}

/**
 * Un morceau découpé en passages (temps source) : le premier garde l'identité du morceau (les éléments accrochés
 * à l'image le retrouvent), seul le dernier garde la transition vers le morceau suivant ; entre les passages,
 * la transition choisie dans les réglages (coupe sèche par défaut). Zoom recalé sur le début de chaque passage, comme split().
 */
function slicePiece(p: Piece, parts: { start: number; end: number }[], o: Pick<KeepKills, "transition" | "transitionDur">): Piece[] {
  return parts.map((r, j) => {
    const la = localAt(p, r.start) ?? 0;
    const lb = localAt(p, r.end) ?? outLen(p);
    return {
      ...p,
      uid: j === 0 ? p.uid : uid(),
      start: r.start,
      end: r.end,
      transition: j === parts.length - 1 ? p.transition : o.transition,
      transitionDur: j === parts.length - 1 ? p.transitionDur : o.transitionDur,
      ramp: rampIn(p, r.start, r.end),
      killRamps: killRampsIn(p, r.start, r.end),
      zoom: p.zoom.filter((k) => k.t >= la - 1e-6 && k.t <= lb + 1e-6).map((k) => ({ ...k, t: k.t - la })),
    };
  });
}

function kfAt(kf: Kf[], prop: string, t: number, fallback: number) {
  const list = kf.filter((k) => typeof k[prop] === "number");
  if (!list.length) return fallback;
  if (t <= list[0].t) return list[0][prop];
  const last = list[list.length - 1];
  if (t >= last.t) return last[prop];
  for (let i = 1; i < list.length; i++) {
    const a = list[i - 1], b = list[i];
    if (t <= b.t) {
      const p = (t - a.t) / Math.max(1e-6, b.t - a.t);
      return a[prop] + (b[prop] - a[prop]) * (p * p * (3 - 2 * p));
    }
  }
  return last[prop];
}

/** Met à jour le point clé sous t (± 1 image) ou en crée un avec toutes les valeurs du moment. */
function upsertKf(kf: Kf[], t: number, props: Record<string, number>, base: (p: string) => number, _l: unknown): Kf[] {
  const near = kf.findIndex((k) => Math.abs(k.t - t) < 0.04);
  if (near >= 0) return kf.map((k, i) => (i === near ? { ...k, ...props } : k));
  const keys = new Set<string>(kf.flatMap((k) => Object.keys(k).filter((x) => x !== "t")));
  const cur: Record<string, number> = {};
  for (const k of keys) cur[k] = kfAt(kf, k, t, base(k));
  return [...kf, { t, ...cur, ...props }].sort((a, b) => a.t - b.t);
}

function imageSize(path: string): Promise<{ w: number; h: number }> {
  return new Promise((res, rej) => {
    const img = new Image();
    img.onload = () => res({ w: img.naturalWidth, h: img.naturalHeight });
    img.onerror = () => rej("image illisible");
    import("../api").then(({ fileUrl }) => (img.src = fileUrl(path)));
  });
}

export const studio = new StudioStore();

/** Ouvre le Studio avec ces clips : à la suite du projet ouvert s'il est vide, sinon dans un nouveau projet. */
export async function openInStudio(clips: Clip[]) {
  await studio.init();
  if (studio.project.pieces.length || studio.project.tracks.length) await studio.create(clips[0]?.title ?? "Montage");
  studio.insertClips(clips);
}

export { outLen, uid };

// Développement seulement : accès au Studio depuis la console (essais automatiques)
if (import.meta.env.DEV && typeof window !== "undefined") (window as any).__studio = studio;
