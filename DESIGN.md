# Design du site : Precise Gunplay

Ce fichier décrit le site public (`site/`) seulement. L’app a sa propre direction (`renderer/DESIGN.md`) : ils partagent le nom, le logo et un fond sombre à rouge vif, aucun jeton ni composant.

Les valeurs font foi en tête de `site/styles.css` ; le reste de la feuille n’utilise que ces jetons, hors des couleurs reprises de Windows et des dessins. Ici : la direction, et les choix que le code ne dit pas.

## Direction

**La vraie vidéo de l’app d’abord, puis la première soirée avec elle, racontée le long d’une ligne.**

- Le premier écran est la vidéo de l’app en plein cadre. Au défilement, elle recule jusqu’à son cadre entier, entre la barre du haut et ses contrôles, pendant que le titre s’efface.
- Les cinq chapitres de la vidéo sont calés sur `.github/media/video/scenario.js`.
- Le parcours raconte cinq étapes, de l’installation à la fin de la première partie, le long d’une ligne qui se remplit en rouge. Chaque étape a son illustration, faite de vraies fenêtres qu’un curseur manipule : Chrome qui télécharge l’installeur, SmartScreen, le Riot Client que l’app détecte, la résolution étirée, l’historique puis les statistiques.
- Le fond porte une grille de repères très discrète, comme un relevé tactique.
- Le pied de page suit directement le parcours : rien d’autre, tout reste sur fond sombre, sans aplat de couleur.
- La vidéo porte la mention « Vraie interface, données fictives ». Les illustrations n’ont pas de légende.

## Couleurs

Le rouge sert à l’action : boutons de téléchargement, fin du titre, ligne du parcours, progression du chapitre. Pas d’autre couleur vive dans les jetons du site.

Les illustrations reproduisent de vraies fenêtres avec leurs propres couleurs et polices : SmartScreen (bleus de Windows, Segoe UI), Chrome en thème sombre, le Riot Client, et l’app avec les jetons de `renderer/styles.css` recopiés sous `.pg`, préfixés `--p-`.

## Typographie

- **Archivo**, police variable servie par le site, partout. Les titres sont plus larges et plus gras que le texte.
- Libellés, boutons et liens restent en casse de phrase, sans capitales ni lettres espacées. Pas de sous-titre ni de phrase d’accroche sous un titre.

## Forme et profondeur

- Boutons de téléchargement : rectangles à angles vifs, rouge plein, sans ombre.
- Contrôles de la vidéo : une pilule, des boutons ronds, lecture en blanc plein.
- Illustrations : des fenêtres de Windows 11 à l’ombre profonde, superposées en décalé, sous un curseur de Windows. Seule SmartScreen n’a pas de barre de titre.

## Mouvement

- Courbes : `--ease-out` pour ce qui entre, `--ease-in-out` pour ce qui bouge à l’écran. 140 ms pour un appui, 160 à 220 ms pour un survol ou un changement d’état, 700 à 900 ms pour une apparition, 70 ms entre deux éléments d’une cascade.
- On n’anime que `transform` et `opacity`. Les survols sont limités à `(hover: hover) and (pointer: fine)`.
- Le curseur clique, puis la fenêtre répond au relâchement. Dans l’illustration de la résolution étirée, l’app passe par ses vrais états.
- Une illustration se joue quand elle est visible, et celles qui bouclent s’arrêtent hors de l’écran, comme la vidéo.
- Avec `prefers-reduced-motion` ou sans JavaScript, tout reste visible et les illustrations montrent leur état final ; avec le mouvement réduit, SmartScreen s’ouvre sur ses détails et la vidéo ne démarre pas seule.

## Mise en page

- Le même écart vertical (`--section-y`) sépare les sections.
- Sous 900 px, l’illustration d’une étape passe sous son texte. Les illustrations suivent la largeur de leur colonne (requêtes de conteneur) et perdent ce qui ne tient plus : touches du clavier, barre latérale de l’app.

## Téléchargement

- Un seul bouton Télécharger à l’écran : celui de la barre ne se montre que lorsqu’aucun autre bouton marqué `data-cta` n’est visible.
- Au clic, le bouton confirme (« Téléchargement lancé ») sans changer de largeur ; les lecteurs d’écran l’entendent par une zone `role="status"`.
- Les liens, noms, tailles et version viennent de l’API GitHub ; les valeurs écrites dans le HTML ne servent que si elle ne répond pas.

## Images

- Les images du jeu viennent de valorant-api.com, converties en WebP et servies par le site ; la CSP n’en accepte pas d’ailleurs. Le pied de page mentionne la source.
- Chaque image de `site/img/` a sa fiche `.json`, qui dit d’où elle vient.
