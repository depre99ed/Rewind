// Page d'administration du compteur d'utilisateurs (servie à /admin).
// La page ne contient aucune donnée : elle demande le jeton, le garde le temps de l'onglet (sessionStorage),
// puis lit /v1/admin/stats avec l'en-tête Authorization. Le jeton ne passe jamais dans l'adresse.

export const ADMIN_HTML = /* html */ `<!doctype html>
<html lang="fr">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex, nofollow">
<title>Rewind · utilisateurs</title>
<style>
  :root {
    --bg: #f6f6f4; --surface: #ffffff; --line: #e3e3df; --text: #17171a; --muted: #6b6b73; --accent: #5d7d00; --bar: #c9c9c3; --danger: #b42318;
    --s1: 4px; --s2: 8px; --s3: 12px; --s4: 16px; --s5: 24px; --s6: 32px; --r1: 6px; --r2: 10px;
  }
  @media (prefers-color-scheme: dark) {
    :root { --bg: #0e0e10; --surface: #17171a; --line: #26262b; --text: #f2f2f3; --muted: #9a9aa3; --accent: #c8f031; --bar: #3a3a41; --danger: #ff8a80; }
  }
  * { box-sizing: border-box; }
  html { color-scheme: light dark; }
  body { margin: 0; background: var(--bg); color: var(--text); font: 400 14px/1.5 system-ui, "Segoe UI", sans-serif; font-variant-numeric: tabular-nums; }
  main { max-width: 880px; margin: 0 auto; padding: var(--s6) var(--s4) 64px; }
  h1 { font-size: 18px; font-weight: 600; margin: 0 0 var(--s1); }
  h2 { font-size: 13px; font-weight: 500; color: var(--muted); margin: var(--s6) 0 var(--s3); }
  p.sub { color: var(--muted); margin: 0 0 var(--s5); }
  form { display: flex; gap: var(--s2); max-width: 420px; }
  input { flex: 1; min-width: 0; padding: var(--s2) var(--s3); background: var(--surface); color: var(--text); border: 1px solid var(--line); border-radius: var(--r1); font: inherit; }
  button { padding: var(--s2) var(--s4); background: var(--text); color: var(--bg); border: 0; border-radius: var(--r1); font: inherit; font-weight: 500; cursor: pointer; }
  input:focus-visible, button:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .err { color: var(--danger); margin-top: var(--s3); min-height: 1.5em; }
  .figures { display: grid; grid-template-columns: repeat(4, 1fr); gap: var(--s3); }
  .fig { background: var(--surface); border: 1px solid var(--line); border-radius: var(--r2); padding: var(--s4); }
  .fig b { display: block; font-size: 28px; font-weight: 600; line-height: 1.2; }
  .fig span { color: var(--muted); font-size: 12px; }
  .panel { background: var(--surface); border: 1px solid var(--line); border-radius: var(--r2); padding: var(--s4); }
  svg { display: block; width: 100%; height: 140px; }
  .cols { display: grid; grid-template-columns: repeat(2, 1fr); gap: var(--s3); }
  .row { display: grid; grid-template-columns: 110px 1fr 84px; align-items: center; gap: var(--s3); padding: 3px 0; }
  .row i { display: block; height: 6px; background: var(--bar); border-radius: 3px; }
  .row em { font-style: normal; text-align: right; color: var(--muted); white-space: nowrap; }
  .note { color: var(--muted); font-size: 12px; margin-top: var(--s3); }
  [hidden] { display: none !important; }
  @media (max-width: 640px) { .figures { grid-template-columns: repeat(2, 1fr); } .cols { grid-template-columns: 1fr; } }
</style>
</head>
<body>
<main>
  <h1>Rewind · utilisateurs</h1>
  <p class="sub" id="sub">Page privée.</p>

  <form id="login" autocomplete="off">
    <input id="token" type="password" placeholder="Jeton d'administration" aria-label="Jeton d'administration" required>
    <button type="submit">Ouvrir</button>
  </form>
  <div class="err" id="err" role="alert"></div>

  <section id="stats" hidden>
    <div class="figures">
      <div class="fig"><b id="f-total">–</b><span>Installations vues</span></div>
      <div class="fig"><b id="f-d1">–</b><span>Actifs aujourd'hui</span></div>
      <div class="fig"><b id="f-d7">–</b><span>Actifs sur 7 jours</span></div>
      <div class="fig"><b id="f-d30">–</b><span>Actifs sur 30 jours</span></div>
    </div>

    <h2>Nouveaux par jour (30 derniers jours)</h2>
    <div class="panel"><svg id="chart" viewBox="0 0 600 140" preserveAspectRatio="none" role="img" aria-label="Nouveaux utilisateurs par jour"></svg></div>
    <p class="note" id="since"></p>

    <h2>Actifs sur 30 jours, répartition</h2>
    <div class="cols">
      <div class="panel"><div id="t-version"></div></div>
      <div class="panel"><div id="t-os"></div></div>
      <div class="panel"><div id="t-gpu"></div></div>
      <div class="panel"><div id="t-lang"></div></div>
    </div>
  </section>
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
  function stored() { try { return sessionStorage.getItem(KEY) || ""; } catch (e) { return ""; } }
  function keep(t) { try { if (t) sessionStorage.setItem(KEY, t); else sessionStorage.removeItem(KEY); } catch (e) {} }

  function table(id, title, rows, names) {
    var host = $(id); host.textContent = "";
    var h = document.createElement("div"); h.className = "note"; h.style.marginTop = "0"; h.style.marginBottom = "8px"; h.textContent = title; host.appendChild(h);
    var total = rows.reduce(function (s, r) { return s + r.n; }, 0) || 1;
    rows.forEach(function (r) {
      var row = document.createElement("div"); row.className = "row";
      var a = document.createElement("span"); a.textContent = (names && names[r.k]) || r.k;
      var bar = document.createElement("i"); bar.style.width = Math.max(2, Math.round(r.n / total * 100)) + "%";
      var c = document.createElement("em"); c.textContent = r.n + " · " + Math.round(r.n / total * 100) + " %";
      row.appendChild(a); row.appendChild(bar); row.appendChild(c); host.appendChild(row);
    });
  }

  function chart(days) {
    var svg = $("chart"); svg.textContent = "";
    var ns = "http://www.w3.org/2000/svg", W = 600, H = 140, pad = 16, n = days.length;
    var max = Math.max.apply(null, days.map(function (d) { return d.n; }).concat([1]));
    var bw = (W - 2) / n;
    days.forEach(function (d, i) {
      var h = d.n ? Math.max(2, (H - pad - 4) * d.n / max) : 0;
      var r = document.createElementNS(ns, "rect");
      r.setAttribute("x", String(1 + i * bw + 1)); r.setAttribute("width", String(Math.max(1, bw - 3)));
      r.setAttribute("y", String(H - pad - h)); r.setAttribute("height", String(h)); r.setAttribute("rx", "2");
      r.setAttribute("fill", i === n - 1 ? "var(--accent)" : "var(--bar)");
      var t = document.createElementNS(ns, "title"); t.textContent = d.day + " : " + d.n; r.appendChild(t);
      svg.appendChild(r);
    });
    [0, Math.floor(n / 2), n - 1].forEach(function (i) {
      var t = document.createElementNS(ns, "text");
      t.setAttribute("x", String(i === 0 ? 1 : i === n - 1 ? W - 1 : W / 2)); t.setAttribute("y", String(H - 2));
      t.setAttribute("text-anchor", i === 0 ? "start" : i === n - 1 ? "end" : "middle");
      t.setAttribute("font-size", "11"); t.setAttribute("fill", "var(--muted)"); t.textContent = days[i].day.slice(5);
      svg.appendChild(t);
    });
  }

  function show(s) {
    $("login").hidden = true; $("stats").hidden = false; $("err").textContent = "";
    $("sub").textContent = "Mis à jour " + new Date().toLocaleTimeString("fr-FR", { hour: "2-digit", minute: "2-digit" }) + ". Les jours sont en UTC.";
    $("f-total").textContent = s.total; $("f-d1").textContent = s.active1; $("f-d7").textContent = s.active7; $("f-d30").textContent = s.active30;
    chart(s.newPerDay);
    $("since").textContent = s.since ? "Premier signal reçu le " + s.since + ". Les utilisateurs déjà installés avant sont comptés comme nouveaux le jour de leur mise à jour." : "Aucun signal reçu pour l'instant.";
    table("t-version", "Version de Rewind", s.versions);
    table("t-os", "Windows", s.os, NAMES.os);
    table("t-gpu", "Encodeur matériel", s.gpu, NAMES.gpu);
    table("t-lang", "Langue", s.lang, NAMES.lang);
  }

  function load(token) {
    return fetch("/v1/admin/stats", { headers: { authorization: "Bearer " + token }, cache: "no-store" }).then(function (r) {
      if (r.status === 401 || r.status === 404) throw new Error("Jeton refusé.");
      if (!r.ok) throw new Error("Erreur du guichet (" + r.status + ").");
      return r.json();
    }).then(function (s) { keep(token); show(s); });
  }

  $("login").addEventListener("submit", function (e) {
    e.preventDefault();
    var t = $("token").value.trim(); $("token").value = "";
    load(t).catch(function (x) { $("err").textContent = x.message; });
  });
  var t0 = stored();
  if (t0) load(t0).catch(function () { keep(""); });
})();
</script>
</body>
</html>
`;
