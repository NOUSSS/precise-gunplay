# Precise Gunplay

<a href=".github/media/presentation.mp4"><img src=".github/media/presentation.webp" alt="Présentation de Precise Gunplay" width="100%"></a>

<p align="center"><a href=".github/media/presentation.mp4">▶ Voir la vidéo avec le son</a></p>

## Télécharger

Va sur la page [**Releases**](https://github.com/NOUSSS/precise-gunplay/releases/latest) et prends :
- `Precise-Gunplay-Setup-x.y.z.exe` : **installeur recommandé**, qui se met à jour automatiquement ;
- `Precise-Gunplay-Portable-x.y.z.exe` : version sans installation (elle te prévient des nouvelles versions, mais la mise à jour est manuelle).

> L'app n'est pas signée numériquement : au premier lancement, Windows SmartScreen peut afficher « Windows a protégé votre ordinateur ».
> Clique sur **Informations complémentaires** puis **Exécuter quand même**.

## Résolution étirée

Onglet **Résolution étirée** : choisissez la résolution et activez l'interrupteur. Ensuite, tout est automatique :
- dès le lancement de VALORANT, avant l'ouverture de sa fenêtre, les écrans passent sur le pilote générique de Windows
  (désactivés dans le Gestionnaire de périphériques, rubrique Moniteurs), sans que l'image change ;
- à la fin de l'écran de chargement, quand la partie devient jouable, l'écran passe en résolution étirée, à la même fréquence ;
- à la fin de la partie ou en la quittant, la résolution native revient ; à la fermeture du jeu, les écrans retrouvent leur pilote.

La partie est suivie dans le journal de VALORANT (`%LOCALAPPDATA%\VALORANT\Saved\Logs\ShooterGame.log`), lu comme un simple
fichier texte. S'il est illisible, le serveur de jeu de Riot prend le relais, avec 30 s d'attente pour le chargement.
Une résolution absente de la liste (1440 × 1080 par exemple) se saisit avec « Autre résolution… » : sur une carte AMD,
l'app la crée elle-même ; sur une autre carte, elle indique comment la créer dans son panneau.
Les raccourcis (Ctrl+F8 et Ctrl+F9 par défaut) et le réglage automatique de VALORANT sont dans les réglages avancés.

Le passage sur le pilote générique demande une autorisation administrateur une seule fois (bouton **Autoriser**) : elle crée deux
tâches planifiées dans le dossier « Precise Gunplay » du Planificateur de tâches. Après une mise à jour qui change ce
script, la page propose de la renouveler. L'app ne touche jamais au processus du jeu.
Réglez aussi la mise à l'échelle de la carte graphique sur plein écran (AMD : Mise à l'échelle GPU ; NVIDIA : Plein écran, effectuée sur le GPU).

## Liste de souhaits

Onglet **Liste de souhaits** : choisissez dans le catalogue (recherche, filtre par arme) les skins que vous attendez.
La liste est celle de PX-0, le bot Discord : il envoie un message privé quand l'un d'eux arrive dans la boutique du jour
ou le marché nocturne, même PC éteint. Une fois la liste autorisée (bouton de l'onglet, ou dans les paramètres), l'app
transmet à PX-0 le jeton de session du Riot Client à chaque lecture ou modification : PX-0 le fait vérifier par Riot
pour savoir à quel compte il appartient, et ne le conserve pas. Les skins de la liste sont marqués d'une étoile dans la
boutique.

Un compte Riot que PX-0 ne connaît pas encore se connecte depuis l'onglet, sans `/valorant connexion` : connexion
Discord dans le navigateur (PX-0 apprend à qui écrire), puis QR code Riot Mobile affiché dans l'app (PX-0 obtient la
session Riot qui lui sert à lire la boutique chaque jour). Le même QR code renouvelle une session expirée.

## Lancer / compiler

Sous Windows, avec Rust et Node :

```bash
cd src-tauri
cargo run                                   # lancer l'app
npx @tauri-apps/cli@2.13.1 build            # installeur dans target/release/bundle/nsis/ (demande TAURI_SIGNING_PRIVATE_KEY)
```

`npm run check` vérifie le JavaScript, `node scripts/captures.js` prend des captures de l'interface avec des données
fictives (Playwright). `main.js` et `src/` sont l'ancienne version Electron, plus compilée.

## Publier une mise à jour

1. Change `"version"` dans `package.json` (ex : `1.0.1`) et commit.
2. Crée et pousse le tag correspondant :
   ```bash
   git tag v1.0.1
   git push origin main --tags
   ```
3. GitHub Actions compile l'app et publie la Release. Les versions installées téléchargent la mise à jour en arrière-plan
   et l'installent au prochain redémarrage.

## Avertissement

Projet non officiel, ni approuvé ni affilié à Riot Games. Il utilise les API non documentées du client.
Les fonctions qui agissent sur le compte via le Riot Client (gestion du groupe, envoi de messages) sont désactivées dans l'app :
Riot peut les sanctionner. Elles restent visibles mais grisées (voir `restrictions` dans `src-tauri/src/app.rs`). L'agent auto, la sélection d'agent
et l'esquive ont été retirés.
Les images et noms viennent de [valorant-api.com](https://valorant-api.com).
