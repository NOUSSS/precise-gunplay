# Design de l’app : Precise Gunplay

Ce fichier décrit l’application (`renderer/`). Le site a sa propre direction (`DESIGN.md` à la racine) : ils partagent le nom et le logo, aucun jeton ni composant.

Les valeurs font foi dans `renderer/styles.css`, dont l’en-tête `:root` commente les jetons. Ici : la direction, et les choix que la feuille ne dit pas.

## Direction

**Le tableau de score d’avant-match.** Un fond graphite acier, des noms et des chiffres en DIN condensée, des bandes serrées qu’on compare d’un coup d’œil, et une seule couleur forte qui dit où agir. L’app refuse le tableau de bord SaaS sombre : pas de cartes à contour, pas de police géométrique arrondie, pas de rouge en décor.

L’interface reste neutre ; la couleur vient des images et des couleurs du jeu (agents, gammes de skins, rangs, résultats).

## Couleurs

**La règle du rouge compté.** Le rouge dit « agissez ici », « c’est en cours » ou « perdu ». Un seul bouton rouge par écran ; jamais de rouge pour décorer un titre, un fond de carte ou une icône de rubrique.

**La règle du sens unique.** Chaque couleur de sens garde le même sens partout : vert pour gagner, les alliés et ce qui est prêt ; rouge pour perdre et les adversaires ; or pour vous, le MVP et l’attente ; argent pour le MVP d’équipe seulement. Un état sans enjeu prend une pastille neutre (`raised-3`).

**La règle du toast neutre.** Les toasts ont tous le même fond ; une erreur se reconnaît à son icône rouge.

**La règle de la couleur venue du jeu.** Seul ce qui a une couleur dans le jeu en porte une : un agent (sa première couleur), une gamme de skin, un rang, un résultat. Jamais de teinte ni de dégradé sur un panneau de texte, de réglages ou de statistiques (liste de souhaits, statistiques, groupe, résolution étirée, paramètres), ni d’avatar coloré inventé : une couleur plaquée fait forcé et sale.

**La règle de la teinte unique.** Un dégradé fait varier la clarté et la saturation d’une seule couleur (`oklch(from var(--c1) L C h)`), jamais deux couleurs d’agent mêlées : le mélange donne une couleur sale et un bloc brouillon.

**La règle de la couleur franche.** Jamais de brun, d’olive ou de teinte sombre et désaturée : elle alourdit l’écran au lieu de l’égayer. Si une couleur ne peut pas être franche à cet endroit, l’élément reste neutre.

**La règle du fond qui reste clair.** Un dégradé coloré ne descend jamais au noir : sa clarté reste entre 0,3 et 0,5. Une barre posée sur une couleur court sur une piste claire (`oklch(1 0 0 / 0.16)`), jamais sur `raised-3`, où elle disparaît. Exception : sous le texte à gauche du bloc de l’agent favori, la clarté descend à 0,25.

**La règle des pastilles neutres.** Le porte-monnaie et les pastilles de résumé (historique) gardent le fond `raised` ; seul leur libellé s’éclaircit (`text-2`, graisse 400). Les pastilles colorées ont été essayées et retirées : tape-à-l’œil, sans rien dire de plus.

Les couleurs des groupes en partie (`PARTY_COLORS` dans `renderer/app.js`) sont des couleurs de données, choisies hors du rouge, du vert et de l’or. Les graphiques lisent les leurs dans les jetons (`CHART`), jamais de valeur écrite dans le script. Tous les voiles sombres dérivent de `shade`.

## Typographie

Bahnschrift, la DIN installée avec Windows : aucune police à livrer. `npm run check` refuse une autre police, une taille ou une graisse hors des jetons, les capitales forcées et les lettres espacées.

**La règle de la largeur du jeu.** Toute valeur (score, stat, prix, compteur, niveau) et tout nom du jeu (carte, agent, arme, pack, pseudo) passe en condensée 75 % avec chiffres tabulaires : ajouter son sélecteur aux listes en tête de `renderer/styles.css`. Le texte qui explique reste en largeur normale, sous 640 px de large.

