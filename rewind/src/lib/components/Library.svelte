<script lang="ts">
  import { liquid } from "$lib/glass";
  import {
    Search, FolderOpen, Trash2, X, Keyboard, Crosshair, Play, Send, Film, FolderPlus, Star,
    CalendarDays, Gamepad2, CalendarClock, ArrowDownWideNarrow, Loader2, Pencil, CheckSquare,
  } from "@lucide/svelte";
  import { app } from "$lib/state.svelte";
  import { activity } from "$lib/activity.svelte";
  import { untrack } from "svelte";
  import { fit } from "$lib/fit";
  import { api, dayGroup, fileUrl, formatDuration, formatSize, relativeDate, badges, gameTone, sessions, type Clip, gameLabel } from "$lib/api";
  import ClipCard from "./ClipCard.svelte";
  import CollectionPicker from "./CollectionPicker.svelte";
  import { t, plural } from "$lib/i18n.svelte";
  import { keyParts } from "$lib/keys";

  let query = $state("");
  let filter = $state<"all" | "fav" | "auto" | "manual" | "edit" | "screenshot">("all");
  let group = $state<"date" | "game" | "session">("date");
  let sort = $state<"new" | "old" | "long" | "fav">("new");
  let size = $state<"s" | "m" | "l">("m");
  let game = $state("");
  let collection = $state("");
  let selected = $state<string[]>([]);
  let heroIndex = $state(0);
  let heroVideo: HTMLVideoElement | undefined = $state();
  let collectionMenu = $state(false);
  let renaming = $state(false);
  let renameTo = $state("");
  const filters = [["all", "Tout"], ["fav", "Favoris"], ["auto", "Automatiques"], ["manual", "Manuels"], ["edit", "Montages"], ["screenshot", "Captures"]] as const; // traduits à l'affichage

  const base = $derived(
    app.ownClips.filter((c) => {
      if (filter === "fav" && !c.favorite) return false;
      if (filter === "auto" && c.kind !== "auto") return false;
      if (filter === "manual" && c.kind !== "manual") return false;
      if (filter === "edit" && c.kind !== "edit") return false;
      if (filter === "screenshot" && c.kind !== "screenshot") return false;
      if (filter === "all" && c.kind === "screenshot") return false;
      if (collection && !c.tags.some((t) => t.toLowerCase() === collection.toLowerCase())) return false;
      const q = query.trim().toLowerCase();
      if (q && !`${c.title} ${c.game} ${c.tags.join(" ")} ${c.markers.map((m) => m.label).join(" ")}`.toLowerCase().includes(q)) return false;
      return true;
    }),
  );
  const games = $derived.by(() => {
    const m = new Map<string, number>();
    for (const c of base) m.set(gameLabel(c.game), (m.get(gameLabel(c.game)) ?? 0) + 1);
    return [...m.entries()].sort((a, b) => b[1] - a[1]);
  });
  const visible = $derived.by(() => {
    const list = base.filter((c) => !game || gameLabel(c.game) === game);
    const by = {
      new: (a: Clip, b: Clip) => b.created - a.created,
      old: (a: Clip, b: Clip) => a.created - b.created,
      long: (a: Clip, b: Clip) => b.duration - a.duration,
      fav: (a: Clip, b: Clip) => Number(b.favorite) - Number(a.favorite) || b.created - a.created,
    }[sort];
    return [...list].sort(by);
  });
  const collections = $derived(app.collections);
  // Collection supprimée ou renommée ailleurs : on enlève le filtre
  $effect(() => { if (collection && !collections.some((c) => c.name.toLowerCase() === collection.toLowerCase())) collection = ""; });

  // À la une : les temps forts récents (auto avec actions, favoris)
  const featured = $derived.by(() => {
    const vids = app.ownClips.filter((c) => c.kind !== "screenshot" && c.duration > 0);
    const score = (c: Clip) => (c.favorite ? 3 : 0) + Math.min(4, c.markers.filter((m) => m.kind !== "manual").length) + (c.kind === "auto" ? 1 : 0) - (Date.now() / 1000 - c.created) / 86400;
    return vids.slice(0, 15).sort((a, b) => score(b) - score(a)).slice(0, 5);
  });
  const hero = $derived(featured[Math.min(heroIndex, featured.length - 1)] ?? null);
  const showHero = $derived(!!hero && !query && !collection && !game && filter === "all");

  const groups = $derived.by(() => {
    if (group === "session") {
      return sessions(visible).map((s) => ({ key: s.label + s.clips[0].id, title: s.label, sub: `${s.games.slice(0, 3).join(", ")} · ${t(s.clips.length > 1 ? "{n} clips" : "{n} clip", { n: s.clips.length })}`, color: gameTone(s.games[0]), clips: s.clips }));
    }
    const keyOf = (c: Clip) => (group === "game" ? gameLabel(c.game) : dayGroup(c.created));
    const out: { key: string; title: string; sub: string; color: string; clips: Clip[] }[] = [];
    const index = new Map<string, number>();
    for (const c of visible) {
      const k = keyOf(c);
      if (!index.has(k)) { index.set(k, out.length); out.push({ key: k, title: k, sub: "", color: group === "game" ? gameTone(k) : "", clips: [] }); }
      out[index.get(k)!].clips.push(c);
    }
    for (const g of out) g.sub = `${t(g.clips.length > 1 ? "{n} clips" : "{n} clip", { n: g.clips.length })} · ${formatDuration(g.clips.reduce((a, c) => a + c.duration, 0))}`;
    return out;
  });

  // Lecteur : « suivant / précédent » parcourt les clips affichés ici, dans l'ordre de l'écran
  // (filtre, collection, jeu, recherche, tri et regroupement compris), pas toute la bibliothèque.
  const shown = $derived(groups.flatMap((g) => g.clips));
  const shownLabel = $derived(
    [collection, filter !== "all" ? t(filters.find(([id]) => id === filter)?.[1] ?? "") : "", game, query.trim() ? `« ${query.trim()} »` : ""]
      .filter(Boolean)
      .join(" · "),
  );
  function open(c: Clip) { app.play(c, shown, shownLabel); }

  // ---------------------------------------------------------------------------
  // Rendu progressif (audit de performances du 2026-12-20). Avec 1 000 clips et plus, monter toutes les
  // cartes à chaque retour sur « Clips » bloquait l'interface plusieurs centaines de ms et gardait un DOM
  // énorme. On ne dessine que les premières cartes, par paquets de 60 ; le paquet suivant arrive quand le bas
  // de la liste approche (sentinelle observée). Filtres, tri, recherche, sélection, « Tout sélectionner »,
  // actions groupées et lecteur (suivant / précédent) restent sur la liste COMPLÈTE (`visible`, `groups`,
  // `shown`) : seul le dessin est limité. Mêmes groupes et mêmes en-têtes (nombre et durée de tout le groupe).
  // ---------------------------------------------------------------------------
  const CHUNK = 60;
  /** Ce qui ramène au premier paquet : autre filtre, collection, jeu, recherche, tri ou regroupement */
  const pagingKey = $derived([filter, collection, game, query.trim().toLowerCase(), sort, group].join("\n"));
  /** Cartes demandées : 60, puis 60 de plus chaque fois que le bas approche (loadMore) ; revient à 60 quand
   *  pagingKey change (dérivé réinscriptible, Svelte 5.25 et plus) */
  let wanted = $derived.by(() => {
    void pagingKey;
    return CHUNK;
  });
  // Dernière carte dessinée au calcul précédent (simple mémoire, pas un état) : un clip qui arrive en tête
  // pendant une partie ne doit pas faire disparaître la dernière carte affichée. On dessine donc au moins
  // jusqu'à elle (au plus un paquet de plus, pour ne jamais tout dessiner d'un coup).
  let anchor = { key: "", id: "" };
  const end = $derived.by(() => {
    const list = shown;
    let n = Math.min(list.length, wanted);
    if (anchor.key === pagingKey && anchor.id) {
      const i = list.findIndex((c) => c.id === anchor.id);
      if (i >= n && i < n + CHUNK) n = i + 1;
    }
    anchor = { key: pagingKey, id: n > 0 ? list[n - 1].id : "" };
    return n;
  });
  /** Groupes dessinés : les `end` premières cartes, dans l'ordre de l'écran (groupes entiers puis le début du suivant) */
  const drawnGroups = $derived.by(() => {
    if (end >= shown.length) return groups;
    const out: typeof groups = [];
    let left = end;
    for (const g of groups) {
      if (left <= 0) break;
      out.push(g.clips.length <= left ? g : { ...g, clips: g.clips.slice(0, left) });
      left -= g.clips.length;
    }
    return out;
  });
  function loadMore() {
    if (end < shown.length) wanted = end + CHUNK;
  }

  // Place réservée aux cartes pas encore dessinées (relecture du 2026-12-20) : un espace vide sous la liste,
  // de la hauteur exacte qu'aurait la suite (groupes, en-têtes, rangées, marges). La zone qui défile garde
  // ainsi sa hauteur complète dès le départ : la fin est au même endroit, la touche Fin et la molette rapide
  // y mènent comme avant. Calculée avec la grille réelle (nombre de colonnes, hauteur d'une carte et d'un
  // en-tête, écarts) mesurée sur les cartes déjà dessinées par un ResizeObserver (fenêtre redimensionnée,
  // autre taille de vignettes, police chargée). Elle est toujours SOUS le contenu : la corriger ne déplace
  // jamais ce qui est affiché.
  type Metrics = { cols: number; cardH: number; rowGap: number; headH: number; headGap: number; groupGap: number; footGap: number };
  let scrollEl: HTMLDivElement | undefined = $state();
  let metrics = $state<Metrics | null>(null);
  const reserve = $derived.by(() => {
    const m = metrics;
    if (!m || end >= shown.length) return 0;
    const rows = (n: number) => (n > 0 ? n * m.cardH + (n - 1) * m.rowGap : 0);
    let left = end, h = 0;
    for (const g of groups) {
      const n = g.clips.length;
      if (left >= n) { left -= n; continue; } // groupe déjà dessiné en entier
      if (left > 0) {
        // Groupe dessiné en partie : les rangées qui lui manquent
        h += rows(Math.ceil(n / m.cols)) - rows(Math.ceil(left / m.cols));
        left = 0;
        continue;
      }
      h += m.headH + m.headGap + rows(Math.ceil(n / m.cols)) + m.groupGap; // groupe pas encore dessiné
    }
    // Le pied (caché tant que tout n'est pas dessiné) est déjà dans la page : son écart du haut ne se
    // confond plus avec la marge du dernier groupe, on le retire de la place réservée
    return Math.max(0, h - m.footGap);
  });
  // Mesures lues sur la première carte et le premier en-tête, après la mise en page (pas de calcul forcé)
  const measuredSize = new Map<Element, number>();
  let watched: { card: Element | null; head: Element | null } = { card: null, head: null };
  let sizeObserver: ResizeObserver | undefined;
  function measure() {
    const { card, head } = watched;
    const grid = card?.parentElement;
    const groupEl = head?.parentElement;
    const foot = scrollEl?.querySelector(".foot");
    if (!card || !head || !grid || !groupEl || !foot) return;
    const cardH = measuredSize.get(card), headH = measuredSize.get(head);
    if (!cardH || !headH) return;
    const gs = getComputedStyle(grid);
    const next: Metrics = {
      cols: Math.max(1, gs.gridTemplateColumns.split(" ").filter(Boolean).length),
      cardH,
      rowGap: parseFloat(gs.rowGap) || 0,
      headH,
      headGap: parseFloat(getComputedStyle(head).marginBottom) || 0,
      groupGap: parseFloat(getComputedStyle(groupEl).marginBottom) || 0,
      footGap: parseFloat(getComputedStyle(foot).marginTop) || 0,
    };
    const cur = untrack(() => metrics);
    if (!cur || (Object.keys(next) as (keyof Metrics)[]).some((k) => Math.abs(next[k] - cur[k]) > 0.01)) metrics = next;
  }
  $effect(() => {
    // La liste dessinée a changé (paquet, filtre, taille) : la première carte et le premier en-tête sont-ils
    // toujours les mêmes éléments ? Sinon on observe les nouveaux (le ResizeObserver les mesure aussitôt).
    void drawnGroups, size;
    const card = scrollEl?.querySelector(".grid .card") ?? null;
    const head = scrollEl?.querySelector(".ghead") ?? null;
    if (card === watched.card && head === watched.head) return;
    sizeObserver ??= new ResizeObserver((entries) => {
      for (const e of entries) measuredSize.set(e.target, e.borderBoxSize?.[0]?.blockSize ?? e.contentRect.height);
      measure();
    });
    for (const el of [watched.card, watched.head]) if (el) { sizeObserver.unobserve(el); measuredSize.delete(el); }
    for (const el of [card, head]) if (el) sizeObserver.observe(el);
    watched = { card, head };
  });
  $effect(() => () => sizeObserver?.disconnect());

  // Groupes nouveaux à cause d'un paquet (défilement) : créés sans fondu d'entrée. Avant, tous les groupes
  // étaient créés au premier affichage et ceux du bas faisaient leur fondu hors de la vue. Le premier
  // affichage, un changement de filtre ou un nouveau clip gardent leur fondu, comme avant.
  let fadeMemo = { key: "", wanted: 0, keys: new Set<string>() };
  const quietGroups = $derived.by(() => {
    const keys = new Set(drawnGroups.map((g) => g.key));
    const quiet = new Set<string>();
    if (fadeMemo.key === pagingKey && wanted > fadeMemo.wanted) for (const k of keys) if (!fadeMemo.keys.has(k)) quiet.add(k);
    fadeMemo = { key: pagingKey, wanted, keys };
    return quiet;
  });
  /** Décidé une seule fois, à la création du groupe (les mises à jour du paramètre sont ignorées) */
  function entrance(node: HTMLElement, quiet: boolean) {
    if (quiet) node.classList.add("quiet");
  }

  /** Place réservée (vide) sous la dernière carte : paquet suivant quand son haut arrive à moins de 1 200 px
   *  du bas de la zone qui défile. Réobservée après chaque paquet (`update`) : tant qu'elle touche l'écran
   *  (on a sauté tout en bas, ou dans la place réservée), les paquets s'enchaînent jusqu'à couvrir l'écran. */
  function nearEnd(node: HTMLElement, _drawn: number) {
    const io = new IntersectionObserver((entries) => {
      if (entries.some((e) => e.isIntersecting)) loadMore();
    }, { root: node.parentElement, rootMargin: "0px 0px 1200px 0px" });
    io.observe(node);
    return {
      update() {
        io.unobserve(node);
        io.observe(node);
      },
      destroy: () => io.disconnect(),
    };
  }

  // Vidéo « À la une » (muette, décorative) : décodée seulement quand on peut la voir. Arrêtée quand la
  // fenêtre est réduite ou derrière le jeu, quand le lecteur est ouvert par-dessus (la bibliothèque reste
  // montée dessous) ou quand elle est sortie de l'écran (moins de 20 % visible) ; reprise dès qu'on la revoit
  // (audit de performances du 2026-12-20). Le carrousel n'avance que dans ce cas aussi.
  let heroVisible = $state(true);
  const heroLive = $derived(activity.active && !app.openClip && heroVisible);
  function watchHero(node: HTMLElement) {
    const io = new IntersectionObserver((entries) => {
      const e = entries[entries.length - 1];
      heroVisible = e.isIntersecting && e.intersectionRatio >= 0.2;
    }, { threshold: 0.2 });
    io.observe(node);
    return {
      destroy: () => {
        io.disconnect();
        heroVisible = true;
      },
    };
  }
  $effect(() => {
    if (heroVideo && hero) {
      const start = hero.markers.find((m) => m.kind !== "manual")?.time;
      heroVideo.currentTime = start ? Math.max(0, start - 2.5) : Math.min(2, hero.duration * 0.2);
      if (untrack(() => heroLive)) heroVideo.play().catch(() => {});
    }
  });
  $effect(() => {
    const on = heroLive;
    const v = heroVideo;
    if (!v) return;
    if (!on) { if (!v.paused) v.pause(); }
    else if (v.paused) v.play().catch(() => {});
  });
  $effect(() => {
    if (featured.length < 2 || !app.settings?.animations || !heroLive) return;
    const t = setInterval(() => (heroIndex = (heroIndex + 1) % featured.length), 11000);
    return () => clearInterval(t);
  });

  // Sélection : un Set pour que chaque carte sache tout de suite si elle est choisie (avant : includes()
  // sur toute la liste, pour chaque carte)
  const selectedSet = $derived(new Set(selected));
  $effect(() => { if (!selected.length) collectionMenu = false; });
  function toggle(id: string) { selected = selected.includes(id) ? selected.filter((x) => x !== id) : [...selected, id]; }
  async function fav(c: Clip) {
    try { app.updateClip(await api.updateClip(c.id, { favorite: !c.favorite })); } catch (e) { app.toast("err", t("Impossible"), String(e)); }
  }
  async function remove() {
    const n = selected.length;
    if (!confirm(`Envoyer ${n} élément${n > 1 ? "s" : ""} à la Corbeille ?`)) return;
    try {
      await api.deleteClips(selected);
      app.removeClips(selected);
      app.toast("info", t(n > 1 ? "{n} éléments dans la Corbeille" : "{n} élément dans la Corbeille", { n }), t("Récupérable depuis la Corbeille de Windows."));
      selected = [];
    } catch (e) { app.toast("err", t("Suppression impossible"), String(e)); }
  }
  function toStudio() {
    const list = app.clips.filter((c) => selectedSet.has(c.id)).sort((a, b) => a.created - b.created);
    selected = [];
    app.openStudio(list);
  }
  /** Toute la collection dans le Studio, dans l'ordre où les clips ont été faits */
  function collectionToStudio() {
    const list = visible.filter((c) => c.kind !== "screenshot").sort((a, b) => a.created - b.created);
    if (list.length) app.openStudio(list);
  }
  async function renameCollection() {
    const to = renameTo.trim();
    renaming = false;
    if (!to || to === collection) return;
    try {
      const changed = await api.renameCollection(collection, to);
      app.updateClips(changed);
      collection = changed[0]?.tags.find((t) => t.toLowerCase() === to.toLowerCase()) ?? to;
    } catch (e) { app.toast("err", t("Renommage impossible"), String(e)); }
  }
  async function deleteCollection() {
    if (!confirm(t("Supprimer la collection « {x} » ? Les clips restent dans ta bibliothèque.", { x: collection }))) return;
    try {
      app.updateClips(await api.deleteCollection(collection));
      collection = "";
    } catch (e) { app.toast("err", t("Suppression impossible"), String(e)); }
  }
  const sizeList: ["s" | "m" | "l", number][] = [["s", 10], ["m", 13], ["l", 16]];
  const totalSize = $derived(app.ownClips.reduce((a, c) => a + c.size, 0));
