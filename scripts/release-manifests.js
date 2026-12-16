// Manifestes de mise à jour d'une release, à côté de l'installeur Precise-Gunplay-Setup-<version>.exe et de sa
// signature (.sig) :
// - latest.json pour l'updater de la version Tauri ;
// - latest.yml pour electron-updater : les versions Electron (jusqu'à la 1.22) y trouvent cet installeur, qui les
//   remplace par la version Tauri.
// Usage : node scripts/release-manifests.js <dossier> <version> <adresse de téléchargement des fichiers>
const crypto = require('crypto');
const fs = require('fs');
const path = require('path');

const [dir, version, base] = process.argv.slice(2);
if (!dir || !/^\d+\.\d+\.\d+$/.test(version || '') || !/^https?:\/\//.test(base || '')) {
  console.error('Usage : node scripts/release-manifests.js <dossier> <version> <adresse de téléchargement>');
  process.exit(1);
}

const setup = `Precise-Gunplay-Setup-${version}.exe`;
const file = path.join(dir, setup);
const data = fs.readFileSync(file);
const sha512 = crypto.createHash('sha512').update(data).digest('base64');
const date = new Date().toISOString();

fs.writeFileSync(
  path.join(dir, 'latest.yml'),
  [
    `version: ${version}`,
    'files:',
    `  - url: ${setup}`,
    `    sha512: ${sha512}`,
    `    size: ${data.length}`,
    `path: ${setup}`,
    `sha512: ${sha512}`,
    `releaseDate: '${date}'`,
    '',
  ].join('\n'),
);

const signature = fs.readFileSync(`${file}.sig`, 'utf8').trim();
const manifest = { version, pub_date: date, platforms: { 'windows-x86_64': { signature, url: `${base.replace(/\/$/, '')}/${setup}` } } };
fs.writeFileSync(path.join(dir, 'latest.json'), `${JSON.stringify(manifest, null, 2)}\n`);

console.log(`latest.yml et latest.json : ${setup} (${data.length} octets)`);
