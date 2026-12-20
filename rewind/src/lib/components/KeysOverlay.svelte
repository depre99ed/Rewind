<script lang="ts" module>
  // Lettres de la disposition du clavier (Z Q S D en AZERTY), demandées une fois au moteur
  import { api } from "$lib/api";
  let labelsCache: Record<string, string> | null = null;
  let pending: Promise<Record<string, string>> | null = null;
  function loadLabels(): Promise<Record<string, string>> {
    if (labelsCache) return Promise.resolve(labelsCache);
    pending ??= api.keyLabels().then((l) => (labelsCache = l ?? {})).catch(() => (labelsCache = {}));
    return pending;
  }
</script>

<script lang="ts">
  // Touches clavier / souris allumées selon la position de lecture. Même dessin que celui incrusté à
  // l'export du Studio (studio/render.ts) : ce qu'on voit ici est ce qui sort dans la vidéo.
  import type { InputEvent } from "$lib/api";
  import { app } from "$lib/state.svelte";
  import { t, locale } from "$lib/i18n.svelte";
  import { drawKeys, keysSize, keyIndex, layoutLabels, presetOf, KEY_LAYOUTS, MOUSE_KEYS, type KeysPreset } from "$lib/studio/render";

  let { events, time, width, floating = true, preset, layout }: { events: InputEvent[]; time: number; width?: number; floating?: boolean; preset?: KeysPreset; layout?: string } = $props();

  let canvas: HTMLCanvasElement | undefined = $state();
  let winLabels = $state<Record<string, string>>(labelsCache ?? {});
  loadLabels().then((l) => (winLabels = l));

  // Réglages › Superposition : nombre de touches et lettres (QWERTY / AZERTY / clavier de Windows)
  const P = $derived(preset ?? presetOf(app.settings?.overlay_keys));
  // Le nom de la disposition seul (un texte) : modifier un autre réglage ne refait pas les lettres
  const layoutName = $derived(layout ?? app.settings?.overlay_layout);
  const labels = $derived(layoutLabels(layoutName, winLabels));
  const isDown = $derived(keyIndex(events));
  const u = $derived((width ?? (P === "complet" ? 300 : P === "compact" ? 190 : 250)) / keysSize(1, P).w);
  const S = $derived(keysSize(u, P));

  // ---------------------------------------------------------------------------
  // Dessin (audit de performances du 2026-12-20). Avant, chaque nouvelle position de lecture (chaque image
  // du lecteur et de l'aperçu du Studio, la démo des Réglages toutes les 80 ms) réaffectait la taille du
  // canvas, ce qui le vide et le réalloue, puis redessinait tout le clavier avec un t() par touche. Le clavier
  // n'est plus redessiné que si une touche change d'état, ou si la taille, la disposition, les lettres, la
  // langue ou une police changent. L'image est la même : drawKeys efface tout le canvas avant de dessiner.
  // ---------------------------------------------------------------------------
  /** Touches que drawKeys peut allumer : celles de la disposition choisie, puis les boutons et la molette */
  const keyCodes = $derived([...KEY_LAYOUTS[P].flat().map((d) => d.k).filter((k) => k !== 0), ...MOUSE_KEYS]);
  /** Noms traduits (« Maj », « Espace »…) gardés tant que la langue ne change pas */
  const language = $derived(locale());
  const names = $derived.by(() => {
    void language;
    const memo = new Map<string, string>();
    return (x: string) => {
      let v = memo.get(x);
      if (v === undefined) memo.set(x, (v = t(x)));
      return v;
    };
  });
  // Lettres en Inter : si la police arrive après le premier dessin, on redessine (avant, le dessin à
  // chaque image le faisait au passage)
  let fontsTick = $state(0);
  $effect(() => {
    const fonts = document.fonts;
    if (!fonts) return;
    const loaded = () => fontsTick++;
    fonts.addEventListener("loadingdone", loaded);
    return () => fonts.removeEventListener("loadingdone", loaded);
  });

  /** Ce qui a servi au dernier dessin (pas un état réactif) */
  let last: { sig: string; ud: number; P: string; labels: unknown; names: unknown; fonts: number; canvas: HTMLCanvasElement | null } = { sig: "", ud: 0, P: "", labels: null, names: null, fonts: -1, canvas: null };
  $effect(() => {
    if (!canvas) return;
    const dpr = Math.min(2, window.devicePixelRatio || 1);
    const ud = u * dpr;
    const tm = time;
    const down = isDown;
    // Signature des touches appuyées à l'instant t (un caractère par touche, dans l'ordre de keyCodes)
    let sig = "";
    for (const k of keyCodes) sig += down(k, tm) ? "1" : "0";
    const lb = labels, nm = names, preset = P, fonts = fontsTick;
    if (sig === last.sig && ud === last.ud && preset === last.P && lb === last.labels && nm === last.names && fonts === last.fonts && canvas === last.canvas) return;
    const s = keysSize(ud, preset);
    // Taille réaffectée seulement si elle change (une affectation vide et réalloue le canvas)
    if (canvas.width !== s.w) canvas.width = s.w;
    if (canvas.height !== s.h) canvas.height = s.h;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    drawKeys(ctx, ud, (k) => down(k, tm), lb, nm, undefined, preset);
    last = { sig, ud, P: preset, labels: lb, names: nm, fonts, canvas };
  });
</script>

<canvas bind:this={canvas} class="keys" class:floating style="width:{S.w}px;height:{S.h}px" aria-hidden="true"></canvas>

<style>
  .keys { display: block; pointer-events: none; }
  .keys.floating { position: absolute; left: 14px; bottom: 14px; z-index: 4; }
</style>
