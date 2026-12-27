"""Écrit la page anglaise (en/index.html) à partir de la page française.

À relancer après chaque changement de index.html : python site/outils/anglais.py
Le script s'arrête si une phrase à traduire a changé, ou s'il en reste en français.
"""
import pathlib
import re
import sys
from html.parser import HTMLParser

SITE = pathlib.Path(__file__).resolve().parent.parent
URL = "https://antoninnnnnnnn.github.io/Sambler/"

# (français, anglais). L'ordre compte peu : les plus longues passent d'abord.
TEXTES = [
    # en-tête du document
    ('<html lang="fr">', '<html lang="en">'),
    ("<title>Sambler, la dictée vocale pour Windows, macOS et Linux</title>", "<title>Sambler, voice dictation for Windows, macOS and Linux</title>"),
    ("Maintenez deux touches, parlez, relâchez : votre texte arrive là où vous étiez en train d’écrire. Gratuit et open source, pour Windows 10/11, macOS et Linux.",
     "Hold two keys, talk, let go: your text lands right where you were typing. Free and open source, for Windows 10/11, macOS and Linux."),
    ('content="Parlez. C’est écrit."', 'content="Talk. It’s typed."'),
    ("Sambler, la dictée vocale gratuite et open source pour Windows 10/11, macOS et Linux.", "Sambler, free and open source voice dictation for Windows 10/11, macOS and Linux."),
    ("img/partage.png", "img/partage-en.png"),
    ('content="fr_FR"', 'content="en_US"'),
    (f'<meta property="og:url" content="{URL}">', f'<meta property="og:url" content="{URL}en/">'),
    (f'<link rel="canonical" href="{URL}">', f'<link rel="canonical" href="{URL}en/">'),
    # navigation
    ("Aller au contenu", "Skip to content"),
    ("Sambler, haut de page", "Sambler, back to top"),
    ('aria-label="Principale"', 'aria-label="Main"'),
    ('<a href="#partout">Partout</a>', '<a href="#partout">Anywhere</a>'),
    ('<a href="#app">L’application</a>', '<a href="#app">The app</a>'),
    ('<a href="#prive">Confidentialité</a>', '<a href="#prive">Privacy</a>'),
    ('href="en/" hreflang="en" lang="en" data-langue="en" aria-label="English version">EN</a>',
     'href="../" hreflang="fr" lang="fr" data-langue="fr" aria-label="Version française">FR</a>'),
    ('href="en/" hreflang="en" lang="en" data-langue="en">English</a>', 'href="../" hreflang="fr" lang="fr" data-langue="fr">Français</a>'),
    ('-setup.exe">Télécharger</a>', '-setup.exe">Download</a>'),
    # ouverture
    ("Parlez.</span>", "Talk.</span>"),
    ('<span id="fente">C’est écrit.</span>', '<span id="fente">It’s typed.</span>'),
    ("Sambler est une dictée vocale pour Windows, macOS et Linux. Maintenez deux touches, parlez, relâchez&nbsp;: le texte arrive là où vous étiez en train d’écrire.",
     "Sambler is voice dictation for Windows, macOS and Linux. Hold two keys, talk, let go: the text lands right where you were typing."),
    ("Télécharger pour Windows", "Download for Windows"),
    ("Voir le code", "View the code"),
    ("Gratuit, sans compte, open source. Disponible sur Windows&nbsp;10/11, macOS&nbsp;13+ (Apple&nbsp;Silicon et Intel) et Linux (X11 et Wayland). Il faut Internet&nbsp;: c’est Google qui reconnaît la voix.",
     "Free, no account, open source. Available on Windows&nbsp;10/11, macOS&nbsp;13+ (Apple&nbsp;Silicon and Intel) and Linux (X11 and Wayland). Needs an internet connection, because Google does the speech recognition."),
    ("Maintenir Ctrl et Windows pour essayer", "Hold Ctrl and Windows to try it"),
    ("Maintenez Ctrl et Windows, puis relâchez.<br>C’est une démo&nbsp;: votre micro reste éteint.",
     "Hold Ctrl and Windows, then let go.<br>This is a demo: your microphone stays off."),
    # partout
    ("<span>Partout où il y a</span> <span>un curseur<i", "<span>Anywhere there’s</span> <span>a cursor<i"),
    ("Une petite barre apparaît en bas de l’écran quand vous parlez. Elle ne prend jamais la place de votre fenêtre&nbsp;: vous parlez, le champ se remplit d’un coup.",
     "A small bar shows up at the bottom of the screen while you talk. It never gets in the way of your window: you talk, and the field fills in all at once."),
    ("Nouveau message", "New message"),
    ("<span>À</span>Claire Morel", "<span>To</span>Claire Morgan"),
    ("<span>Objet</span>Jeudi", "<span>Subject</span>Thursday"),
    ("Votre message", "Your message"),
    ("Bonjour Claire, je ne pourrai pas venir jeudi à 14&nbsp;h. Pouvons-nous décaler à vendredi matin&#8239;?",
     "Hi Claire, I won’t be able to make Thursday at 2&nbsp;pm. Could we move it to Friday morning?"),
    ("<strong>Dans un mail.</strong> Le texte est collé d’un bloc, puis votre presse-papiers est remis comme il était.",
     "<strong>In an email.</strong> The text is pasted in one go, then your clipboard is put back the way it was."),
    ("Tu rentres vers quelle heure&#8239;?", "What time are you getting home?"),
    ("Il n’y a plus de pain, au fait", "We’re out of bread, by the way"),
    ("Écrire un message", "Write a message"),
    ("Je pars dans dix minutes, je prends du pain en passant.", "Leaving in ten minutes, I’ll grab some bread on the way."),
    ("<strong>Dans une discussion.</strong> Sambler écrit le message. L’envoyer reste votre affaire.",
     "<strong>In a chat.</strong> Sambler writes the message. Sending it is up to you."),
    ("Par quoi on commence&#8239;?", "Where should we start?"),
    ("Posez une question", "Ask a question"),
    ("Explique-&#8288;moi la photosynthèse comme si j’avais dix ans, puis pose-&#8288;moi trois questions pour vérifier que j’ai compris.",
     "Explain photosynthesis to me like I’m ten, then ask me three questions to check that I got it."),
    ("<strong>Avec une IA.</strong> Une bonne demande est souvent longue. Pénible à taper, facile à dire.",
     "<strong>With an AI.</strong> A good prompt is often a long one. Tedious to type, easy to say."),
    ("Mot de passe</span>", "Password</span>"),
    ('aria-label="masqué"', 'aria-label="hidden"'),
    ("<strong>Dans un mot de passe.</strong> Là, non. Sambler repère le champ et refuse la dictée.",
     "<strong>In a password field.</strong> Not there. Sambler spots the field and refuses to dictate."),
    ("Vérifié dans Word, le Bloc-notes, Chrome, Edge et Brave.", "Tested in Word, Notepad, Chrome, Edge and Brave."),
    # l'application
    ("Voilà toute l’interface.", "That’s the whole interface."),
    ("La barre de dictée de Sambler, à sa taille réelle", "Sambler’s dictation bar, at its real size"),
    ("Bon, presque.", "Well, almost."),
    ('src="img/app-', 'src="img/en/app-'),
    ("La fenêtre de Sambler, écran Accueil, thème Doux et rond", "The Sambler window, Home screen, Soft &amp; round theme"),
    ("Écran affiché", "Screen shown"),
    (">Accueil</button>", ">Home</button>"),
    (">Carnet</button>", ">Notebook</button>"),
    (">Activité</button>", ">Activity</button>"),
    ("Vos derniers textes vous attendent ici, au cas où un champ n’en aurait pas voulu.", "Your latest texts wait for you here, in case a field wouldn’t take one."),
    ("<strong>Trois thèmes, et vos couleurs.</strong> Prenez une palette toute prête, ou choisissez trois couleurs sur la roue. Sambler accorde le reste et garde le texte lisible.",
     "<strong>Three themes, and your own colors.</strong> Take a ready-made palette, or pick three colors on the wheel. Sambler matches the rest and keeps the text readable."),
    ("Thème affiché", "Theme shown"),
    (">Doux et rond</button>", ">Soft &amp; round</button>"),
    (">Verre et aurore</button>", ">Aurora glass</button>"),
    (">Obsidienne</button>", ">Obsidian</button>"),
    ("Couleurs affichées", "Colors shown"),
    # parole : ce rendu est celui du vrai moteur (app/src-tauri/src/text), dans les deux langues
    ("Dites-le comme ça vient", "Say it as it comes"),
    ("<span>Vous dites</span><span>Sambler écrit</span>", "<span>You say</span><span>Sambler writes</span>"),
    ("Vous dites&nbsp;:</span> le client a dit <b>ouvrez les guillemets</b> c’est parfait <b>fermez les guillemets</b> <b>point à la ligne</b> on livre vendredi <b>nouveau paragraphe</b> merci à tous",
     "You say:</span> the client said <b>open quote</b> it’s perfect <b>close quote</b> <b>period new line</b> we ship on friday <b>new paragraph</b> thanks everyone"),
    ("Sambler écrit&nbsp;:</span> Le client a dit <b>«</b>&#8239;c’est parfait&#8239;<b>».</b><br>On livre vendredi<b>.</b><br><br>Merci à tous<b>.</b>",
     'Sambler writes:</span> The client said <b>"</b>it’s perfect<b>".</b><br>We ship on Friday<b>.</b><br><br>Thanks<b>,</b> everyone<b>.</b>'),
    ("Exemples de dictées et du texte obtenu", "Examples of dictations and the resulting text"),
    ('<th scope="col">Vous dites</th><th scope="col">Sambler écrit</th><th scope="col">Grâce à</th>', '<th scope="col">You say</th><th scope="col">Sambler writes</th><th scope="col">Thanks to</th>'),
    ("<td>insère ma signature</td><td>Bien à vous,<br>Marie Durand</td><td>vos raccourcis vocaux</td>", "<td>my signature</td><td>Best regards,<br>Mary Ward</td><td>your voice shortcuts</td>"),
    ("<td>réunion projet mélusine</td><td>Réunion projet Mélusine.</td><td>votre dictionnaire</td>", "<td>project melusine kick-off</td><td>Project Mélusine kick-off.</td><td>your dictionary</td>"),
    ("<td>on cale un call demain let me know</td><td>On cale un call demain, let me know.</td><td>deux langues dans la même phrase</td>",
     "<td>see you tomorrow merci pour tout</td><td>See you tomorrow, merci pour tout.</td><td>English and French in one go</td>"),
    # confidentialité
    ("<span>Aucun son ne part tant</span> <span>que vous n’appuyez pas</span>", "<span>No sound is sent</span> <span>until you press</span>"),
    ("Envoi à Google", "Sent to Google"),
    ("Votre texte</span>", "Your text</span>"),
    ("Audio gardé par Sambler", "Audio kept by Sambler"),
    ("<b>jamais</b>", "<b>never</b>"),
    ("vous appuyez</span>", "you press</span>"),
    ("vous relâchez</span>", "you let go</span>"),
    ("0,45&nbsp;s plus tard", "0.45&nbsp;s later"),
    ("Une dictée de deux secondes, à l’échelle et en temps réel. 0,45&nbsp;s est la médiane mesurée sur notre PC de test avec la version 0.9, entre la fin de la dictée et le texte visible.",
     "A two-second dictation, to scale and in real time. 0.45&nbsp;s is the median measured on our test PC with version 0.9, from the end of the dictation to the text on screen."),
    (">Rejouer</button>", ">Replay</button>"),
    ("<strong>La reconnaissance</strong> Google reçoit le son pendant que vous parlez, et renvoie le texte. Ce qu’il en fait dépend de ses conditions, pas de Sambler.",
     "<strong>Speech recognition</strong> Google receives the sound while you talk, and sends back the text. What it does with it is up to its terms, not Sambler."),
    ("<strong>Vos derniers textes</strong> Cinq au plus, dix minutes, en mémoire seulement. Quand votre session se verrouille, ils sont effacés.",
     "<strong>Your latest texts</strong> Five at most, for ten minutes, in memory only. When your session locks, they’re erased."),
    ("<strong>L’historique</strong> Désactivé au départ. Si vous l’activez, il est chiffré pour votre compte (Windows, Trousseau macOS ou trousseau Linux).",
     "<strong>History</strong> Off to begin with. If you turn it on, it’s encrypted for your account (Windows, macOS Keychain or Linux keyring)."),
    ("<strong>Le presse-papiers</strong> Remis comme il était. Vos dictées sont marquées pour rester hors de l’historique du presse-papiers.",
     "<strong>The clipboard</strong> Put back the way it was. Your dictations are marked to stay out of clipboard history."),
    # questions
    ("Avant d’installer", "Before you install"),
    ("<details open><summary>Windows ou macOS affiche un avertissement. C’est normal&#8239;?</summary><p>Oui. Les fichiers ne sont pas encore signés avec un certificat payant. Sur Windows, choisissez «&#8239;Informations complémentaires&#8239;», puis «&#8239;Exécuter quand même&#8239;». Sur macOS, ouvrez Réglages Système › Confidentialité et sécurité › «&#8239;Ouvrir quand même&#8239;» (ou exécutez <code>xattr -cr /Applications/Sambler.app</code>). Pour vérifier votre fichier, comparez-le à",
     "<details open><summary>Windows or macOS shows a warning. Is that normal?</summary><p>Yes. The builds aren’t signed with a paid certificate yet. On Windows, choose “More info”, then “Run anyway”. On macOS, open System Settings › Privacy &amp; Security › “Open Anyway” (or run <code>xattr -cr /Applications/Sambler.app</code>). To check your file, compare it with"),
    (", fourni avec <a href=", ", which comes with <a href="),
    (">chaque version</a>", ">every release</a>"),
    ("Qu’est-ce qui part chez Google&#8239;?", "What gets sent to Google?"),
    ("Le son de votre voix pendant une dictée, les fichiers audio que vous transcrivez, la langue choisie, les mots de votre dictionnaire et vos consignes de style, si vous en écrivez. Entre deux dictées, la connexion avec Google reste ouverte, sans son ni texte. Vos documents, votre presse-papiers et le nom de vos fenêtres restent sur votre PC. Ce qui a été envoyé suit les conditions de Google, et Sambler ne peut pas l’effacer.",
     "The sound of your voice during a dictation, the audio files you transcribe, the language you chose, the words in your dictionary and your style instructions, if you write any. Between dictations, the connection to Google stays open, with no sound or text. Your documents, your clipboard and your window titles stay on your PC. Whatever was sent falls under Google’s terms, and Sambler can’t erase it."),
    ("Pourquoi le micro reste-t-il allumé après une dictée&#8239;?", "Why does the microphone stay on after a dictation?"),
    ("Il reste prêt vingt secondes, pour que la dictée suivante démarre tout de suite. Ce qu’il capte alors n’est ni gardé ni envoyé. Vous pouvez désactiver cette attente dans les réglages.",
     "It stays ready for twenty seconds, so the next dictation starts right away. Whatever it picks up then is neither kept nor sent. You can turn this off in the settings."),
    ("C’est vraiment gratuit&#8239;?", "Is it really free?"),
    ("Oui, et sans compte à créer. L’accès au service de Google est déjà dans l’application.", "Yes, and there’s no account to create. Access to Google’s service is already built into the app."),
    ("Et si Google coupe cet accès&#8239;?", "What if Google cuts off that access?"),
    ("La dictée s’arrête pour tout le monde. Sambler dépend de ce service, et rien ne garantit qu’il restera ouvert. Vous pourriez alors saisir un autre accès dans les réglages, sans réinstaller.",
     "Dictation stops for everyone. Sambler relies on that service, and nothing guarantees it will stay open. You could then enter another access key in the settings, without reinstalling."),
    ("Je peux dicter dans une autre langue&#8239;?", "Which languages can I dictate in?"),
    ("Oui. Sambler en propose une quarantaine, dont l’anglais, l’espagnol, l’allemand et l’arabe, et un mode automatique pour mêler le français et l’anglais. L’interface existe en français et en anglais, et les commandes comme «&#8239;à la ligne&#8239;» marchent dans ces deux langues.",
     "About forty, including English, Spanish, German and Arabic, plus an automatic mode that mixes French and English. The app itself is in English or French, and spoken commands like “new line” work in both."),
    ("Et sur macOS ou Linux&#8239;?", "What about macOS or Linux?"),
    ("<strong>macOS&nbsp;13+ est disponible</strong> en binaire Universel (Apple&nbsp;Silicon et Intel, raccourci <code>Ctrl+Cmd</code>)&nbsp;:",
     "<strong>macOS&nbsp;13+ is available</strong> as a Universal binary (Apple&nbsp;Silicon and Intel, <code>Ctrl+Cmd</code> shortcut):"),
    (">.dmg Universel</a> ou <a", ">Universal .dmg</a> or <a"),
    ("<strong>Linux est disponible</strong> (X11 complet dès l’installation&nbsp;; Wayland prêt à l’emploi en copie automatique, ou collage automatique optionnel avec <code>sudo sambler-setup-wayland enable</code>)&nbsp;:",
     "<strong>Linux is available</strong> (full X11 out of the box; Wayland ready to use with automatic copy, or optional auto-paste via <code>sudo sambler-setup-wayland enable</code>):"),
    (".rpm (Fedora/openSUSE)</a> ou <a", ".rpm (Fedora/openSUSE)</a> or <a"),
    ("Je peux l’essayer sans l’installer&#8239;?", "Can I try it without installing it?"),
    ("Oui, avec la <a", "Yes, with the <a"),
    (">version portable</a> sous Windows (ou l’<a", ">portable version</a> on Windows (or the <a"),
    (">AppImage</a> sous Linux). Extrayez le dossier et ouvrez <code>Sambler.exe</code>&nbsp;: les réglages restent à côté, dans <code>Data</code>.",
     ">AppImage</a> on Linux). Extract the folder and open <code>Sambler.exe</code>: the settings stay next to it, in <code>Data</code>."),
    ("Dans Brave, le texte n’arrive pas toujours.", "In Brave, the text doesn’t always arrive."),
    ("Juste après être passé sur Brave, ses champs peuvent tarder à être visibles pour Sambler. Votre texte n’est pas perdu, il vous attend dans Récents. Lancer Brave avec",
     "Right after you switch to Brave, its fields can take a moment to become visible to Sambler. Your text isn’t lost, it waits for you under Recents on the home screen. Starting Brave with"),
    ("</code> règle le problème.", "</code> fixes it."),
    # code
    ("Le code est public.", "The code is public."),
    ("Vous pouvez le lire, le modifier, ou reprendre seulement le moteur de dictée dans votre projet. Tout est sous licence MIT.",
     "You can read it, change it, or take just the dictation engine for your own project. Everything is under the MIT license."),
    ("<span>L’application Windows, macOS et Linux</span>", "<span>The Windows, macOS and Linux app</span>"),
    ("<span>Le moteur de dictée</span>", "<span>The dictation engine</span>"),
    ("<span>La documentation</span>", "<span>The documentation</span>"),
    ("Sambler est né de <a", "Sambler grew out of <a"),
    ("</a>, un clavier Android indépendant. Merci pour ce travail.", "</a>, an independent Android keyboard. Thank you for that work."),
    # fin
    ("<span>Lâchez</span> <span>le clavier.</span>", "<span>Drop</span> <span>the keyboard.</span>"),
    (">Version portable</a>", ">Portable version</a>"),
    (", licence MIT</p>", ", MIT license</p>"),
    ("Sans lien avec Google ni PixelBoard.", "Not affiliated with Google or PixelBoard."),
    ('aria-label="Pied de page"', 'aria-label="Footer"'),
    ("/releases\">Versions</a>", "/releases\">Releases</a>"),
    (">Licence</a>", ">License</a>"),
]
# Ce qui se lit pareil dans les deux langues.
COMMUNS = {"Sambler", "Ctrl", "Ctrl + Windows", "Ctrl+Cmd", "Questions", "Code", "GitHub", "SHA256SUMS.txt", "Sambler.exe", "Data", "PixelBoard", ".", "••••••••••",
           "--force-renderer-accessibility", "app/", "crates/", "docs/",
           "macOS (.dmg)", ".app.tar.gz", "xattr -cr /Applications/Sambler.app",
           "Linux (.deb, .rpm, AppImage)", ".deb (Ubuntu/Debian)", ".rpm (Fedora/openSUSE)", ".AppImage", "AppImage", "sudo sambler-setup-wayland enable", ","}


