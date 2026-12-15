// Page d'administration du compteur d'utilisateurs (servie à /admin).
// La page ne contient aucune donnée : elle demande le jeton, le garde le temps de l'onglet (sessionStorage),
// puis lit /v1/admin/stats avec l'en-tête Authorization. Le jeton ne passe jamais dans l'adresse.
// Look de l'appli (« noir instrument ») : fond noir, gris neutres, blanc pour l'action, vert seulement pour
// les signaux (barre du jour, point « à jour », focus). Une seule police : Geist, intégrée (aucun site externe).

import { GEIST_WOFF2_BASE64 } from "./geist";

export const ADMIN_HTML = /* html */ `<!doctype html>
<html lang="fr">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex, nofollow">
<meta name="color-scheme" content="dark">
<title>Rewind · utilisateurs</title>
<style>
  @font-face { font-family: "Geist"; src: url(data:font/woff2;base64,${GEIST_WOFF2_BASE64}) format("woff2"); font-weight: 100 900; font-display: swap; }
  :root {
    --bg: #000; --bg-2: #0a0a0b; --panel: #0f0f10; --panel-2: #161617;
    --line: #1c1c1e; --line-2: #2a2a2d;
    --text: #ededef; --text-2: #a0a0a6; --text-3: #6b6b71;
    --hi: #f2f2f3; --hi-ink: #09090a; --accent: #c8f031; --rec: #ff453a;
    --s1: 4px; --s2: 8px; --s3: 12px; --s4: 16px; --s5: 24px; --s6: 32px; --s7: 48px;
    --r1: 6px; --r2: 10px; --t1: 150ms; --t2: 220ms;
  }
  * { box-sizing: border-box; }
  html { color-scheme: dark; background: var(--bg); }
  body { margin: 0; background: var(--bg); color: var(--text); font: 400 14px/1.5 "Geist", system-ui, "Segoe UI", sans-serif; font-variant-numeric: tabular-nums; -webkit-font-smoothing: antialiased; }
  main { max-width: 960px; margin: 0 auto; padding: var(--s6) var(--s5) 96px; }
  .top { display: flex; align-items: center; justify-content: space-between; gap: var(--s4); padding-bottom: var(--s5); border-bottom: 1px solid var(--line); }
  .brand { display: flex; align-items: baseline; gap: var(--s3); }
  .brand b { font-size: 18px; font-weight: 600; letter-spacing: -0.01em; }
  .brand span { color: var(--text-3); }
  .meta { display: flex; align-items: center; gap: var(--s3); color: var(--text-3); font-size: 13px; }
  .dot { width: 6px; height: 6px; border-radius: 50%; background: var(--accent); }
  .dot.off { background: var(--text-3); }
  button { font: inherit; font-weight: 500; border-radius: var(--r1); cursor: pointer; transition: background var(--t1), border-color var(--t1), color var(--t1); }
  .btn { padding: 6px 12px; background: transparent; color: var(--text-2); border: 1px solid var(--line-2); }
  .btn:hover { color: var(--text); border-color: var(--text-3); }
  .btn-hi { padding: 9px 16px; background: var(--hi); color: var(--hi-ink); border: 0; }
  .btn-hi:hover { background: #fff; }
  :focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }

  .login { max-width: 360px; margin: 18vh auto 0; }
  .login h1 { font-size: 20px; font-weight: 600; margin: 0 0 var(--s1); letter-spacing: -0.01em; }
  .login p { color: var(--text-2); margin: 0 0 var(--s5); }
  .login form { display: flex; gap: var(--s2); }
  input { flex: 1; min-width: 0; padding: 9px 12px; background: var(--panel); color: var(--text); border: 1px solid var(--line-2); border-radius: var(--r1); font: inherit; }
  input::placeholder { color: var(--text-3); }
  .err { color: var(--rec); margin-top: var(--s3); min-height: 21px; }

  .figures { display: grid; grid-template-columns: repeat(4, 1fr); padding: var(--s6) 0; border-bottom: 1px solid var(--line); }
  .fig { padding: 0 var(--s5); border-left: 1px solid var(--line); }
  .fig:first-child { padding-left: 0; border-left: 0; }
  .fig b { display: block; font-size: 44px; font-weight: 500; line-height: 1.1; letter-spacing: -0.02em; }
  .fig span { display: block; margin-top: var(--s2); color: var(--text-3); font-size: 13px; }
  .fig.lead b { color: var(--hi); }

  section.block { padding: var(--s6) 0; border-bottom: 1px solid var(--line); }
  section.block:last-of-type { border-bottom: 0; }
  .head { display: flex; align-items: baseline; justify-content: space-between; gap: var(--s4); margin-bottom: var(--s4); }
  h2 { font-size: 14px; font-weight: 600; margin: 0; }
  .head small { color: var(--text-3); font-size: 13px; }
  #chart { position: relative; height: 200px; }
  #chart svg { display: block; width: 100%; height: 100%; overflow: visible; }
  #tip { position: absolute; pointer-events: none; padding: 4px 8px; background: var(--panel-2); border: 1px solid var(--line-2); border-radius: var(--r1); font-size: 12px; white-space: nowrap; opacity: 0; transition: opacity var(--t1); }
  .empty { display: none; padding: var(--s6) 0; color: var(--text-2); max-width: 520px; }
  .empty b { color: var(--text); font-weight: 600; }

  .cols { display: grid; grid-template-columns: repeat(2, 1fr); gap: var(--s6) var(--s7); }
  .split h3 { font-size: 13px; font-weight: 500; color: var(--text-3); margin: 0 0 var(--s3); }
  .row { display: grid; grid-template-columns: 112px 1fr 92px; align-items: center; gap: var(--s3); padding: 5px 0; }
  .row i { display: block; height: 4px; background: var(--panel-2); border-radius: 2px; overflow: hidden; }
  .row i u { display: block; height: 100%; background: var(--text-2); border-radius: 2px; }
  .row em { font-style: normal; text-align: right; color: var(--text-2); white-space: nowrap; }
  .row em s { text-decoration: none; color: var(--text-3); margin-left: var(--s2); }
  .none { color: var(--text-3); }
  .note { color: var(--text-3); font-size: 13px; margin: var(--s5) 0 0; max-width: 640px; }
  [hidden] { display: none !important; }
  @media (max-width: 720px) {
    main { padding: var(--s5) var(--s4) 64px; }
    .figures { grid-template-columns: repeat(2, 1fr); row-gap: var(--s5); }
    .fig:nth-child(3) { padding-left: 0; border-left: 0; }
    .fig b { font-size: 36px; }
    .cols { grid-template-columns: 1fr; }
    .top { flex-wrap: wrap; }
  }
</style>
</head>
<body>
<main>
  <section class="login" id="login" hidden>
    <h1>Rewind</h1>
    <p>Utilisateurs. Page privée, jeton d'administration requis.</p>
    <form id="form" autocomplete="off">
      <input id="token" type="password" placeholder="Jeton" aria-label="Jeton d'administration" required>
      <button class="btn-hi" type="submit">Ouvrir</button>
    </form>
    <div class="err" id="err" role="alert"></div>
  </section>

  <div id="app" hidden>
    <header class="top">
      <div class="brand"><b>rewind</b><span>Utilisateurs</span></div>
      <div class="meta"><i class="dot" id="dot"></i><span id="when">–</span><button class="btn" id="refresh" type="button">Actualiser</button></div>
    </header>

    <div class="figures">
      <div class="fig lead"><b id="f-d1">–</b><span>Actifs aujourd'hui</span></div>
      <div class="fig"><b id="f-d7">–</b><span>Actifs sur 7 jours</span></div>
      <div class="fig"><b id="f-d30">–</b><span>Actifs sur 30 jours</span></div>
      <div class="fig"><b id="f-total">–</b><span>Installations vues au total</span></div>
    </div>

    <section class="block">
      <div class="head"><h2>Nouveaux par jour</h2><small id="new-sum"></small></div>
      <div id="chart"><svg id="svg" role="img" aria-label="Nouveaux utilisateurs par jour sur 30 jours"></svg><div id="tip"></div></div>
      <div class="empty" id="empty"><b>Aucun signal reçu pour l'instant.</b><br>Un utilisateur est compté environ 2 minutes après avoir ouvert Rewind 0.4.19 ou une version plus récente, puis une fois par jour.</div>
      <p class="note" id="since"></p>
    </section>

    <section class="block">
      <div class="head"><h2>Répartition</h2><small>utilisateurs actifs sur 30 jours</small></div>
      <div class="cols">
        <div class="split" id="t-version"></div>
        <div class="split" id="t-os"></div>
        <div class="split" id="t-gpu"></div>
        <div class="split" id="t-lang"></div>
      </div>
    </section>
  </div>
</main>
<script>
(function () {
  var KEY = "rewind-admin-token";
  var $ = function (id) { return document.getElementById(id); };
  var NAMES = {
    os: { "10": "Windows 10", "11": "Windows 11", "?": "Inconnu" },
    gpu: { nvidia: "Nvidia", amd: "AMD", intel: "Intel", cpu: "Processeur seul", "?": "Inconnu" },
    lang: { fr: "Français", en: "Anglais", "?": "Inconnu" }
  };
  var TITLES = { version: "Version de Rewind", os: "Windows", gpu: "Encodeur vidéo", lang: "Langue de l'appli" };
  var last = null, timer = null;

  function stored() { try { return sessionStorage.getItem(KEY) || ""; } catch (e) { return ""; } }
  function keep(t) { try { if (t) sessionStorage.setItem(KEY, t); else sessionStorage.removeItem(KEY); } catch (e) {} }
  function fmtDay(d) { return new Date(d + "T00:00:00Z").toLocaleDateString("fr-FR", { day: "numeric", month: "short", timeZone: "UTC" }); }
  function el(tag, cls, text) { var n = document.createElement(tag); if (cls) n.className = cls; if (text !== undefined) n.textContent = text; return n; }

  function split(id, key, rows, names) {
    var host = $(id); host.textContent = "";
    host.appendChild(el("h3", "", TITLES[key]));
    if (!rows.length) { host.appendChild(el("div", "none", "Aucune donnée")); return; }
    var total = rows.reduce(function (s, r) { return s + r.n; }, 0) || 1;
    rows.forEach(function (r) {
      var pct = Math.round(r.n / total * 100);
      var row = el("div", "row");
      var bar = el("i"); var fill = el("u"); fill.style.width = Math.max(2, pct) + "%"; bar.appendChild(fill);
      var c = el("em", "", String(r.n)); c.appendChild(el("s", "", pct + " %"));
      row.appendChild(el("span", "", (names && names[r.k]) || r.k)); row.appendChild(bar); row.appendChild(c);
      host.appendChild(row);
    });
  }

  function chart(days) {
    var svg = $("svg"), box = $("chart"), tip = $("tip");
    svg.textContent = "";
    var ns = "http://www.w3.org/2000/svg", W = Math.max(280, box.clientWidth), H = box.clientHeight, top = 18, bottom = 22;
    svg.setAttribute("viewBox", "0 0 " + W + " " + H);
    var n = days.length, max = Math.max.apply(null, days.map(function (d) { return d.n; }).concat([1]));
    var plot = H - top - bottom, slot = W / n, bw = Math.max(3, slot - Math.min(6, slot * 0.35));
    function mk(tag, attrs) { var e = document.createElementNS(ns, tag); for (var k in attrs) e.setAttribute(k, attrs[k]); return e; }
    [0, 1].forEach(function (i) {
      var y = top + plot - plot * i;
      svg.appendChild(mk("line", { x1: 0, x2: W, y1: y, y2: y, stroke: "#1c1c1e", "stroke-width": 1 }));
    });
    var lab = mk("text", { x: 0, y: top - 6, fill: "#6b6b71", "font-size": 12 }); lab.textContent = max; svg.appendChild(lab);
    days.forEach(function (d, i) {
      var h = d.n ? Math.max(3, plot * d.n / max) : 0, x = i * slot + (slot - bw) / 2, y = top + plot - h;
      var isToday = i === n - 1;
      if (d.n) svg.appendChild(mk("rect", { x: x, y: y, width: bw, height: h, rx: 2, fill: isToday ? "#c8f031" : "#a0a0a6" }));
      else svg.appendChild(mk("rect", { x: x, y: top + plot - 1, width: bw, height: 1, fill: "#2a2a2d" }));
      var hit = mk("rect", { x: i * slot, y: 0, width: slot, height: H, fill: "transparent" });
      hit.addEventListener("pointerenter", function () {
        tip.textContent = fmtDay(d.day) + " : " + d.n + (d.n > 1 ? " nouveaux" : " nouveau");
        tip.style.opacity = "1";
        var left = Math.min(Math.max(0, x + bw / 2 - tip.offsetWidth / 2), W - tip.offsetWidth);
        tip.style.left = left + "px"; tip.style.top = Math.max(0, y - 30) + "px";
      });
      hit.addEventListener("pointerleave", function () { tip.style.opacity = "0"; });
      svg.appendChild(hit);
    });
    [0, Math.floor((n - 1) / 2), n - 1].forEach(function (i, k) {
      var t = mk("text", { x: k === 0 ? 0 : k === 2 ? W : (i * slot + slot / 2), y: H - 4, fill: "#6b6b71", "font-size": 12, "text-anchor": k === 0 ? "start" : k === 2 ? "end" : "middle" });
      t.textContent = fmtDay(days[i].day); svg.appendChild(t);
    });
  }

  function show(s) {
    last = s;
    $("login").hidden = true; $("app").hidden = false; $("err").textContent = "";
    $("f-d1").textContent = s.active1; $("f-d7").textContent = s.active7; $("f-d30").textContent = s.active30; $("f-total").textContent = s.total;
    $("when").textContent = "Mis à jour à " + new Date().toLocaleTimeString("fr-FR", { hour: "2-digit", minute: "2-digit" });
    $("dot").className = "dot";
    var empty = s.total === 0;
    $("empty").style.display = empty ? "block" : "none";
    $("chart").style.display = empty ? "none" : "block";
    var sum = s.newPerDay.reduce(function (a, d) { return a + d.n; }, 0);
    $("new-sum").textContent = empty ? "" : sum + " sur 30 jours · jours en UTC";
    $("since").textContent = empty ? "" : "Premier signal reçu le " + fmtDay(s.since).replace(/\\.$/, "") + ". Les utilisateurs déjà installés avant sont comptés comme nouveaux le jour de leur mise à jour.";
    if (!empty) chart(s.newPerDay);
    split("t-version", "version", s.versions);
    split("t-os", "os", s.os, NAMES.os);
    split("t-gpu", "gpu", s.gpu, NAMES.gpu);
    split("t-lang", "lang", s.lang, NAMES.lang);
  }

  function load(token, quiet) {
    return fetch("/v1/admin/stats", { headers: { authorization: "Bearer " + token }, cache: "no-store" }).then(function (r) {
      if (r.status === 401 || r.status === 404) throw new Error("Jeton refusé.");
      if (!r.ok) throw new Error("Erreur du guichet (" + r.status + ").");
      return r.json();
    }).then(function (s) { keep(token); show(s); schedule(token); }).catch(function (x) {
      if (quiet && last) { $("dot").className = "dot off"; $("when").textContent = "Connexion perdue, nouvel essai…"; schedule(token); return; }
      throw x;
    });
  }

  // Actualisation toute seule chaque minute, seulement quand l'onglet est visible
  function schedule(token) {
    clearTimeout(timer);
    timer = setTimeout(function () { if (document.hidden) schedule(token); else load(token, true); }, 60000);
  }

  function ask() { $("app").hidden = true; $("login").hidden = false; $("token").focus(); }

  $("form").addEventListener("submit", function (e) {
    e.preventDefault();
    var t = $("token").value.trim(); $("token").value = "";
    load(t).catch(function (x) { $("err").textContent = x.message; });
  });
  $("refresh").addEventListener("click", function () { var t = stored(); if (t) load(t, true).catch(ask); });
  var resize; window.addEventListener("resize", function () { clearTimeout(resize); resize = setTimeout(function () { if (last && last.total) chart(last.newPerDay); }, 120); });

  var t0 = stored();
  if (t0) load(t0).catch(function () { keep(""); ask(); }); else ask();
})();
</script>
</body>
</html>
`;
