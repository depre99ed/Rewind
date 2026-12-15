// Test du compteur d'utilisateurs anonyme : signal quotidien, validation, limites, page admin et jeton.
// Usage : node test/compteur.mjs http://127.0.0.1:8787 <jeton>
//   (wrangler dev --local --var ADMIN_TOKEN:<jeton> lancé à côté, jeton de 24 caractères au moins)
import { randomBytes } from "node:crypto";

const BASE = process.argv[2] ?? "http://127.0.0.1:8787";
const TOKEN = process.argv[3] ?? "";
let failures = 0;
const check = (ok, label) => {
  console.log(`${ok ? "OK   " : "RATÉ "} ${label}`);
  if (!ok) failures++;
};
const hex32 = () => randomBytes(16).toString("hex");
const ping = (body, raw) => fetch(`${BASE}/v1/ping`, { method: "POST", body: raw ?? JSON.stringify(body) });
const stats = (token) => fetch(`${BASE}/v1/admin/stats`, { headers: token === undefined ? {} : { authorization: `Bearer ${token}` } });

// --- Jeton et page : sans jeton valide, rien ne sort
check((await stats(undefined)).status === 401, "statistiques sans jeton : refusées (401)");
check((await stats("mauvais-jeton-mauvais-jeton-1234")).status === 401, "statistiques avec un mauvais jeton : refusées (401)");
const page = await fetch(`${BASE}/admin`);
const html = await page.text();
check(page.status === 200 && html.includes("Rewind · utilisateurs"), "la page /admin répond");
check(!/[0-9a-f]{32}/.test(html), "la page ne contient aucune donnée");
check((page.headers.get("content-security-policy") ?? "").includes("default-src 'none'"), "la page a une politique de sécurité stricte");

const before = await (await stats(TOKEN)).json();
check(typeof before.total === "number" && Array.isArray(before.newPerDay) && before.newPerDay.length === 30, "statistiques lisibles avec le bon jeton");

// --- Un nouveau numéro
const a = hex32();
let r = await ping({ id: a, v: "0.4.19", os: "10", gpu: "amd", lang: "fr" });
check(r.status === 200, "nouveau numéro accepté");
let s = await (await stats(TOKEN)).json();
check(s.total === before.total + 1, "le total monte de 1");
check(s.active1 === before.active1 + 1 && s.active7 === before.active7 + 1 && s.active30 === before.active30 + 1, "il est actif aujourd'hui, 7 et 30 jours");
check(s.newPerDay.at(-1).n === before.newPerDay.at(-1).n + 1, "il compte comme nouveau aujourd'hui");
check(s.versions.some((x) => x.k === "0.4.19") && s.os.some((x) => x.k === "10") && s.gpu.some((x) => x.k === "amd") && s.lang.some((x) => x.k === "fr"), "répartitions version / Windows / encodeur / langue");

// --- Même numéro, même jour : rien ne change
r = await ping({ id: a, v: "0.4.19", os: "10", gpu: "amd", lang: "fr" });
s = await (await stats(TOKEN)).json();
check(r.status === 200 && s.total === before.total + 1, "même numéro le même jour : pas compté deux fois");

// --- Mise à jour de version le même jour : l'étiquette suit, le total ne bouge pas
await ping({ id: a, v: "0.4.20", os: "10", gpu: "amd", lang: "fr" });
s = await (await stats(TOKEN)).json();
check(s.total === before.total + 1 && s.versions.some((x) => x.k === "0.4.20"), "nouvelle version : l'étiquette suit sans doublon");

// --- Valeurs hors liste : ramenées à « ? » (aucune chaîne libre n'est gardée)
const b = hex32();
await ping({ id: b, v: "pirate; DROP TABLE", os: "Windows 11 Pro 23H2", gpu: "NVIDIA GeForce RTX 5070", lang: "klingon", nom: "Jean", pc: "PC-DE-JEAN" });
s = await (await stats(TOKEN)).json();
const all = JSON.stringify(s);
check(!all.includes("pirate") && !all.includes("RTX") && !all.includes("klingon") && !all.includes("Jean") && !all.includes("PC-DE-JEAN") && !all.includes("23H2"), "aucune valeur libre n'est gardée (version, Windows, carte, langue, champs inconnus)");
check(s.os.some((x) => x.k === "?") && s.gpu.some((x) => x.k === "?") && s.lang.some((x) => x.k === "?"), "valeurs inconnues ramenées à « ? »");

// --- Refus
check((await ping({ id: "pas-un-numero" })).status === 400, "numéro invalide : refusé (400)");
check((await ping({ id: hex32().toUpperCase() })).status === 400, "numéro en majuscules : refusé (400)");
check((await ping(null, "pas du json")).status === 400, "corps illisible : refusé (400)");
check((await ping(null, JSON.stringify({ id: hex32(), pad: "x".repeat(2000) }))).status === 413, "corps trop gros : refusé (413)");

// --- Limite de nouveaux numéros par adresse et par jour (40)
let refused = 0;
for (let i = 0; i < 45; i++) if ((await ping({ id: hex32(), v: "0.4.19", os: "11", gpu: "nvidia", lang: "en" })).status === 429) refused++;
check(refused > 0, `limite par adresse : ${refused} refus sur 45 nouveaux numéros`);

console.log(failures === 0 ? "\nTout est bon." : `\n${failures} test(s) raté(s).`);
process.exit(failures === 0 ? 0 : 1);
