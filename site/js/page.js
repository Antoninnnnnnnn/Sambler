// Page d'accueil de Sambler. Aucune requête extérieure, aucun micro : les
// dictées de la page sont des démonstrations écrites à l'avance.
(() => {
  "use strict";
  const $ = (s, r = document) => r.querySelector(s);
  const $$ = (s, r = document) => [...r.querySelectorAll(s)];
  const racine = document.documentElement;
  const calme = matchMedia("(prefers-reduced-motion: reduce)").matches;
  const borne = (v, a = 0, b = 1) => Math.min(b, Math.max(a, v));
  const attendre = (ms) => new Promise((r) => setTimeout(r, ms));
  const doux = (u) => (u < 0.5 ? 4 * u * u * u : 1 - (-2 * u + 2) ** 3 / 2);
  const mots = (texte) => texte.split(/ /).filter(Boolean);
  /** Médiane mesurée entre la fin de la dictée et le texte visible. */
  const DELAI = 450;

  const petit = matchMedia("(max-width: 860px)").matches;
  const grains = creerGrains($("#pilule"), petit ? 1.25 : 1.6, calme);
  const barre = {
    etat(nom, texte) { racine.toggleAttribute("data-barre", nom !== "cachee"); grains.etat(nom, texte); },
    voix(n) { grains.voix(n); },
  };
  const soustitre = $("#soustitre");
  const annonce = $("#annonce");

  // ---------------------------------------------------------------- dictée
  // Une seule prise à la fois, comme dans l'application.
  const dictee = {
    prise: null,
    cachette: 0,

    commencer({ texte = "", rythme = 300, premier = 260, fini, annulee }) {
      this.annuler();
      clearTimeout(this.cachette);
      const p = { mots: mots(texte), dits: 0, fini, annulee, rythme, debut: performance.now(), trame: 0, horloge: 0 };
      this.prise = p;
      barre.etat("ecoute");
      racine.dataset.voix = "";
      const suivant = () => {
        if (this.prise !== p || p.dits >= p.mots.length) return;
        p.dits += 1;
        soustitre.textContent = p.mots.slice(Math.max(0, p.dits - 1 - ((p.dits - 1) % 6)), p.dits).join(" ");
        soustitre.dataset.la = "";
        p.horloge = setTimeout(suivant, rythme * (0.7 + Math.min(1, p.mots[p.dits - 1].length / 9) * 0.7));
      };
      if (p.mots.length) p.horloge = setTimeout(suivant, premier);
      const parler = () => {
        if (this.prise !== p) return;
        const t = (performance.now() - p.debut) / 1000;
        const enPause = p.mots.length > 0 && p.dits >= p.mots.length && t > 0.5;
        const n = enPause ? 0.05 : borne(Math.abs(Math.sin(t * 8.4)) ** 0.7 * (0.62 + 0.38 * Math.sin(t * 2.3 + 1)) + 0.08);
        barre.voix(n);
        p.trame = requestAnimationFrame(parler);
      };
      parler();
      return p;
    },

    /** Fin de la prise : le texte arrive DELAI ms plus tard. */
    async lacher(p) {
      if (!p || this.prise !== p) return;
      this.arreter(p);
      barre.etat("traitement");
      await attendre(DELAI);
      if (this.prise) return;
      if (p.mots.length && p.dits === 0) { barre.etat("neutre", "Aucun texte"); p.annulee?.(); }
      else { barre.etat("insere"); p.fini?.(p.mots.slice(0, p.dits).join(" ")); }
      this.ranger(1300);
    },

    annuler() {
      const p = this.prise;
      if (!p) return;
      this.arreter(p);
      barre.etat("neutre", "Annulé");
      p.annulee?.();
      this.ranger(900);
    },

    /** La démonstration n'est plus à l'écran : la barre s'en va, sans message. */
    couper(p) {
      if (!p || this.prise !== p) return;
      this.arreter(p);
      barre.etat("cachee");
    },

    refuser() {
      this.annuler();
      clearTimeout(this.cachette);
      barre.etat("refus", "Champ protégé");
      this.ranger(2200);
    },

    arreter(p) {
      this.prise = null;
      clearTimeout(p.horloge);
      cancelAnimationFrame(p.trame);
      delete soustitre.dataset.la;
      delete racine.dataset.voix;
    },

    ranger(ms) {
      clearTimeout(this.cachette);
      this.cachette = setTimeout(() => { if (!this.prise) barre.etat("cachee"); }, ms);
    },
  };
  addEventListener("keydown", (e) => { if (e.key === "Escape") dictee.annuler(); });

  const poser = (el, texte) => {
    el.textContent = texte;
    delete el.dataset.pose; void el.offsetWidth; el.dataset.pose = "";
  };

  // ---------------------------------------------------------------- hero
  {
    const fente = $("#fente"), touches = $("#touches"), aide = $("#essai-aide");
    const phrases = ["On dit jeudi\u202f?", "Rappelle-moi.", "Merci Claire\u202f!", "Pas ce soir.", "Let’s go.", "Bien reçu.", "C’est écrit."];
    let suivante = 0, prise = null, avant = fente.textContent, essaye = false;

    const ajuster = () => {
      fente.style.fontSize = "";
      const l2 = fente.parentElement, dispo = l2.clientWidth - parseFloat(getComputedStyle(l2).paddingLeft) - 12;
      const large = fente.offsetWidth;
      if (large > dispo) fente.style.fontSize = `${(dispo / large).toFixed(3)}em`;
    };
    const ecrire = (texte) => { poser(fente, texte); ajuster(); avant = texte; };
    addEventListener("resize", ajuster);
    document.fonts?.ready.then(ajuster);

    const appuyer = (texte, rythme, premier) => {
      touches.dataset.bas = "";
      avant = fente.textContent || avant;
      fente.textContent = "";
      prise = dictee.commencer({
        texte, rythme, premier,
        fini: (dit) => { ecrire(dit); if (essaye) annonce.textContent = `Texte inséré : ${dit}`; },
        annulee: () => { delete touches.dataset.bas; ecrire(avant); },
      });
      return prise;
    };
    const relacher = () => {
      if (!prise) return;
      const p = prise; prise = null;
      delete touches.dataset.bas;
      if (p.dits === 0 && essaye) aide.firstChild.textContent = "Gardez les touches enfoncées un instant.";
      dictee.lacher(p);
    };
    const essayer = () => {
      if (prise && essaye) return;
      essaye = true;
      appuyer(phrases[suivante % phrases.length], 340);
      suivante += 1;
    };

    touches.addEventListener("pointerdown", (e) => { if (e.button) return; touches.setPointerCapture(e.pointerId); essayer(); });
    for (const fin of ["pointerup", "pointercancel", "lostpointercapture"]) touches.addEventListener(fin, relacher);
    touches.addEventListener("contextmenu", (e) => e.preventDefault());
    touches.addEventListener("keydown", (e) => { if ((e.key === " " || e.key === "Enter") && !e.repeat) { e.preventDefault(); essayer(); } });
    touches.addEventListener("keyup", (e) => { if (e.key === " " || e.key === "Enter") { e.preventDefault(); relacher(); } });
    // Le vrai raccourci de Sambler, Ctrl + Windows, marche aussi sur la page.
    const duRaccourci = (e) => e.key === "Control" || e.key === "Meta";
    addEventListener("keydown", (e) => { if (duRaccourci(e) && e.ctrlKey && e.metaKey && !e.repeat) essayer(); });
    addEventListener("keyup", (e) => { if (duRaccourci(e)) relacher(); });
    addEventListener("blur", relacher);

    // À l'ouverture, la page se dicte son propre titre, en une seconde environ.
    if (!calme && scrollY < 80) {
      fente.textContent = "";
      (async () => {
        await Promise.race([document.fonts?.ready, attendre(300)]);
        await attendre(60);
        if (essaye) return;
        if (scrollY > innerHeight * 0.5) { ecrire("C’est écrit."); return; }
        const p = appuyer("C’est écrit.", 130, 110);
        await attendre(400);
        if (prise === p) relacher();
      })();
    }

    // Sur petit écran, la barre se loge sous les touches tant qu'on les voit.
    if (petit) {
      const place = $("#essai-place");
      defiler((y) => {
        const lieu = y < innerHeight * 0.7 ? place : document.body;
        if (soustitre.parentElement !== lieu) lieu.append(soustitre, $("#pilule"));
      });
    }

    if (!calme && !petit) {
      const caps =$$(".touche", touches);
      defiler((y) => {
        if (y > innerHeight * 1.2) return;
        caps.forEach((c, i) => { c.style.transform = `translateY(${(y * [0.05, -0.2][i]).toFixed(1)}px) rotate(${(y * [-0.012, 0.03][i]).toFixed(2)}deg)`; });
      });
    }
  }

  // ---------------------------------------------------------------- défilement
  function defiler(f) { (defiler.liste ||= []).push(f); f(scrollY); }
  {
    const nav = $("#nav");
    let prevu = false;
    const passer = () => { prevu = false; nav.toggleAttribute("data-pose", scrollY > 40); (defiler.liste || []).forEach((f) => f(scrollY)); };
    const demander = () => { if (!prevu) { prevu = true; requestAnimationFrame(passer); } };
    addEventListener("scroll", demander, { passive: true });
    addEventListener("resize", demander);
    demander();
  }

  // ---------------------------------------------------------------- partout
  // Un exemple à la fois, celui qu'on regarde : dès qu'il s'en va, son texte se
  // pose et le suivant commence.
  if (!calme) {
    let enCours = null;
    const bouts = $$("[data-bout]").map((el) => {
      const texte = $("[data-texte]", el);
      const bout = { el, texte, contenu: texte?.textContent, fait: false, coupe: false, part: 0 };
      if (texte) {
        const champ = texte.closest(".champ");
        champ.style.minHeight = `${champ.offsetHeight}px`;
        texte.textContent = "";
      }
      return bout;
    });
    const jouer = async (b) => {
      b.fait = true; enCours = b;
      b.el.dataset.actif = "";
      const pause = async (ms) => { const fin = performance.now() + ms; while (!b.coupe && performance.now() < fin) await attendre(40); };
      await pause(180);
      if (!b.texte) {
        b.el.dataset.refuse = "";
        if (!b.coupe) dictee.refuser();
        await pause(1700);
      } else if (!b.coupe) {
        const poserTexte = () => poser(b.texte, b.contenu);
        const p = b.prise = dictee.commencer({ texte: b.contenu, rythme: 105, premier: 180, fini: poserTexte, annulee: poserTexte });
        while (!b.coupe && dictee.prise === p && p.dits < p.mots.length) await attendre(40);
        await pause(180);
        if (!b.coupe) await dictee.lacher(p);
        await pause(350);
      }
      if (b.coupe) {
        if (b.texte) dictee.couper(b.prise); else dictee.ranger(0);
        if (b.texte &&!b.texte.textContent) b.texte.textContent = b.contenu;
      }
      delete b.el.dataset.actif;
      enCours = null;
      choisir();
    };
    const choisir = () => {
      const suivant = bouts.find((b) => !b.fait && b.part >= 0.35);
      if (enCours) { if (enCours.part < 0.2 || (suivant && enCours.part < 0.6 && bouts.indexOf(suivant) > bouts.indexOf(enCours))) enCours.coupe = true; }
      else if (suivant) jouer(suivant);
    };
    const vue = new IntersectionObserver((entrees) => {
      for (const e of entrees) {
        const b = bouts.find((x) => $(".fen", x.el) === e.target);
        b.part = e.intersectionRatio;
        // Dépassé sans avoir été joué : le texte est simplement là.
        if (!b.fait && b.part < 0.2 && e.boundingClientRect.top < 0) { b.fait = true; if (b.texte) b.texte.textContent = b.contenu; }
      }
      choisir();
    }, { rootMargin: "-12% 0px -22% 0px", threshold: [0, 0.2, 0.35, 0.6, 0.8] });
    bouts.forEach((b) => vue.observe($(".fen", b.el)));
  }

  // ---------------------------------------------------------------- parole
  // D'abord la phrase s'allume mot à mot, comme on la dit. Puis chaque mot
  // rejoint sa place dans le texte écrit, et les commandes se replient dans le
  // signe qu'elles demandent. Le défilement donne la cible, l'inertie le rythme.
  if (!calme) {
    const piste = $("#piste"), morph = $("#morph"), etat = $("#etat");
    piste.dataset.anime = "";
    const RETOUR = '<svg viewBox="0 0 24 38" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><path d="M20 11v8a4 4 0 0 1-4 4H4M9 17.500 3.500 23 9 28.500"/></svg>';
    // Chaque ligne : ce qui est dit, ce qui est écrit, puis le signe ajouté après.
    // `voix` marque les commandes ; `saut` compte les retours à la ligne ;
    // `rang` est l'ordre de départ : les mots d'un même bout de phrase partent ensemble.
    const suite = [
      { rang: 0, dit: "le", ecrit: "Le" }, { rang: 0, dit: "client" }, { rang: 0, dit: "a" }, { rang: 0, dit: "dit" },
      { rang: 0, dit: "ouvrez les guillemets", ecrit: "«\u202f", voix: true, soude: true },
      { rang: 1.2, dit: "c’est" }, { rang: 1.2, dit: "parfait", soude: true },
      { rang: 1, dit: "fermez les guillemets", ecrit: "\u202f».", voix: true, soude: true }, { rang: 1.6, dit: "à la ligne", voix: true, saut: 1 },
      { rang: 2.6, dit: "on", ecrit: "On" }, { rang: 2.6, dit: "livre" }, { rang: 2.6, dit: "vendredi", signe: ".", soude: true },
      { rang: 2.4, dit: "nouveau paragraphe", voix: true, saut: 2 },
      { rang: 3.8, dit: "merci", ecrit: "Merci" }, { rang: 3.8, dit: "à" }, { rang: 3.8, dit: "tous", signe: "." },
    ];
    const creer = (classe, texte) => { const e = document.createElement("span"); e.className = classe; if (texte !== undefined) e.textContent = texte; return e; };
    const [zoneDit, zoneEcrit] = [$(".morph__dit", morph), $(".morph__ecrit", morph)].map((source) => {
      const z = document.createElement("p");
      z.className = source.className; z.setAttribute("aria-hidden", "true");
      source.classList.add("cache"); source.style.visibility = "visible";
      morph.append(z);
      return z;
    });
    const voler = (classe, texte) => { const e = creer(`vol${classe}`, texte); e.setAttribute("aria-hidden", "true"); morph.append(e); return e; };
    let groupe = null;
    const jetons = suite.map(({ rang, dit, ecrit = dit, voix, saut, signe, soude }) => {
      const j = { rang, voix, saut, a: creer("mot", dit), b: creer("mot", saut ? "\u200b" : ecrit) };
      zoneDit.append(j.a, " ");
      // Un signe ne quitte pas son mot : ils partagent un groupe insécable.
      groupe ||= zoneEcrit.appendChild(creer("soude"));
      groupe.append(j.b);
      if (signe) { j.c = creer("mot", signe); groupe.append(j.c); }
      if (saut) for (let i = 0; i < saut; i += 1) zoneEcrit.append(document.createElement("br"));
      if (!soude) { if (!saut) zoneEcrit.append(" "); groupe = null; }
      j.va = voler(voix ? " vol--voix" : "", dit);
      if (saut) { j.vb = voler(" vol--voix"); j.vb.innerHTML = RETOUR; }
      else if (ecrit !== dit) j.vb = voler(voix ? " vol--voix" : "", ecrit);
      if (signe) j.vc = voler(" vol--voix", signe);
      return j;
    });
    const mesurer = () => {
      const o = morph.getBoundingClientRect();
      const lire = (e) => { const r = e.getBoundingClientRect(); return [r.left - o.left, r.top - o.top, r.width]; };
      for (const j of jetons) {
        [j.xa, j.ya, j.la] = lire(j.a); [j.xb, j.yb, j.lb] = lire(j.b);
        if (j.c) [j.xc, j.yc] = lire(j.c);
      }
      morph.style.minHeight = `${Math.max(zoneDit.offsetHeight, zoneEcrit.offsetHeight)}px`;
    };
    const entre = (a, b, t) => a + (b - a) * t;
    const bond = (t) => 1 + 2.2 * (t - 1) ** 3 + 1.2 * (t - 1) ** 2;
    const n = jetons.length, dernier = Math.max(...jetons.map((j) => j.rang));
    const peindre = (p) => {
      const parle = (p / 0.36) * (n + 1), q = borne((p - 0.42) / 0.55);
      etat.toggleAttribute("data-ecrit", q > 0.3);
      jetons.forEach((j, i) => {
        const dit = borne(parle - i), v = borne((q - (j.rang / dernier) * 0.5 - (i % 4) * 0.002) / 0.48);
        // La hauteur part un peu avant la largeur : la trajectoire s'arrondit.
        const u = doux(v), ux = doux(borne((v - 0.1) / 0.9)), uy = doux(borne(v / 0.88));
        const x = entre(j.xa, j.xb, ux), y = entre(j.ya, j.yb, uy);
        if (j.voix) {
          const echelle = entre(1, Math.max(0.12, j.lb / j.la), u), la = borne((v - 0.52) / 0.3);
          j.va.style.transform = `translate(${x}px,${y}px) scale(${echelle})`; j.va.style.transformOrigin = "0 55%";
          j.va.style.opacity = entre(0.22, 1, dit) * (1 - borne((v - 0.4) / 0.32));
          j.vb.style.transform = `translate(${j.xb}px,${j.yb}px) scale(${entre(0.2, 1, bond(la))})`; j.vb.style.transformOrigin = "0 55%";
          j.vb.style.opacity = la * (j.saut ? 1 - borne((q - 0.8) / 0.16) : 1);
          return;
        }
        const clair = entre(entre(0.17, 0.6, dit), 1, u) - 0.28 * Math.sin(Math.PI * v), k = j.vb ? borne((v - 0.64) / 0.04) : 0;
        j.va.style.transform = `translate(${x}px,${y}px)`; j.va.style.opacity = clair * (1 - k);
        if (j.vb) { j.vb.style.transform = `translate(${x}px,${y}px)`; j.vb.style.opacity = clair * k; }
        if (j.vc) {
          const la = borne((v - 0.82) / 0.18);
          j.vc.style.transform = `translate(${j.xc}px,${j.yc}px) scale(${bond(la)})`; j.vc.style.transformOrigin = "50% 72%"; j.vc.style.opacity = la;
        }
      });
    };
    let cible = 0, vu = 0, trame = 0, avant = 0;
    const avancer = (ts) => {
      vu += (cible - vu) * (1 - Math.exp(-Math.min(64, ts - avant) / 130)); avant = ts;
      const fini = Math.abs(cible - vu) < 0.0004;
      if (fini) vu = cible;
      peindre(vu);
      trame = fini ? 0 : requestAnimationFrame(avancer);
    };
    const viser = () => {
      const r = piste.getBoundingClientRect();
      const p = borne((-r.top / (r.height - innerHeight) + 0.12) / 0.98);
      if (p === cible) return;
      cible = p;
      if (!trame) { avant = performance.now(); trame = requestAnimationFrame(avancer); }
    };
    const refaire = () => { mesurer(); peindre(vu); };
    document.fonts?.ready.then(refaire);
    addEventListener("resize", refaire);
    refaire();
    defiler(viser);
  }

  // ---------------------------------------------------------------- chrono
  {
    // Une voix plausible : des syllabes sous une enveloppe, entre l'appui et la fin.
    const x0 = 166.7, x1 = 666.7;
    let d = `M0 30H${x0}`, graine = 7;
    const hasard = () => { graine = (graine * 16807) % 2147483647; return graine / 2147483647; };
    for (let x = x0 + 2, i = 0; x < x1; x += 2.6, i += 1) {
      const t = (x - x0) / (x1 - x0), syllabe = Math.abs(Math.sin(t * 34)) ** 0.8 * (0.5 + 0.5 * Math.sin(t * 11 + 1.2) ** 2);
      const a = 27 * syllabe * Math.min(1, t * 14, (1 - t) * 14) * (0.55 + 0.45 * hasard());
      d += `L${x.toFixed(1)} ${(30 + (i % 2 ? a : -a)).toFixed(1)}`;
    }
    $("#onde").setAttribute("d", `${d}L${x1} 30H1000`);

    const chrono = $("#chrono"), rejouer = $("#rejouer");
    if (calme) rejouer.remove();
    else {
      let enCours = false;
      const jouer = async () => {
        if (enCours) return;
        enCours = true;
        delete chrono.dataset.attend; delete chrono.dataset.joue; void chrono.offsetWidth; chrono.dataset.joue = "";
        await attendre(6000);
        delete chrono.dataset.joue; enCours = false;
      };
      chrono.dataset.attend = "";
      const vue = new IntersectionObserver(([e]) => { if (e.isIntersecting) { vue.disconnect(); jouer(); } }, { threshold: 0.6 });
      vue.observe($(".chrono__lignes", chrono));
      rejouer.addEventListener("click", jouer);
    }
  }

  // ---------------------------------------------------------------- la barre, taille réelle
  {
    const canvas = $("#pilule-reelle"), reelle = creerGrains(canvas, 1, calme);
    if (calme) { reelle.etat("ecoute"); reelle.voix(0.7); }
    else {
      let visible = false, tourne = false;
      const cycle = async () => {
        if (tourne) return;
        tourne = true;
        while (visible) {
          reelle.etat("ecoute");
          const debut = performance.now();
          while (performance.now() - debut < 3200) { const t = (performance.now() - debut) / 1000; reelle.voix(borne(Math.abs(Math.sin(t * 7.9)) ** 0.7 * (0.65 + 0.35 * Math.sin(t * 2.1)))); await attendre(33); }
          reelle.etat("traitement"); await attendre(DELAI + 250);
          reelle.etat("insere"); await attendre(1500);
        }
        reelle.etat("cachee"); tourne = false;
      };
      new IntersectionObserver(([e]) => { visible = e.isIntersecting; if (visible) cycle(); }).observe(canvas);
    }
  }

  // ---------------------------------------------------------------- la fenêtre
  {
    const texte = $("#vitrine-texte"), cadre = $("#vitrine"), fenetre = $(".vitrine__cadre", cadre);
    const ecrans = {
      accueil: ["Accueil", "Vos derniers textes vous attendent ici, au cas où un champ n’en aurait pas voulu."],
      carnet: ["Carnet", "Des notes dictées, et vos fichiers audio transcrits, jusqu’à deux heures."],
      activite: ["Activité", "Vos mots par jour, vos séries, et les applications où vous parlez le plus."],
    };
    const themes = { "doux-rond": "Doux et rond", "verre-aurore": "Verre et aurore", obsidienne: "Obsidienne" };
    // Nom, fond, accent, secondaire : app/src/themes/palette/presets.ts, et la même liste dans outils/captures.py.
    const palettes = {
      "doux-rond": {
        origine: ["D’origine", "#f1edf8", "#ffa584", "#8a76e6"],
        "noir-obsidienne": ["Noir obsidienne", "#0e0e11", "#ffad8e", "#a795ff"],
        "graphite-menthe": ["Graphite et menthe", "#101316", "#72e3b8", "#74c9f5"],
        "charbon-rose": ["Charbon et rose", "#121012", "#f7a1be", "#d7a4f0"],
        "espresso-creme": ["Espresso et crème", "#15110f", "#f4b27d", "#d4a88c"],
      },
      "verre-aurore": {
        origine: ["D’origine", "#100a10", "#ff9a6a", "#6edbbf"],
        "noir-braise": ["Noir et braise", "#0a0a0c", "#ff9a6a", "#6edbbf"],
        "noir-emeraude": ["Noir et émeraude", "#090c0b", "#5eead4", "#a3e6b4"],
        "graphite-glacier": ["Graphite et glacier", "#0d1116", "#7dd3fc", "#a5b4fc"],
        "ardoise-lavande": ["Ardoise et lavande", "#0e0e13", "#b49bff", "#f0a6ca"],
      },
      obsidienne: {
        origine: ["D’origine", "#000000", "#f5f3f0", "#f0683a"],
        "papier-encre": ["Papier et encre", "#f6f1e7", "#1b1814", "#b8431a"],
        "ardoise-craie": ["Ardoise et craie", "#11161c", "#e8edf2", "#6cb6e8"],
        "foret-os": ["Forêt et os", "#0c1411", "#ece6d8", "#7fc9a0"],
        "bordeaux-ivoire": ["Bordeaux et ivoire", "#1a0b10", "#f3e9dc", "#f0788c"],
      },
    };
    const choix = { ecran: "accueil", theme: "doux-rond", palette: "origine" };
    // Sur téléphone, la fenêtre est montrée en étroit (560 x 680) : son texte reste lisible.
    const etroit = matchMedia("(max-width: 560px)");
    const adresse = (c) => `img/app-${c.theme}-${c.palette}-${c.ecran}${etroit.matches ? "-etroit" : ""}.webp`;
    const ajusterFormat = () => { $("#vitrine-img").src = adresse(choix); };
    if (etroit.matches) ajusterFormat();
    etroit.addEventListener("change", ajusterFormat);
    const ordre = Object.keys(ecrans);
    // Cinq pastilles, toujours les mêmes : au changement de thème, elles changent de couleur.
    const pastilles = () => {
      const zone = $("#palettes");
      Object.entries(palettes[choix.theme]).forEach(([id, [nom, ...couleurs]], i) => {
        const b = zone.children[i] || zone.appendChild(document.createElement("button"));
        b.type = "button"; b.dataset.palette = id; b.title = nom;
        b.setAttribute("aria-label", nom);
        b.setAttribute("aria-pressed", String(id === choix.palette));
        b.style.setProperty("--i", i);
        ["--fond", "--accent", "--second"].forEach((v, k) => b.style.setProperty(v, couleurs[k]));
      });
    };
    // Le repère du choix : posé sans mouvement la première fois, il glisse ensuite.
    const reperer = (groupe) => {
      const b = $('[aria-pressed="true"]', groupe);
      for (const [v, px] of [["--gx", b.offsetLeft], ["--gy", b.offsetTop], ["--gl", b.offsetWidth], ["--gh", b.offsetHeight]]) groupe.style.setProperty(v, `${px}px`);
    };
    const ecrireTexte = (el, valeur) => {
      if (el.textContent === valeur) return;
      el.textContent = valeur;
      if (!calme) el.animate([{ opacity: 0, transform: "translateY(6px)" }, { opacity: 1, transform: "none" }], { duration: 380, easing: "cubic-bezier(.16, 1, .3, 1)" });
    };
    pastilles();
    $("#palette-nom").textContent = palettes[choix.theme][choix.palette][0];

    /** Pose la nouvelle capture sur l'ancienne : la couleur s'étend depuis le bouton, un écran glisse. */
    const montrer = async (cle, bouton, sens) => {
      const src = adresse(choix), nom = palettes[choix.theme][choix.palette][0];
      ecrireTexte(texte, ecrans[choix.ecran][1]);
      ecrireTexte($("#palette-nom"), nom);
      const ancienne = $("#vitrine-img"), img = new Image();
      img.src = src;
      await img.decode().catch(() => {});
      if (src !== adresse(choix) || ancienne !== $("#vitrine-img")) { if (src === adresse(choix)) montrer(cle, bouton, sens); return; }
      img.alt = `La fenêtre de Sambler, écran ${ecrans[choix.ecran][0]}, thème ${themes[choix.theme]}, couleurs ${nom}`;
      ancienne.removeAttribute("id"); ancienne.alt = "";
      img.id = "vitrine-img";
      fenetre.append(img);
      const ranger = () => { while (img.previousElementSibling) img.previousElementSibling.remove(); };
      if (calme) return ranger();
      let mouvement;
      if (cle === "ecran") {
        const glisse = { duration: 700, easing: "cubic-bezier(.65, 0, .15, 1)" };
        ancienne.animate([{ transform: "none" }, { transform: `translateX(${sens * -30}%)` }], glisse);
        mouvement = img.animate([{ transform: `translateX(${sens * 100}%)` }, { transform: "none" }], glisse);
      } else {
        const f = fenetre.getBoundingClientRect(), b = bouton.getBoundingClientRect(), L = fenetre.offsetWidth, H = fenetre.offsetHeight;
        const x = ((b.left + b.width / 2 - f.left) / f.width) * L, y = ((b.top + b.height / 2 - f.top) / f.height) * H;
        const cercle = (r) => `circle(${r.toFixed(0)}px at ${x.toFixed(0)}px ${y.toFixed(0)}px)`;
        mouvement = img.animate([{ clipPath: cercle(Math.max(0, y - H)) }, { clipPath: cercle(Math.hypot(Math.max(x, L - x), y) + 2) }], { duration: cle === "theme" ? 1000 : 800, easing: "cubic-bezier(.6, 0, .2, 1)" });
      }
      mouvement.finished.then(ranger, () => {});
    };
    for (const [groupe, cle] of [["#ecrans", "ecran"], ["#themes", "theme"], ["#palettes", "palette"]]) {
      $(groupe).addEventListener("click", (e) => {
        const b = e.target.closest("button");
        if (!b || b.getAttribute("aria-pressed") === "true") return;
        $$("button", $(groupe)).forEach((x) => x.setAttribute("aria-pressed", String(x === b)));
        const sens = Math.sign(ordre.indexOf(b.dataset.ecran) - ordre.indexOf(choix.ecran));
        choix[cle] = b.dataset[cle];
        if (cle === "theme") { choix.palette = "origine"; pastilles(); reperer($("#palettes")); }
        reperer($(groupe));
        montrer(cle, b, sens);
      });
      new ResizeObserver(() => reperer($(groupe))).observe($(groupe));
      reperer($(groupe));
      requestAnimationFrame(() => requestAnimationFrame(() => { $(groupe).dataset.glisse = ""; }));
      // L'image se charge dès le survol : le clic paraît immédiat.
      $(groupe).addEventListener("pointerover", (e) => {
        const b = e.target.closest("button");
        if (b) new Image().src = adresse({ ...choix, ...(cle === "theme" && { palette: "origine" }), [cle]: b.dataset[cle] });
      });
    }
    if (!calme) defiler(() => {
      const r = cadre.getBoundingClientRect();
      if (r.top > innerHeight * 1.3 || r.bottom < 0) return;
      const u = 1 - borne((r.top - innerHeight * 0.18) / (innerHeight * 0.82));
      const f = 1 - (1 - u) ** 2;
      cadre.style.setProperty("--rx", `${(26 * (1 - f)).toFixed(2)}deg`);
      cadre.style.setProperty("--rz", `${(-5 * (1 - f)).toFixed(2)}deg`);
      cadre.style.setProperty("--ech", (0.86 + 0.14 * f).toFixed(3));
    });
  }

  // ---------------------------------------------------------------- téléphone
  // L'installateur n'y sert à rien : le bouton envoie le lien de la page vers le PC.
  if (/Android|iPhone|iPad|iPod/i.test(navigator.userAgent) || (petit && matchMedia("(pointer: coarse)").matches)) {
    racine.dataset.telephone = "";
    const lien = location.href.split("#")[0];
    for (const a of $$('a[href$="-setup.exe"]')) {
      const nom = (navigator.share ? "M’envoyer le lien" : "Copier le lien") + (a.classList.contains("bouton--petit") ? "" : " pour mon PC");
      a.textContent = nom; a.href = lien;
      a.addEventListener("click", async (e) => {
        e.preventDefault();
        try {
          if (navigator.share) { await navigator.share({ title: document.title, url: lien }); return; }
          await navigator.clipboard.writeText(lien);
          a.textContent = "Lien copié"; annonce.textContent = "Lien copié";
          setTimeout(() => { a.textContent = nom; }, 1800);
        } catch { /* partage refermé */ }
      });
    }
  }

  // ---------------------------------------------------------------- lâchez le clavier
  {
    const fin = $("#fin"), tas = $("#tas");

    const charger = () => new Promise((ok, ko) => { const s = document.createElement("script"); s.src = "vendor/matter.min.js"; s.onload = ok; s.onerror = ko; document.head.append(s); });
    const monter = async () => {
      await charger();
      const { Engine, Bodies, Body, Composite, Constraint } = Matter;
      const taille = Math.round(borne(innerWidth * 0.066, 54, 104));
      const speciales = [["Espace", 3.6], ["Entrée", 1.7], ["Maj", 1.6], ["Ctrl", 1.25], ["Windows", 1], ["Échap", 1.35], ["Alt", 1.1], ["Suppr", 1.4]];
      const lettres = [..."AZERTYUIOPQSDFGHJKLMWXCVBN"].map((l) => [l, 1]);
      const jeu = innerWidth < 700 ? [...speciales.slice(0, 5), ...lettres.slice(0, 11)] : [...speciales, ...lettres];
      const moteur = Engine.create({ enableSleeping: true });
      moteur.gravity.y = 1.15;
      let L = fin.clientWidth, H = fin.clientHeight, murs = [];
      const cloturer = () => {
        L = fin.clientWidth; H = fin.clientHeight;
        Composite.remove(moteur.world, murs);
        const s = { isStatic: true, friction: 0.8 };
        murs = [Bodies.rectangle(L / 2, H + 100, L * 3, 200, s), Bodies.rectangle(-100, 0, 200, H * 6, s), Bodies.rectangle(L + 100, 0, 200, H * 6, s)];
        Composite.add(moteur.world, murs);
      };
      cloturer();
      const touches = jeu.map(([nom, l], i) => {
        const el = document.createElement("span"); el.className = "touche"; el.style.fontSize = `${taille}px`; el.style.width = `${l}em`;
        el.innerHTML = "<span></span>"; if (nom === "Ctrl") el.classList.add("touche--ctrl");
        if (nom === "Windows") el.classList.add("touche--win");
        if (nom === "Windows") el.firstChild.append($(".touche--win svg").cloneNode(true)); else el.firstChild.textContent = nom;
        const w = l * taille;
        const x = w / 2 + 10 + ((i * 0.618034 + 0.13) % 1) * (L - w - 20);
        const corps = Bodies.rectangle(x, -taille * (1 + (i % jeu.length) * 0.72), w, taille, { chamfer: { radius: taille * 0.2 }, restitution: 0.18, friction: 0.55, frictionAir: 0.012, density: 0.0012 });
        Body.setAngle(corps, Math.sin(i * 12.9) * 1.1);
        Body.setAngularVelocity(corps, Math.sin(i * 7.7) * 0.05);
        tas.append(el);
        Composite.add(moteur.world, corps);
        return { el, corps, w };
      });
      const peindre = () => { for (const { el, corps, w } of touches) el.style.transform = `translate(${(corps.position.x - w / 2).toFixed(1)}px,${(corps.position.y - taille / 2).toFixed(1)}px) rotate(${corps.angle.toFixed(4)}rad)`; };
      peindre();
      if (calme) { for (let i = 0; i < 700; i += 1) Engine.update(moteur, 1000 / 60); peindre(); return; }

      let trame = 0, visible = false, reste = 0, avant = 0;
      const boucle = (ts) => {
        reste = Math.min(50, reste + ts - avant); avant = ts;
        while (reste >= 1000 / 60) { Engine.update(moteur, 1000 / 60); reste -= 1000 / 60; }
        peindre();
        trame = visible ? requestAnimationFrame(boucle) : 0;
      };
      new IntersectionObserver(([e]) => { visible = e.isIntersecting; if (visible && !trame) { avant = performance.now(); trame = requestAnimationFrame(boucle); } }, { threshold: 0.3 }).observe(fin);
      addEventListener("resize", () => { cloturer(); touches.forEach(({ corps }) => { Matter.Sleeping.set(corps, false); if (corps.position.x > L) Body.setPosition(corps, { x: L - taille, y: corps.position.y }); }); });

      // Attrapez une touche à la souris, ou donnez-lui une pichenette au doigt.
      const point = (e) => { const r = tas.getBoundingClientRect(); return { x: e.clientX - r.left, y: e.clientY - r.top }; };
      for (const { el, corps } of touches) {
        el.addEventListener("pointerdown", (e) => {
          Matter.Sleeping.set(corps, false);
          if (e.pointerType !== "mouse") { Body.setVelocity(corps, { x: Math.sin(e.timeStamp) * 5, y: -13 }); Body.setAngularVelocity(corps, Math.cos(e.timeStamp) * 0.2); return; }
          e.preventDefault(); el.setPointerCapture(e.pointerId);
          const p = point(e);
          const fil = Constraint.create({ pointA: p, bodyB: corps, pointB: { x: p.x - corps.position.x, y: p.y - corps.position.y }, stiffness: 0.12, damping: 0.1, length: 0 });
          Composite.add(moteur.world, fil);
          const suivre = (ev) => { fil.pointA = point(ev); Matter.Sleeping.set(corps, false); };
          const poserTouche = () => { Composite.remove(moteur.world, fil); el.removeEventListener("pointermove", suivre); touches.forEach((t) => Matter.Sleeping.set(t.corps, false)); };
          el.addEventListener("pointermove", suivre);
          el.addEventListener("pointerup", poserTouche, { once: true });
          el.addEventListener("pointercancel", poserTouche, { once: true });
        });
      }
    };
    const approche = new IntersectionObserver(([e]) => { if (e.isIntersecting) { approche.disconnect(); monter().catch(() => {}); } }, { rootMargin: "60% 0px" });
    approche.observe(fin);
  }
})();