class Lecteur(HTMLParser):
    """Relève tout ce qu'un visiteur peut lire ou entendre."""

    def __init__(self):
        super().__init__()
        self.lus, self.muet = [], 0

    def handle_starttag(self, balise, attributs):
        self.muet += balise in ("script", "style")
        self.lus += [v.strip() for n, v in attributs if v and n in ("aria-label", "alt", "title", "data-vide")]

    def handle_endtag(self, balise):
        self.muet -= balise in ("script", "style")

    def handle_data(self, texte):
        if not self.muet and texte.strip():
            self.lus.append(texte.strip())


def lire(page):
    lecteur = Lecteur()
    lecteur.feed(page)
    return lecteur.lus


francais = (SITE / "index.html").read_text(encoding="utf-8")
page = re.sub(r"<!-- redirection -->.*?<!-- /redirection -->\n", "", francais, flags=re.S)
for avant, apres in sorted(TEXTES, key=lambda t: -len(t[0])):
    if avant not in page:
        sys.exit(f"Phrase introuvable dans index.html, à mettre à jour ici : {avant[:90]}")
    page = page.replace(avant, apres)
page = re.sub(r'(href|src)="(style\.css|js/|img/|fonts/)', r'\1="../\2', page)

oublis = sorted((set(lire(francais)) & set(lire(page))) - COMMUNS)
if oublis:
    sys.exit("Encore en français : " + " | ".join(oublis))
(SITE / "en").mkdir(exist_ok=True)
(SITE / "en" / "index.html").write_text(page, encoding="utf-8", newline="\n")
print("en/index.html écrit")
