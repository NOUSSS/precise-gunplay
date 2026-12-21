// Cohérence du dépôt : ce que les consignes demandaient et que rien ne vérifiait. Lit les sources, sans rien lancer.
const test = require('node:test');
const assert = require('node:assert/strict');
const crypto = require('crypto');
const fs = require('fs');
const path = require('path');
const { execFileSync } = require('child_process');

const ROOT = path.join(__dirname, '..');
const read = (f) => fs.readFileSync(path.join(ROOT, f), 'utf8').replace(/\r\n/g, '\n');
const all = (text, re) => [...text.matchAll(re)].map((m) => m[1]);
const unique = (list) => [...new Set(list)].sort();
// Morceau de source entre deux repères : un repère disparu fait échouer le test plutôt que de le vider.
function between(text, start, end) {
  const i = text.indexOf(start);
  const j = text.indexOf(end, i + start.length);
  assert.ok(i >= 0 && j > i, `Repère introuvable : ${start}`);
  return text.slice(i + start.length, j);
}
const noComments = (css) => css.replace(/\/\*[\s\S]*?\*\//g, (c) => c.replace(/[^\n]/g, ' '));

test('chaque canal de window.api existe dans l\'app et dans le banc de démonstration', () => {
  const rust = between(read('src-tauri/src/app.rs'), 'match ch {', '\n            _ => err(');
  const arms = unique(all(rust, /^ {12}("[^=]+?) =>/gm).flatMap((a) => all(a, /"([\w-]+)"/g)));
  const mock = unique(all(between(read('.github/media/video/demo/mock-api.js'), 'const HANDLERS = {', '\n  };'), /^ {4}'?([\w-]+)'?: \{/gm));
  const called = unique(all(read('renderer/app.js'), /\bcall\('([\w-]+)'/g));
  assert.ok(called.length > 20, 'Appels introuvables dans renderer/app.js');
  assert.deepEqual(mock, arms, 'mock-api.js et app.rs n\'ont pas les mêmes canaux');
  assert.deepEqual(called.filter((c) => !arms.includes(c)), [], 'Canaux appelés par app.js, absents de app.rs');

  const events = (f) => unique(all(between(read(f), 'EVENTS = new Set([', '])'), /'([\w-]+)'/g));
  assert.deepEqual(events('.github/media/video/demo/mock-api.js'), events('src-tauri/src/init.js'), 'Événements différents');
});

// ---------- Interface de l'app ----------
const stylesheets = fs.readdirSync(path.join(ROOT, 'renderer')).filter((f) => f.endsWith('.css')).map((f) => `renderer/${f}`);
const tokens = (css) => Object.fromEntries([...between(css, ':root {', '\n}').matchAll(/--([\w-]+): ([^;]+);/g)].map((m) => [m[1], m[2]]));
const TOKENS = tokens(noComments(read('renderer/styles.css')));

function hex(oklch) {
  const [L, C, H] = oklch.match(/[\d.]+/g).map(Number);
  const a = C * Math.cos((H * Math.PI) / 180);
  const b = C * Math.sin((H * Math.PI) / 180);
  const l = (L + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const m = (L - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s = (L - 0.0894841775 * a - 1.291485548 * b) ** 3;
  return [4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s, -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
    -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s]
    .map((c) => (c <= 0.0031308 ? 12.92 * c : 1.055 * c ** (1 / 2.4) - 0.055))
    .map((c) => Math.round(Math.min(1, Math.max(0, c)) * 255).toString(16).padStart(2, '0')).join('');
}

test('la fenêtre reprend le fond et le texte de styles.css', () => {
  const bg = read('src-tauri/src/main.rs').match(/background_color\(tauri::window::Color\(0x(\w\w), 0x(\w\w), 0x(\w\w)/);
  assert.equal(bg?.slice(1).join(''), hex(TOKENS.ground), 'Fond dans src-tauri/src/main.rs, jeton --ground');
  const text = read('src-tauri/src/init.js').match(/\.pg-caption button \{[^}]*?[; ]color: #(\w{6})/);
  assert.equal(text?.[1], hex(TOKENS.text), 'Boutons dans src-tauri/src/init.js, jeton --text');
});

test('les feuilles de l\'app suivent les règles de renderer/DESIGN.md', () => {
  const sizes = Object.keys(TOKENS).filter((t) => /^t-\d+$/.test(t)).map((t) => TOKENS[t]);
  const weights = Object.keys(TOKENS).filter((t) => t.startsWith('w-')).map((t) => TOKENS[t]);
  const isVar = (v) => /^var\(--[\w-]+\)$/.test(v);
  const rules = {
    'font-size': [(v) => isVar(v) || sizes.includes(v) || v.endsWith('em'), 'taille hors de l\'échelle --t-*'],
    'font-weight': [(v) => isVar(v) || weights.includes(v), 'graisse hors de --w-*'],
    'font-family': [(v) => v === 'var(--font)', 'une seule police, var(--font)'],
    'letter-spacing': [(v) => v === '0', 'pas de lettres espacées'],
    'text-transform': [(v, sel) => v === 'none' || sel.endsWith('::first-letter'), 'pas de capitales forcées'],
  };
  const errors = [];
  for (const file of stylesheets) {
    const css = noComments(read(file));
    for (const block of css.matchAll(/([^{};]+)\{([^{}]*)\}/g)) {
      for (const d of block[2].matchAll(/(?:^|[;\s])([a-z-]+):\s*([^;]+)/g)) {
        const [ok, why] = rules[d[1]] || [];
        if (!ok || ok(d[2].trim(), block[1].trim())) continue;
        const line = css.slice(0, block.index + block[1].length + 1 + d.index).split('\n').length;
        errors.push(`${file}:${line} ${d[1]}: ${d[2].trim()} (${why})`);
      }
    }
    // Une autre feuille peut recopier un jeton, pas lui donner une autre valeur.
    for (const [name, value] of Object.entries(tokens(css))) {
      if (TOKENS[name] && TOKENS[name] !== value) errors.push(`${file} --${name}: ${value} (styles.css : ${TOKENS[name]})`);
    }
  }
  assert.deepEqual(errors, []);
});

test('la CSP du site porte l\'empreinte du script en ligne', () => {
  const scripts = all(read('site/index.html'), /<script>([\s\S]*?)<\/script>/g);
  assert.ok(scripts.length, 'Aucun script en ligne dans site/index.html');
  const expected = scripts.map((s) => `sha256-${crypto.createHash('sha256').update(s).digest('base64')}`);
  for (const file of ['site/_headers', 'site/nginx.conf']) {
    const policies = read(file).split('\n').filter((l) => l.includes('Content-Security-Policy'));
    assert.ok(policies.length, `Pas de CSP dans ${file}`);
    for (const p of policies) assert.deepEqual(all(p, /'(sha256-[^']+)'/g), expected, file);
  }
});

test('l\'app et le site vouvoient', () => {
  const files = execFileSync('git', ['ls-files', '--cached', '--others', '--exclude-standard', 'renderer', 'site', 'src-tauri/src'], { cwd: ROOT, encoding: 'utf8' })
    .split('\n').filter((f) => /\.(js|html|rs)$/.test(f));
  const errors = [];
  for (const file of files) {
    read(file).split('\n').forEach((line, i) => {
      const text = line.replace(/(^|\s)\/\/.*$/, '').replace(/&nbsp;/g, ' ');
      const m = text.match(/(?<![\wÀ-ÿ.$-])(?:(?:tu|toi|te|ton|ta|tes) (?=[a-zà-ÿ])|t[’'](?=[aàâeéèêiîoôuyh][a-zà-ÿ]))[\wÀ-ÿ]+/i);
      if (m) errors.push(`${file}:${i + 1} ${m[0]}`);
    });
  }
  assert.deepEqual(errors, []);
});

// ---------- Consignes ----------
// Taille maximale en caractères : alléger le fichier avant de relever une limite.
const LIMITS = { 'AGENTS.md': 5000, 'CLAUDE.md': 200, 'PRODUCT.md': 5000, 'DESIGN.md': 6000, 'renderer/DESIGN.md': 9000 };

test('les consignes restent courtes et citent des fichiers qui existent', () => {
  const tracked = execFileSync('git', ['ls-files', '--cached', '--others', '--exclude-standard'], { cwd: ROOT, encoding: 'utf8' }).split('\n');
  const exists = (p) => tracked.some((f) => f === p || f.startsWith(p.endsWith('/') ? p : `${p}/`));
  for (const [file, max] of Object.entries(LIMITS)) {
    const text = read(file);
    assert.ok(text.length <= max, `${file} : ${text.length} caractères, limite ${max}`);
    const dir = path.posix.dirname(file);
    const missing = all(text, /`([\w./-]+(?:\/|\.(?:js|json|rs|md|css|html|nsh|toml|conf|yml|png|svg|mp4|webp|txt|woff2)))`/g)
      .filter((p) => !exists(p) && !exists(path.posix.join(dir, p)) && !tracked.some((f) => f.endsWith(`/${p}`)));
    assert.deepEqual(missing, [], `${file} cite des fichiers absents`);
  }
});
