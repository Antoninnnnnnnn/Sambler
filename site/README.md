# Site de Sambler

La page d'accueil : du HTML, du CSS et du JavaScript simples, sans étape de
construction ni requête extérieure. Ouvrez `index.html`, ou servez le dossier :

```sh
python -m http.server 8000 --directory site
```

| Fichier | Rôle |
| --- | --- |
| `index.html`, `style.css` | La page. |
| `js/page.js` | Les démonstrations, le défilement, les touches qui tombent. |
| `js/grains.js` | La barre de dictée, portée de `app/src/overlay/grains.ts`. |
| `outils/captures.py` | Refait les captures de l'application (`img/app-*.webp`). |
| `outils/partage.py` | Refait l'image de partage (`img/partage.png`). |
| `vendor/` | Matter.js 0.20 (MIT), chargé seulement en bas de page. |
| `fonts/` | Mona Sans, Hanken Grotesk et Geist Mono (SIL OFL 1.1). |

## À chaque version

1. Dans `index.html`, remplacez l'ancien numéro partout (liens, pied de page)
   et vérifiez la taille annoncée de l'installateur.
2. Relancez `outils/captures.py` si l'interface a changé. Les palettes montrées
   sont listées dans ce script et dans `js/page.js` : gardez les deux listes égales.

## Avant la mise en ligne

`og:image` doit être une adresse complète (`https://…/img/partage.png`) pour que
l'aperçu s'affiche sur les réseaux.