**La règle du texte léger.** Le texte courant est en 300, les libellés en 400, l’emphase en 600, les chiffres et noms du jeu en 700.

**La règle du texte sur couleur.** Le texte secondaire posé sur une couleur du jeu (agent, rang) est en 400 et en `on-art`, jamais en Light 300 ni en `muted`, qui disparaissent sur un fond coloré.

Échelle : 44 px pour ce qu’on lit de loin (agent favori, carte, score et compte à rebours en direct), 34 px pour le titre de page et les chiffres clés, 26 px pour les blocs vedettes et les scores de l’historique, 20 px pour les titres de section et les stats, 16 px pour les prix et les valeurs des lignes serrées, 14 px pour le texte, 13 px pour les boutons, 12 px pour les sous-lignes, 11 px pour les pastilles.

## Mise en page

**La règle des deux pixels.** Les rangées d’une même liste se touchent presque : 2 px (`strip`) entre deux bandes, jamais une carte espacée par rangée. Les cartes d’une grille sont à 12 px, les blocs d’une page à 16 px (`block`).

Toutes les lignes d’un tableau gardent la même grille de colonnes. Quand la fenêtre rétrécit, retirer des colonnes secondaires plutôt que les écraser ; la colonne de droite d’une page passe sous la principale.

## Relief et formes

**La règle du palier.** Un niveau de plus, c’est un palier de clarté de plus (`ground`, `raised`, `raised-2`, `raised-3`), jamais un contour ni une ombre. Le survol monte d’un palier. Le creux (`sunken`) sert aux champs et aux gouttières, les filets (`line`) séparent les lignes à l’intérieur d’un panneau. L’ombre est réservée à ce qui flotte : toasts et infobulle des graphiques.

**La règle de la coupe.** La coupe à 45° du logo marque ce qui compte le plus sur un écran : un bloc vedette (agent favori, carte de rang, en-tête de partie, vue d’ensemble des statistiques, fenêtre de confirmation) ou le bouton principal. Une carte ordinaire, une bande ou un bouton secondaire gardent leurs quatre coins. Sur le bouton, elle est dessinée par un dégradé de fond pour que l’anneau de focus reste entier.

**La règle du trait de donnée.** Un trait coloré au bord d’un bloc encode un groupe de joueurs ou un résultat, jamais un ornement. Il est toujours droit : la bande qui le porte perd l’arrondi de ses deux coins gauches.

## Composants

- **Survol :** un seul effet, un palier de fond, ou le contour de 1 px sur une carte illustrée (teinte de la rareté dans la liste de souhaits).
- **Choix en cours :** une plaque `raised-3` qui glisse dans un groupe de choix, un contour rouge sur une vignette d’agent ou de portée ; jamais les deux à la fois.
- **Menu :** une icône par ligne, voulue par le propriétaire. La page active prend une plaque rouge sombre et une icône rouge.
- **Champs :** le focus passe le filet au rouge, sans anneau ; partout ailleurs, anneau `focus` au clavier.
- **Bandes :** le résultat se lit à la couleur du score ou du texte, pas à un cadre. Le survol pose un voile clair à 4 % par-dessus le fond, pour garder la teinte du résultat. Une image de carte ou une bannière peut passer en fond, fondue vers la gauche.
- **Cartes de boutique et de collection :** la couleur de leur gamme, pleine au centre et plus sombre sur les bords.
- **Pastilles :** une pastille ne reste que si elle porte une information qui change.
- **Zone verrouillée :** grisée, avec un message au clic.

## Mouvement

Une courbe et une durée (`--ease`, `--dur`) pour tout, sauf l’ouverture du détail d’une partie, un peu plus lente (0,2 s) ; les pages apparaissent par un fondu d’opacité seule. Le mouvement réduit de Windows coupe tout.