</script>

<!-- Raccourci (touches séparées, comme dans la barre latérale) puis ce qu'il fait ; sans raccourci : lien vers les réglages -->
{#snippet hotkeyLine(hotkey: string, what: string)}
  <span class="muted">{what}</span>
  {#if hotkey}
    <span class="keys">{#each keyParts(hotkey) as k, i}{#if i}<span class="plus">+</span>{/if}<span class="kbd">{k}</span>{/each}</span>
  {:else}
    <button class="setkey" onclick={() => (app.view = "settings")}>{t("Choisir un raccourci")}</button>
  {/if}
{/snippet}

<section class="lib">
  <div class="scroll" bind:this={scrollEl}>
    {#if app.ownClips.length === 0}
      <div class="empty appear">
        <h2>{t("Rewind enregistre en continu.")}</h2>
        <p class="muted">{t("Un fou rire sur Discord, une action folle en jeu ? Appuie sur le raccourci : les dernières secondes sont gardées. Rien n'est envoyé sur Internet.")}</p>
        <div class="tips">
          <div class="tip"><Keyboard size={18} /><div><strong>{t("Clip instantané")}</strong>{@render hotkeyLine(app.settings?.hotkeys.clip ?? "", t("Garde les {n} dernières secondes.", { n: app.settings?.clip_seconds ?? 30 }))}</div></div>
          <div class="tip"><Keyboard size={18} /><div><strong>{t("Clip long")}</strong>{@render hotkeyLine(app.settings?.hotkeys.clip_long ?? "", t("Garde {n} secondes.", { n: app.settings?.clip_long_seconds ?? 120 }))}</div></div>
          <div class="tip"><Crosshair size={18} /><div><strong>Counter-Strike 2</strong><span class="muted">{t("Un clip par round : 2K, ACE, one tap, séries…")}</span></div></div>
        </div>
      </div>
    {:else}
      {#if showHero && hero}
        <div class="hero appear" style="--c:{gameTone(hero.game)}">
          <button class="hmedia" use:watchHero onclick={() => open(hero)} aria-label={t("Lire")}>
            {#key hero.id}
              {#if hero.thumb}<img use:fit src={fileUrl(hero.thumb)} alt="" />{/if}
              <!-- svelte-ignore a11y_media_has_caption -->
              <video use:fit bind:this={heroVideo} src={fileUrl(hero.path)} muted loop playsinline preload="auto"></video>
            {/key}
            <span class="hplay"><Play size={22} fill="currentColor" /></span>
          </button>
          {#key hero.id}
          <div class="hinfo">
            <span class="kicker"><i></i>{t("À la une")} · {gameLabel(hero.game)}</span>
            <h1>{hero.title}</h1>
            <div class="hmeta">
              <span>{relativeDate(hero.created)}</span><span class="mono">{formatDuration(hero.duration)}</span>
              {#each badges(hero) as b}<span class="tag" class:hot={b.hot}>{b.label}</span>{/each}
            </div>
            <div class="hactions">
              <button class="btn primary" onclick={() => open(hero)}><Play size={15} fill="currentColor" />{t("Lire")}</button>
              <button class="btn" onclick={() => app.copyForDiscord(hero)} disabled={app.discordBusy === hero.id}>
                {#if app.discordBusy === hero.id}<Loader2 size={15} class="spin" />{t("Compression…")}{:else}<Send size={15} />{t("Copier pour Discord")}{/if}
              </button>
              <button class="btn" onclick={() => app.openStudio([hero])}><Film size={15} />Studio</button>
              <button class="btn icon" onclick={() => fav(hero)} title={t("Favori")}><Star size={15} fill={hero.favorite ? "currentColor" : "none"} /></button>
            </div>
          </div>
          {/key}
          {#if featured.length > 1}
            <div class="hdots">
              {#each featured as f, i}<button class:on={i === heroIndex} onclick={() => (heroIndex = i)} aria-label={f.title}></button>{/each}
            </div>
          {/if}
        </div>
      {/if}

      <div class="toolbar glass strong" use:liquid={{ bezel: 16, strength: 34, blur: 18, saturate: 1.8, chroma: 0.7 }}>
        <div class="seg">
          <button class:on={group === "date"} onclick={() => (group = "date")}><CalendarDays size={14} />{t("Date")}</button>
          <button class:on={group === "game"} onclick={() => (group = "game")}><Gamepad2 size={14} />{t("Jeu")}</button>
          <button class:on={group === "session"} onclick={() => (group = "session")}><CalendarClock size={14} />{t("Session")}</button>
        </div>
        <label class="search">
          <Search size={15} />
          <input placeholder={t("Rechercher : jeu, « ace », « one tap »…")} bind:value={query} />
          {#if query}<button class="clear" onclick={() => (query = "")} aria-label={t("Effacer")}><X size={14} /></button>{/if}
        </label>
        <label class="sort"><ArrowDownWideNarrow size={15} />
          <select bind:value={sort}>
            <option value="new">{t("Plus récents")}</option><option value="old">{t("Plus anciens")}</option><option value="long">{t("Plus longs")}</option><option value="fav">{t("Favoris d'abord")}</option>
          </select>
        </label>
        <div class="sizes" role="radiogroup" aria-label={t("Taille des vignettes")}>
          {#each sizeList as [k, px]}
            <button class:on={size === k} onclick={() => (size = k)} aria-label={`${t("Taille")} ${k}`}><i style="width:{px}px;height:{px - 3}px"></i></button>
          {/each}
        </div>
        <button class="btn icon ghost" title={t("Ouvrir le dossier des clips")} onclick={() => app.settings && api.openFolder(app.settings.clip_folder)}><FolderOpen size={16} /></button>
      </div>

      <div class="filters">
        <button class="gchip" class:on={!game} onclick={() => (game = "")}>{t("Tous les jeux")} <b>{base.length}</b></button>
        {#each games as [g, n]}
          <button class="gchip" class:on={game === g} style="--c:{gameTone(g)}" onclick={() => (game = game === g ? "" : g)}><i></i>{g} <b>{n}</b></button>
        {/each}
        <span class="sep"></span>
        {#each filters as [id, label]}
          <button class="kchip" class:on={filter === id} onclick={() => (filter = id)}>{t(label)}</button>
        {/each}
        {#each collections as c (c.name)}
          <button class="kchip" class:on={collection === c.name} onclick={() => { collection = collection === c.name ? "" : c.name; renaming = false; }}><FolderOpen size={12} />{c.name} <b>{c.count}</b></button>
        {/each}
      </div>

      {#if collection}
        <div class="colbar appear">
          {#if renaming}
            <form onsubmit={(e) => { e.preventDefault(); renameCollection(); }}>
              <!-- svelte-ignore a11y_autofocus -->
              <input class="field" bind:value={renameTo} maxlength="40" autofocus onkeydown={(e) => e.key === "Escape" && (renaming = false)} onblur={renameCollection} />
            </form>
          {:else}
            <FolderOpen size={16} /><strong>{collection}</strong><span class="faint">{t(visible.length > 1 ? "{n} clips" : "{n} clip", { n: visible.length })}</span>
          {/if}
          <span class="grow"></span>
          <button class="btn small primary" disabled={!visible.length} onclick={collectionToStudio}><Film size={15} />{t("Monter la collection")}</button>
          <button class="btn small ghost" disabled={!visible.length} onclick={() => (selected = visible.map((c) => c.id))}><CheckSquare size={15} />{t("Tout sélectionner")}</button>
          <button class="btn small icon ghost" title={t("Renommer la collection")} aria-label={t("Renommer la collection")} onclick={() => { renameTo = collection; renaming = true; }}><Pencil size={15} /></button>
          <button class="btn small icon ghost danger" title={t("Supprimer la collection")} aria-label={t("Supprimer la collection")} onclick={deleteCollection}><Trash2 size={15} /></button>
        </div>
      {/if}

      {#if visible.length === 0}
        <div class="none faint">{t("Aucun clip ne correspond.")}</div>
      {:else}
        {#each drawnGroups as g (g.key)}
          <div class="group" use:entrance={quietGroups.has(g.key)} style="--c:{g.color || 'var(--line-2)'}">
            <div class="ghead"><h3>{#if g.color}<i></i>{/if}{g.title}</h3><span class="faint">{g.sub}</span></div>
            <div class="grid size-{size}">
              {#each g.clips as clip (clip.id)}
                <ClipCard {clip} selected={selectedSet.has(clip.id)} selecting={selected.length > 0} onopen={() => open(clip)} onselect={() => toggle(clip.id)} onfav={() => fav(clip)} />
              {/each}
            </div>
          </div>
        {/each}
        {#if end < shown.length}
          <!-- Rendu progressif : place (vide) des cartes pas encore dessinées ; le paquet suivant arrive quand elle approche -->
          <div class="more" style="height:{reserve}px" use:nearEnd={end} aria-hidden="true"></div>
        {/if}
        <!-- Pied : toujours là pour la hauteur, visible une fois toutes les cartes dessinées (tout en bas, comme avant) -->
        <p class="foot faint" class:pending={end < shown.length}>{plural(app.ownClips.length, "{n} élément", "{n} éléments")} · {formatSize(totalSize)}</p>
      {/if}
    {/if}
  </div>

  {#if selected.length}
    <div class="bar glass strong appear" use:liquid={{ bezel: 16, strength: 30, blur: 20, saturate: 1.8 }}>
      <span><strong>{selected.length}</strong> {t(selected.length > 1 ? "sélectionnés" : "sélectionné")}</span>
      <button class="btn small primary" onclick={toStudio}><Film size={15} />{t("Monter dans le Studio")}</button>
      <div class="pop-wrap">
        <button class="btn small" class:on={collectionMenu} data-collection-toggle onclick={() => (collectionMenu = !collectionMenu)}><FolderPlus size={15} />{t("Collection")}</button>
        {#if collectionMenu}
          <CollectionPicker ids={selected} onclose={() => (collectionMenu = false)} />
        {/if}
      </div>
      <button class="btn small danger" onclick={remove}><Trash2 size={15} />{t("Corbeille")}</button>
      <button class="btn small icon ghost" onclick={() => (selected = [])} aria-label={t("Annuler la sélection")}><X size={15} /></button>
    </div>
  {/if}
</section>

<style>
  .lib { height: 100%; position: relative; overflow: hidden; isolation: isolate; }
  .scroll { height: 100%; overflow-y: auto; padding: 18px 28px 110px; }

  /* À la une, compacte */
  /* À la une : pas de cadre ni de lueur, la vidéo et le titre suffisent */
  .hero { position: relative; display: grid; grid-template-columns: minmax(0, 440px) minmax(0, 1fr); gap: 28px; align-items: center; padding: 6px 0 26px; margin-bottom: 18px; border-bottom: 1px solid var(--line); }
  .hmedia { position: relative; aspect-ratio: 16 / 9; border-radius: 12px; overflow: hidden; background: #000; box-shadow: 0 0 0 1px var(--line-2), 0 24px 50px -28px rgba(0, 0, 0, 0.9); }
  .hmedia img, .hmedia video { position: absolute; inset: 0; width: 100%; height: 100%; object-fit: cover; }
  .hplay { position: absolute; left: 50%; top: 50%; translate: -50% -50%; width: 52px; height: 52px; border-radius: 50%; display: grid; place-items: center; background: rgba(255, 255, 255, 0.12); color: #fff; backdrop-filter: blur(14px) saturate(1.6); box-shadow: inset 0 1px 1px rgba(255, 255, 255, 0.35), 0 8px 24px rgba(0, 0, 0, 0.5); opacity: 0; scale: 0.92; transition: opacity var(--dur) var(--ease), scale 260ms var(--spring); }
  .hmedia:hover .hplay { opacity: 1; scale: 1; }
  .hinfo { display: flex; flex-direction: column; gap: 10px; min-width: 0; animation: rise 260ms var(--ease-out) both; }
  /* À la une : le clip suivant du carrousel arrive en fondu (image et texte ensemble, sans cascade) */
  .hmedia img, .hmedia video { animation: fade-in 360ms var(--ease) both; }
  .kicker { display: flex; align-items: center; gap: 8px; font-size: 11px; font-weight: 500; letter-spacing: 0.06em; text-transform: uppercase; color: var(--text-3); }
  .kicker i { display: none; }
  .hinfo h1 { margin: 0; font-weight: 600; font-size: clamp(22px, 2.2vw, 28px); line-height: 1.12; letter-spacing: -0.028em; text-wrap: balance; }
  .hmeta { display: flex; align-items: center; flex-wrap: wrap; gap: 10px; font-size: 12.5px; color: var(--text-3); }
  .hactions { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 4px; }
  /* Fenêtre étroite : vignette plus petite, les boutons restent sur une ligne (l'étoile ne passe plus seule dessous) */
  @media (max-width: 1240px) { .hero { grid-template-columns: minmax(0, 340px) minmax(0, 1fr); gap: 22px; } }
  .hdots { position: absolute; right: 0; top: 8px; display: flex; gap: 5px; }
  .hdots button { width: 6px; height: 6px; border-radius: 99px; background: var(--line-2); transition: width 300ms var(--ease-out), background var(--dur) var(--ease); }
  .hdots button.on { width: 18px; background: var(--text-2); }
  :global(.spin) { animation: spin 0.9s linear infinite; }
  @keyframes spin { to { transform: rotate(360deg); } }

  /* Outils */
  /* Barre d'outils : capsule de verre collée en haut, les vignettes passent dessous (vraie réfraction) */
  .toolbar { position: sticky; top: 8px; z-index: 6; display: flex; align-items: center; gap: 6px; margin: 0 -6px 12px; padding: 5px; border-radius: 14px; }
  .toolbar > :global(*) { position: relative; z-index: 2; }
  .seg { display: flex; padding: 2px; border-radius: 10px; background: color-mix(in srgb, var(--bg) 40%, transparent); }
  .seg button { display: flex; align-items: center; gap: 6px; height: 28px; padding: 0 11px; border-radius: 8px; font-size: 12.5px; font-weight: 500; color: var(--text-3); transition: color var(--dur), background var(--dur); }
  .seg button:hover { color: var(--text); }
  .seg button.on { background: color-mix(in srgb, var(--text) 10%, transparent); color: var(--text); box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.08); }
  .search { flex: 1; display: flex; align-items: center; gap: 8px; height: 32px; padding: 0 11px; border-radius: 10px; background: color-mix(in srgb, var(--bg) 40%, transparent); color: var(--text-3); max-width: 420px; transition: box-shadow var(--dur); }
  .search:focus-within { box-shadow: inset 0 0 0 1px var(--line-2); }
  .search input { flex: 1; border: 0; outline: 0; background: transparent; user-select: text; }
  .clear { color: var(--text-3); display: grid; }
  .sort { display: flex; align-items: center; gap: 6px; height: 32px; padding: 0 10px; border-radius: 10px; color: var(--text-3); margin-left: auto; }
  .sort select { background: transparent; border: 0; outline: 0; color: var(--text-2); font-size: 12.5px; }
  .sort select option { background: var(--panel); }
  .sizes { display: flex; padding: 2px; border-radius: 10px; background: color-mix(in srgb, var(--bg) 40%, transparent); }
  .sizes button { width: 28px; height: 28px; border-radius: 8px; display: grid; place-items: center; }
  .sizes button i { display: block; border-radius: 3px; border: 1.5px solid var(--text-3); }
  .sizes button.on { background: color-mix(in srgb, var(--text) 10%, transparent); }
  .sizes button.on i { border-color: var(--text); }
  .filters { display: flex; align-items: center; flex-wrap: wrap; gap: 6px; margin-bottom: 20px; }
  /* Filtres : texte simple, pas de pastilles de couleur */
  .gchip, .kchip { display: inline-flex; align-items: center; gap: 6px; height: 28px; padding: 0 11px; border-radius: 99px; border: 1px solid transparent; color: var(--text-3); font-size: 12.5px; font-weight: 500; transition: color var(--dur) var(--ease), background var(--dur) var(--ease), border-color var(--dur) var(--ease); }
  .gchip:hover, .kchip:hover { color: var(--text); background: var(--panel-2); }
  .gchip i { display: none; }
  .gchip b { font-weight: 500; font-size: 11px; color: var(--text-3); font-variant-numeric: tabular-nums; }
  .gchip.on, .kchip.on { color: var(--text); border-color: var(--line-2); background: var(--panel-2); }
  .sep { width: 1px; height: 16px; background: var(--line-2); margin: 0 6px; }

  /* Grille */
  .group { margin-bottom: 30px; animation: fade-in 260ms var(--ease) both; }
  .ghead { display: flex; align-items: baseline; gap: 10px; margin-bottom: 12px; }
  .ghead h3 { display: flex; align-items: center; gap: 9px; margin: 0; font-size: 14px; font-weight: 600; letter-spacing: -0.01em; }
  .ghead h3 i { display: none; }
  .ghead span { font-size: 12px; font-variant-numeric: tabular-nums; }
  .grid { display: grid; gap: 22px 16px; }
  .grid.size-s { grid-template-columns: repeat(auto-fill, minmax(210px, 1fr)); }
  .grid.size-m { grid-template-columns: repeat(auto-fill, minmax(270px, 1fr)); }
  .grid.size-l { grid-template-columns: repeat(auto-fill, minmax(360px, 1fr)); }
  .none { padding: 60px 0; text-align: center; }
  .foot { text-align: center; font-size: 12px; margin-top: 10px; }
  /* Rendu progressif : place réservée (vide), jamais prise comme repère du défilement (sinon le navigateur
     suivrait le vide pendant que les paquets arrivent au-dessus) ; pied caché tant que tout n'est pas dessiné ;
     groupe ajouté par un paquet : sans fondu d'entrée */
  .more { overflow-anchor: none; }
  .foot.pending { visibility: hidden; }
  .group:global(.quiet) { animation: none; }
  .empty { max-width: 760px; margin: 70px auto; display: flex; flex-direction: column; gap: 14px; }
  .empty h2 { font-weight: 600; font-size: 28px; letter-spacing: -0.03em; margin: 0; }
  .empty p { margin: 0 0 12px; font-size: 15px; max-width: 560px; }
  .tips { display: grid; grid-template-columns: repeat(3, 1fr); gap: 12px; }
  .tip { display: flex; gap: 12px; padding: 16px; border-radius: var(--radius); background: var(--panel); border: 1px solid var(--line); }
  .tip :global(svg) { color: var(--text-2); flex: none; margin-top: 2px; }
  .tip div { display: flex; flex-direction: column; gap: 4px; font-size: 13px; }
  .tip .keys { display: flex; align-items: center; gap: 4px; margin-top: 4px; }
  .tip .plus { color: var(--text-3); font-size: 11px; }
  .setkey { align-self: flex-start; margin-top: 2px; padding: 0; font-size: 12.5px; color: var(--text-2); text-decoration: underline; text-underline-offset: 3px; text-decoration-color: var(--line-2); transition: color var(--dur) var(--ease); }
  .setkey:hover { color: var(--text); }

  .bar { position: absolute; left: 50%; bottom: 20px; transform: translateX(-50%); display: flex; align-items: center; gap: 6px; padding: 6px 6px 6px 16px; border-radius: 16px; z-index: 7; }
  .bar > :global(*) { position: relative; z-index: 2; }
  .bar > span { margin-right: 8px; font-size: 13px; color: var(--text-2); }
  .bar strong { color: var(--text); }
  .pop-wrap { position: relative; }
  .colbar { display: flex; align-items: center; gap: 8px; margin: -4px 0 16px; padding: 8px 8px 8px 12px; border-radius: 12px; background: var(--panel); border: 1px solid var(--line); color: var(--text-2); }
  .colbar strong { color: var(--text); font-weight: 600; }
  .colbar .grow { flex: 1; }
  .colbar form .field { height: 30px; width: 220px; }
</style>
