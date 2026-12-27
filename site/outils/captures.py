"""Refait les captures de l'application pour le site (img/app-*.webp, et img/en/ en anglais).

Dans app/ : npx vite --port 1499 --strictPort
Puis      : python site/outils/captures.py [fr|en] [doux-rond|verre-aurore|obsidienne]

Sans argument, tout est refait. Plusieurs thèmes peuvent tourner en même temps.

Deux images par thème, palette et écran : la fenêtre par défaut, et la même en
étroit (`-etroit`) pour les téléphones. Les couleurs des palettes sont lues dans
app/src/themes/palette/presets.ts ; la liste ci-dessous et celle de js/page.js
doivent rester les mêmes.

L'interface est la vraie, avec les données d'exemple du mode développement.
Il faut Playwright, Pillow et Microsoft Edge.
"""
import io
import pathlib
import re
import sys

from PIL import Image
from playwright.sync_api import sync_playwright

RACINE = pathlib.Path(__file__).resolve().parents[2]
IMG = RACINE / "site" / "img"
PRESETS = (RACINE / "app/src/themes/palette/presets.ts").read_text(encoding="utf-8")
ADRESSE = "http://localhost:1499/"
# Thème : son mode d'origine, puis les palettes montrées.
THEMES = {
    "doux-rond": ("light", ["noir-obsidienne", "graphite-menthe", "charbon-rose", "espresso-creme"]),
    "verre-aurore": ("dark", ["noir-braise", "noir-emeraude", "graphite-glacier", "ardoise-lavande"]),
    "obsidienne": ("dark", ["papier-encre", "ardoise-craie", "foret-os", "bordeaux-ivoire"]),
}
# Langue : dossier, réglage de l'aperçu, langue du navigateur, note ouverte dans le Carnet.
LANGUES = {
    "fr": (IMG, "", "fr-FR", "Idées pour la présentation de lundi"),
    "en": (IMG / "en", "&lang=en", "en-US", "Ideas for Monday’s presentation"),
}
ECRANS = {"accueil": "", "carnet": "&view=Carnet", "activite": "&view=Activité"}


def couleurs(palette):
    trouve = re.search(rf'id: "{palette}".*?base: "(#\w+)", accent: "(#\w+)", second: "(#\w+)"', PRESETS)
    return "%2C".join(c.replace("#", "%23") for c in trouve.groups())


choix = sys.argv[1:]
with sync_playwright() as p:
    navigateur = p.chromium.launch(channel="msedge")
    for langue in [l for l in LANGUES if l in choix] or LANGUES:
        dossier, reglage, locale, note = LANGUES[langue]
        dossier.mkdir(exist_ok=True)
        for theme in [t for t in THEMES if t in choix] or THEMES:
            mode, palettes = THEMES[theme]
            for palette in ["origine", *palettes]:
                suite = "" if palette == "origine" else f"&palette={couleurs(palette)}"
                for ecran, vue in ECRANS.items():
                    # La fenêtre par défaut (1040 x 720), un peu plus large pour Activité ; puis la plus étroite permise.
                    large = 1300 if ecran == "activite" else 1040
                    for suffixe, l, h, sortie in [("", large, large * 720 // 1040, (2080, 1440)), ("-etroit", 560, 680, (1120, 1360))]:
                        page = navigateur.new_page(
                            viewport={"width": l, "height": h}, device_scale_factor=sortie[0] / l, color_scheme=mode, locale=locale,
                        )
                        page.goto(f"{ADRESSE}?scenario=home{vue}&panel=0&theme={theme}&scheme={mode}{suite}{reglage}")
                        page.locator(".main h1").first.wait_for()
                        page.wait_for_timeout(1000)
                        if ecran == "carnet" and not suffixe:
                            page.get_by_text(note).first.click()
                            page.wait_for_timeout(400)
                        with Image.open(io.BytesIO(page.screenshot())) as image:
                            image.convert("RGB").resize(sortie).save(
                                dossier / f"app-{theme}-{palette}-{ecran}{suffixe}.webp", quality=82, method=6
                            )
                        page.close()
                print(langue, theme, palette, flush=True)
    navigateur.close()
