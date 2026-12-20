// Activité de la fenêtre (2026-11-24, audit de performances).
//
// Rewind tourne des heures à côté d'un jeu : quand sa fenêtre est réduite, masquée ou simplement
// derrière le jeu, l'interface ne doit presque rien consommer. Ce module expose deux états réactifs :
//  - `visible` : la fenêtre est à l'écran (pas réduite, pas cachée) ;
//  - `active`  : à l'écran ET au premier plan (la fenêtre a le focus).
// Il pose aussi `data-bg="1"` sur <html> quand la fenêtre n'est pas active : le CSS met alors toutes
// les animations en pause (aucun changement visible quand la fenêtre est au premier plan).
//
// Audit de performances du 2026-12-20 : dans WebView2, `document.hidden` reste FAUX fenêtre réduite
// (pièges Rewind, 2026-11-24), donc `visible` ne devenait jamais faux et toutes les gardes « fenêtre
// réduite » étaient sans effet. On demande maintenant à la fenêtre elle-même (isMinimized, isVisible) :
// au démarrage, au focus, à la perte du focus et après un redimensionnement (réduire puis rouvrir la
// fenêtre envoie toujours un redimensionnement, même sans focus). Si la question échoue : visible,
// comme avant.

import { getCurrentWindow } from "@tauri-apps/api/window";

class Activity {
  visible = $state(typeof document === "undefined" ? true : !document.hidden);
  focused = $state(typeof document === "undefined" ? true : document.hasFocus());
  active = $derived(this.visible && this.focused);
  private started = false;

  start() {
    if (this.started || typeof document === "undefined") return;
    this.started = true;
    let win: ReturnType<typeof getCurrentWindow> | null = null;
    try {
      win = getCurrentWindow();
    } catch {}

    const apply = (visible: boolean) => {
      this.visible = visible;
      this.focused = document.hasFocus();
      document.documentElement.dataset.bg = this.visible && this.focused ? "" : "1";
    };

    // Lectures de la fenêtre : les réponses peuvent arriver dans le désordre (réduire = perte du focus
    // puis redimensionnement), seule la dernière lecture lancée compte.
    let seq = 0;
    let recheck: ReturnType<typeof setTimeout> | undefined;
    const sync = async () => {
      const n = ++seq;
      clearTimeout(recheck);
      let shown = true;
      let hiddenWin = false;
      if (win) {
        try {
          const [minimized, onScreen] = await Promise.all([win.isMinimized(), win.isVisible()]);
          // Réponse inattendue (aperçu navigateur…) : visible, comme avant
          hiddenWin = onScreen === false;
          shown = minimized !== true && !hiddenWin;
        } catch {}
      }
      if (n !== seq) return;
      apply(shown && !document.hidden);
      // Fenêtre cachée (pas seulement réduite) : la réafficher sans lui donner le focus n'envoie aucun
      // événement à coup sûr. Vérification de secours toutes les 5 s, dans ce seul cas (rare : la
      // fenêtre est créée au moment de l'ouvrir et la fermer la détruit).
      if (hiddenWin) recheck = setTimeout(sync, 5000);
    };

    // Focus : la fenêtre est forcément à l'écran, tout se réveille sans attendre la réponse (confirmée ensuite)
    window.addEventListener("focus", () => {
      apply(!document.hidden);
      sync();
    });
    // Perte du focus (retour au jeu, fenêtre réduite) : plus au premier plan tout de suite, visible relu
    window.addEventListener("blur", () => {
      apply(this.visible);
      sync();
    });
    document.addEventListener("visibilitychange", () => {
      apply(this.visible && !document.hidden);
      sync();
    });
    // Réduire, rouvrir, agrandir : des dizaines d'événements par seconde pendant un redimensionnement,
    // on ne relit qu'à la fin (même délai que la pause automatique, state.svelte.ts)
    if (win) {
      let resizeTimer: ReturnType<typeof setTimeout> | undefined;
      win
        .onResized(() => {
          clearTimeout(resizeTimer);
          resizeTimer = setTimeout(sync, 150);
        })
        .catch(() => {});
    }
    apply(this.visible);
    sync();
  }
}

export const activity = new Activity();
