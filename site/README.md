# Site de Sambler

La page d'accueil : du HTML, du CSS et du JavaScript simples, sans étape de
construction ni requête extérieure. Ouvrez `index.html`, ou servez le dossier :

```sh
python -m http.server 8000 --directory site
```

| Fichier | Rôle |
| --- | --- |
| `index.html`, `style.css` | La page, en français. |
| `en/index.html` | La page anglaise, écrite par `outils/anglais.py` : ne la modifiez pas à la main. |
| `js/page.js` | Les démonstrations, le défilement, les touches qui tombent. |
| `js/grains.js` | La barre de dictée, portée de `app/src/overlay/grains.ts`. |
| `outils/anglais.py` | Traduit `index.html`. S'arrête si une phrase a changé ou reste en français. |
| `outils/captures.py` | Refait les captures de l'application (`img/app-*.webp` et `img/en/`). |
| `outils/partage.py` | Refait les images de partage (`img/partage.png`, `img/partage-en.png`). |
| `vendor/` | Matter.js 0.20 (MIT), chargé seulement en bas de page. |
| `fonts/` | Mona Sans, Hanken Grotesk et Geist Mono (SIL OFL 1.1). |

## À chaque version

1. Dans `index.html`, remplacez l'ancien numéro partout (liens, pied de page)
   et vérifiez la taille annoncée de l'installateur.
2. Relancez `python site/outils/anglais.py`, après toute modification de `index.html`.
3. Relancez `outils/captures.py` si l'interface a changé. Les palettes montrées
   sont listées dans ce script et dans `js/page.js` : gardez les deux listes égales.

## Les deux langues

Un visiteur dont le navigateur ne liste pas le français passe tout seul sur `en/`.
Le lien EN / FR en haut de page change de langue et retient ce choix. Les textes
écrits par `js/page.js` sont donnés côte à côte : `dire("français", "anglais")`.

Les captures anglaises sont dans `img/en/`. Les noms de thèmes, de palettes et de
boutons doivent rester ceux de l'application (`app/src/i18n/`, `presets.ts`).

## Avant la mise en ligne

`og:image` doit être une adresse complète (`https://…/img/partage.png`) pour que
l'aperçu s'affiche sur les réseaux.
