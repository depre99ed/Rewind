-- 2026-12-15 : compteur d'utilisateurs anonyme.
-- Un numéro tiré au hasard par installation (jamais dérivé du PC), un signal par jour, rien d'autre.
-- Pas d'adresse IP, pas d'heure précise : seulement des jours. Lu par la page /admin du guichet.
-- À appliquer UNE fois sur une base existante (wrangler d1 execute rewind-amis --remote --file migrations/0004_compteur.sql).
CREATE TABLE IF NOT EXISTS installs (
  id        TEXT PRIMARY KEY,   -- 32 caractères hexadécimaux au hasard
  first_day TEXT NOT NULL,      -- AAAA-MM-JJ de la première fois vue
  last_day  TEXT NOT NULL,      -- AAAA-MM-JJ de la dernière fois vue
  version   TEXT NOT NULL,      -- version de Rewind, ex. 0.4.19
  os        TEXT NOT NULL,      -- '10' | '11' | '?'
  gpu       TEXT NOT NULL,      -- 'nvidia' | 'amd' | 'intel' | 'cpu' (aucun encodeur matériel) | '?'
  lang      TEXT NOT NULL       -- 'fr' | 'en'
);
CREATE INDEX IF NOT EXISTS installs_last ON installs (last_day);
CREATE INDEX IF NOT EXISTS installs_first ON installs (first_day);
