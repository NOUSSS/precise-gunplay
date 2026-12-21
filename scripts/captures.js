// Captures de l'interface de l'app, pour prouver un changement : la vraie interface (renderer/) dans le banc de
// démonstration (.github/media/video/demo/), avec des données fictives, sans Windows ni Riot Client.
// Usage, depuis la racine du dépôt (Playwright et Chromium installés) :
//   node scripts/captures.js                  toutes les pages, fenêtre minimale et plein écran -> captures/
//   node scripts/captures.js live stretch     seulement ces pages
//   OUT=/tmp/avant node scripts/captures.js   autre dossier, pour comparer avant et après
// Pages : home, store, wishlist, stretch, live, history, stats, party, friends, collection, settings ;
// live-pregame et live-ingame pour la partie en direct pendant la sélection d'agent et en jeu, home-offline pour
// l'accueil Riot Client fermé.
// Les images de valorant-api.com se chargent depuis le réseau : sans lui, elles manquent.
const { chromium } = require('playwright');
const http = require('http');
const fs = require('fs');
const path = require('path');

const ROOT = path.join(__dirname, '..');
const OUT = path.resolve(process.env.OUT || path.join(ROOT, 'captures'));
const PAGES = ['home', 'store', 'wishlist', 'stretch', 'live-pregame', 'live-ingame', 'history', 'stats', 'party',
  'friends', 'collection', 'settings', 'home-offline'];
// Taille minimale de la fenêtre de l'app (src-tauri/src/main.rs) et plein écran 1080p.
const SIZES = [{ name: 'min', width: 1040, height: 680 }, { name: '1080p', width: 1920, height: 1080 }];
const TYPES = { '.html': 'text/html; charset=utf-8', '.js': 'text/javascript', '.css': 'text/css', '.png': 'image/png',
  '.webp': 'image/webp', '.svg': 'image/svg+xml', '.json': 'application/json', '.woff2': 'font/woff2' };

function serve() {
  const srv = http.createServer((req, res) => {
    const file = path.join(ROOT, decodeURIComponent(new URL(req.url, 'http://x').pathname));
    if (!file.startsWith(ROOT) || !fs.existsSync(file) || fs.statSync(file).isDirectory()) return res.writeHead(404).end();
    res.writeHead(200, { 'Content-Type': TYPES[path.extname(file)] || 'application/octet-stream' });
    fs.createReadStream(file).pipe(res);
  });
  return new Promise((resolve) => srv.listen(0, '127.0.0.1', () => resolve(srv)));
}

(async () => {
  const asked = process.argv.slice(2);
  // Un nom de page prend aussi ses variantes : live donne live-pregame et live-ingame.
  const pages = asked.length ? PAGES.filter((p) => asked.includes(p) || asked.includes(p.split('-')[0])) : PAGES;
  const unknown = asked.filter((a) => !PAGES.some((p) => p === a || p.split('-')[0] === a));
  if (unknown.length) throw new Error(`Page inconnue : ${unknown.join(', ')}. Pages : ${PAGES.join(', ')}`);
  fs.mkdirSync(OUT, { recursive: true });
  const srv = await serve();
  const url = `http://127.0.0.1:${srv.address().port}/.github/media/video/demo/index.html?nocaption`;
  const browser = await chromium.launch();
  const errors = [];
  try {
    for (const size of SIZES) {
      const page = await browser.newPage({ viewport: { width: size.width, height: size.height } });
      page.on('pageerror', (e) => errors.push(`${size.name} : ${e.message}`));
      // Horloge réelle : timeshim.js ne sert qu'au tournage image par image de la vidéo.
      await page.route('**/timeshim.js', (route) => route.fulfill({ contentType: 'text/javascript', body: '' }));
      await page.goto(url);
      await page.evaluate(() => window.__demo.ready);
      for (const name of pages) {
        const [target, variant] = name.split('-');
        await page.evaluate(async ({ target, variant }) => {
          const demo = window.__demo;
          demo.connected(variant !== 'offline');
          if (target === 'live') demo.live(variant);
          await demo.go(target);
        }, { target, variant });
        await page.waitForTimeout(400); // fin des transitions (page active du menu)
        const file = path.join(OUT, `${name}-${size.name}.png`);
        await page.screenshot({ path: file });
        console.log(path.relative(process.cwd(), file));
      }
      await page.close();
    }
  } finally {
    await browser.close();
    srv.close();
  }
  if (errors.length) {
    console.error(`Erreurs de la page :\n${errors.join('\n')}`);
    process.exit(1);
  }
})().catch((e) => {
  console.error(e);
  process.exit(1);
});
