# Precise Gunplay

Compagnon VALORANT pour Windows. Le produit est décrit dans `PRODUCT.md`, le design de l'app dans
`renderer/DESIGN.md`, celui du site dans `DESIGN.md`.

## Pièges

- L'app livrée est la version Tauri : logique en Rust dans `src-tauri/src/`, interface `renderer/` affichée par
  WebView2 avec le pont `window.api` de `src-tauri/src/init.js`. `main.js`, `preload.js`, `src/` et `test/` sont la
  version Electron (jusqu'à la 1.22), plus compilée : un changement de comportement se fait dans le Rust.
- La version vient de `package.json` seul (`tauri.conf.json` la lit) ; celle de `src-tauri/Cargo.toml` ne sert pas.
- Le Rust ne compile que pour Windows. Depuis Linux, `cargo check --target x86_64-pc-windows-msvc` dans
  `src-tauri/` (après `rustup target add x86_64-pc-windows-msvc`) ; `cargo test` tourne sur Windows, en CI.
- `.github/media/video/demo/mock-api.js` imite chaque canal de `window.api` pour le banc de démonstration (vidéo,
  captures) : un canal ajouté ou changé dans `src-tauri/src/app.rs` s'y reporte.

## Interdits

- Aucune action sur le compte par le Riot Client : Riot peut sanctionner. Gestion du groupe et messages restent grisés
  (`restrictions` dans `src-tauri/src/app.rs`) ; sélection d'agent, agent auto et esquive ont été retirés.
- Jamais d'accès au processus du jeu (mémoire, injection) : seulement le journal `ShooterGame.log`, les API locales du
  Riot Client et l'écran.

## Travail

- Vérifier avant de dire fini : `npm run check` (syntaxe de tout le JS ; ses tests ne couvrent que le code Electron), et pour le Rust
  `cargo check --target x86_64-pc-windows-msvc` ou `cargo test` sous Windows (la CI lance `npm run check` et
  `cargo test` sur chaque PR). Pour l'interface : `node scripts/captures.js [pages]` (vraie interface, données fictives, fenêtre
  minimale et 1080p). Montrer la preuve (sortie de commande, capture, essai) dans la PR ou la réponse.
- Prouver un correctif n'oblige pas à garder un test. Un test ne reste que s'il attrape une régression plausible que
  les types, le lint et les tests existants ne verraient pas ; « Tests gardés : aucun » est une réponse normale.
  Étendre un test existant plutôt que créer un fichier. Pas de test qui recopie une constante.
- Avant de dire fini, repasser les surfaces que le changement peut toucher et dire lesquelles s'appliquaient :
  fenêtre minimale (1040 × 680) et grand écran ; Riot Client fermé, au menu, en sélection d'agent, en partie ;
  installeur et version portable ; installations venues d'Electron (`migration.rs`, `src-tauri/windows/hooks.nsh`)
  quand on touche aux données, réglages ou raccourcis ; banc de démonstration ; illustrations de l'app dans `site/`
  (jetons `--p-`) ; site sur ordinateur et téléphone.
- Relecture : avant la PR, faire relire le diff complet par un sous-agent neuf, en lui donnant seulement la branche de
  base, l'objectif en une phrase et la profondeur, jamais son propre raisonnement. « Aucun bug » est une réponse
  normale ; vérifier chaque bug rapporté avant de le corriger.
- Une même correction demandée deux fois devient une vérification (règle de lint, test, script) plutôt qu'une ligne de
  consigne ; une ligne de consigne seulement si rien ne peut la vérifier. Une règle que l'ancien code viole garde une
  liste d'exceptions, elle n'est jamais coupée.
- Consignes : n'écrire que ce que le code ne dit pas (pièges, décisions, commandes, interdits) ; réécrire un passage
  plutôt que d'empiler.
