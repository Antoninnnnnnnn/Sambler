"""Refait les images de partage (img/partage.png et partage-en.png, 1200 x 630) avec les styles du site.

Servez le dossier : python -m http.server 8000 --directory site
Puis              : python site/outils/partage.py [adresse]
"""
import pathlib
import sys

from playwright.sync_api import sync_playwright

ADRESSE = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:8000/"
IMAGES = pathlib.Path(__file__).resolve().parent.parent / "img"
PAGES = [("", "partage.png", "Parlez.", "C’est écrit."), ("en/", "partage-en.png", "Talk.", "It’s typed.")]
STYLE = """
body > :not(svg, .carte) { display: none !important; }
.carte { position: fixed; inset: 0; z-index: 99; overflow: hidden; background: #000; }
.carte .nav__marque { position: absolute; left: 60px; top: 44px; font-size: 26px; }
.carte .titre { position: absolute; left: 56px; bottom: 62px; font-size: 168px; line-height: .95; letter-spacing: -.055em; white-space: nowrap; }
.carte .touches { position: absolute; right: 74px; top: 62px; font-size: 200px; }
"""
CARTE = """([haut, bas]) => {
  const carte = document.createElement("div");
  carte.className = "carte";
  carte.append(document.querySelector(".nav__marque").cloneNode(true), document.querySelector("#touches").cloneNode(true));
  carte.insertAdjacentHTML("beforeend", `<p class="titre"><span>${haut}</span><span>${bas}</span></p>`);
  document.body.append(carte);
}"""

with sync_playwright() as p:
    navigateur = p.chromium.launch(channel="msedge")
    for chemin, image, haut, bas in PAGES:
        page = navigateur.new_page(viewport={"width": 1200, "height": 630}, reduced_motion="reduce", locale="fr-FR")
        page.goto(ADRESSE + chemin)
        page.add_style_tag(content=STYLE)
        page.evaluate(CARTE, [haut, bas])
        page.evaluate("document.fonts.ready")
        page.wait_for_timeout(500)
        page.screenshot(path=str(IMAGES / image))
    navigateur.close()
