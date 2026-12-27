// La barre de dictée de Sambler : neuf grains qui suivent la voix.
// Portage du rendu de l'application (app/src/overlay/grains.ts), à une
// échelle libre. Mêmes ressorts, mêmes états, mêmes libellés.
(() => {
  "use strict";
  const TAU = Math.PI * 2;
  const { sin, abs, exp, min, max, round, floor, hypot } = Math;
  const borne = (v, a = 0, b = 1) => (v < a ? a : v > b ? b : v);
  const mix = (a, b, t) => a + (b - a) * t;
  const lisse = (a, b, x) => { const u = borne((x - a) / (b - a)); return u * u * (3 - 2 * u); };

  class Ressort {
    constructor(x = 0, freq = 3.2, amorti = 0.92) {
      this.x = x; this.t = x; this.v = 0;
      this.k = (freq * TAU) ** 2; this.d = 2 * amorti * freq * TAU;
    }
    pas(dt) {
      const h = dt / 4;
      for (let i = 0; i < 4; i += 1) { this.v += ((this.t - this.x) * this.k - this.v * this.d) * h; this.x += this.v * h; }
      return this.x;
    }
    pose(v) { this.x = v; this.t = v; this.v = 0; }
    calme(eps = 0.005) { return abs(this.t - this.x) < eps && abs(this.v) < eps * 8; }
  }

  function repartir(points, n) {
    const d = [0];
    for (let i = 1; i < points.length; i += 1) d.push(d[i - 1] + hypot(points[i][0] - points[i - 1][0], points[i][1] - points[i - 1][1]));
    const total = d[d.length - 1];
    return Array.from({ length: n }, (_, i) => {
      const cible = (total * i) / (n - 1);
      let j = 0;
      while (j < d.length - 2 && d[j + 1] < cible) j += 1;
      const u = (cible - d[j]) / (d[j + 1] - d[j]);
      return [mix(points[j][0], points[j + 1][0], u), mix(points[j][1], points[j + 1][1], u)];
    });
  }

  const L = 420, H = 76, CY = 44, HAUT = 28, N = 9, MILIEU = 4, G = 3.1;
  const COCHE = repartir([[-4.8, 0.5], [-1.3, 4], [5.2, -3.6]], N);
  const CROIX = [[-2, -2], [-1, -1], [0, 0], [1, 1], [2, 2], [2, -2], [1, -1], [-1, 1], [-2, 2]];
  const ENVELOPPE = Array.from({ length: N }, (_, i) => { const d = abs(i - MILIEU) / MILIEU; return 0.44 + 0.56 * (1 - d * d * 0.82); });
  const POLICE = '550 12px "Hanken Grotesk", "Segoe UI", sans-serif';

  /** États : "cachee", "ecoute", "traitement", "insere", "refus", "neutre". */
  window.creerGrains = (canvas, echelle, fige) => {
    const ctx = canvas.getContext("2d");
    let dpr = 1;
    const taille = () => {
      dpr = borne(window.devicePixelRatio || 1, 1, 3) * echelle;
      canvas.width = round(L * dpr); canvas.height = round(H * dpr);
      canvas.style.width = `${L * echelle}px`; canvas.style.height = `${H * echelle}px`;
    };
    taille();

    const vis = new Ressort(0, 3.6, 0.94), larg = new Ressort(96, 3.2, 0.88), texte = new Ressort(0, 3, 1);
    const reflet = new Ressort(0, 2.8, 1), ok = new Ressort(0, 3.2, 1), non = new Ressort(0, 3.2, 1), neutre = new Ressort(0, 3.2, 1);
    const grains = Array.from({ length: N }, (_, i) => ({
      x: new Ressort((i - MILIEU) * 6.8, 5, 0.91), y: new Ressort(0, 5, 0.91),
      h: new Ressort(G, 6.6, 0.88), s: new Ressort(G, 4, 0.96), o: new Ressort(0.4, 4.4, 1),
    }));

    let etat = "cachee", avant = "cachee", libelle = "", t0 = 0, temps = 0, cible = 0, niveau = 0, trame = 0, dernier = null;
    let passe = [[0, 0]];
    const voixA = (retard) => {
      const t = temps - retard;
      for (let i = passe.length - 1; i > 0; i -= 1) {
        if (passe[i - 1][0] <= t) { const a = passe[i - 1], b = passe[i]; return mix(a[1], b[1], borne((t - a[0]) / (b[0] - a[0] || 1))); }
      }
      return passe[0][1];
    };

    const dessiner = (dt) => {
      t0 += dt; temps += dt;
      const entree = etat === "ecoute" ? cible : 0;
      niveau += (entree - niveau) * (1 - exp(-dt * (entree > niveau ? 24 : 9)));
      passe.push([temps, niveau]);
      while (passe.length > 2 && passe[0][0] < temps - 0.6) passe.shift();

      const actif = etat === "cachee" ? avant : etat;
      texte.t = libelle && t0 > 0.14 ? 1 : 0;
      for (const r of [vis, larg, texte, reflet, ok, non, neutre]) r.pas(dt);
      const icone = -larg.x / 2 + 16;

      grains.forEach((g, i) => {
        let x = (i - MILIEU) * 8.2, y = 0, s = G, h = G, o = 0.94;
        if (actif === "ecoute") {
          const v = voixA(abs(i - MILIEU) * 0.032);
          h = G + ENVELOPPE[i] * 14.8 * borne(v * (0.87 + 0.13 * sin(temps * 8.2 + i * 1.15)) * 1.08);
          o = 0.72 + 0.28 * borne(v * 1.45);
        } else if (actif === "traitement") {
          const u = (((t0 * 1.05 - i * 0.072) % 1) + 1) % 1, b = exp(-(((u - 0.28) / 0.13) ** 2));
          x = (i - MILIEU) * 6.9; y = -3.4 * b; s = G * (0.9 + 0.28 * b); h = s; o = 0.48 + 0.52 * b;
        } else if (actif === "insere") {
          x = COCHE[i][0]; y = COCHE[i][1]; s = G * 0.72; h = s; o = 1;
        } else if (actif === "refus") {
          x = icone + CROIX[i][0] * 2.05; y = CROIX[i][1] * 2.05; s = G * 0.7; h = s; o = 1;
        } else if (actif === "neutre") {
          x = icone + (i - MILIEU) * 1.2; s = G * 0.72; h = s; o = 0.9;
        }
        g.x.t = x; g.y.t = y; g.h.t = h; g.s.t = s; g.o.t = o;
        g.x.pas(dt); g.y.pas(dt); g.h.pas(dt); g.s.pas(dt); g.o.pas(dt);
      });

      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, L, H);
      const v = vis.x;
      if (v < 0.008) return;
      const alpha = borne(v * 1.15), w = max(larg.x, HAUT), r = HAUT / 2;
      ctx.globalAlpha = alpha;
      ctx.translate(L / 2, CY + (1 - v) * 8);
      ctx.scale(0.8 + 0.2 * v, 0.8 + 0.2 * v);

      ctx.beginPath(); ctx.roundRect(-w / 2, -r, w, HAUT, r);
      ctx.shadowColor = "rgba(0,0,0,.54)"; ctx.shadowBlur = 13 * dpr; ctx.shadowOffsetY = 4 * dpr;
      const fond = ctx.createLinearGradient(0, -r, 0, r);
      fond.addColorStop(0, "#1d1f24"); fond.addColorStop(1, "#111216");
      ctx.fillStyle = fond; ctx.fill();
      ctx.shadowColor = "transparent"; ctx.shadowBlur = 0; ctx.shadowOffsetY = 0;

      ctx.save();
      ctx.beginPath(); ctx.roundRect(-w / 2 + 0.5, -r + 0.5, w - 1, HAUT - 1, r - 0.5); ctx.clip();
      ctx.beginPath(); ctx.moveTo(-w / 2 + r * 0.7, -r + 0.8); ctx.lineTo(w / 2 - r * 0.7, -r + 0.8);
      ctx.strokeStyle = "rgba(255,255,255,.22)"; ctx.lineWidth = 1; ctx.stroke();
      if (reflet.x > 0.02) {
        const sx = mix(-w * 0.85, w * 0.85, (t0 * 0.78) % 1), g = ctx.createLinearGradient(sx - 24, 0, sx + 24, 0);
        g.addColorStop(0, "transparent"); g.addColorStop(0.5, "rgba(255,255,255,.13)"); g.addColorStop(1, "transparent");
        ctx.globalAlpha = alpha * reflet.x; ctx.fillStyle = g; ctx.fillRect(-w / 2, -r, w, HAUT);
      }
      ctx.restore();
      ctx.beginPath(); ctx.roundRect(-w / 2 - 0.5, -r - 0.5, w + 1, HAUT + 1, r + 0.5);
      ctx.strokeStyle = "rgba(255,255,255,.16)"; ctx.lineWidth = 1; ctx.stroke();

      const ton = (a, b, c, d) => round(mix(mix(mix(a, b, borne(ok.x)), c, borne(non.x)), d, borne(neutre.x)));
      const couleur = `rgb(${ton(248, 58, 255, 158)},${ton(250, 218, 112, 168)},${ton(252, 162, 104, 182)})`;
      ctx.fillStyle = couleur;
      for (const g of grains) {
        const l = max(1.2, g.s.x), h = max(l, g.h.x);
        ctx.globalAlpha = alpha * borne(g.o.x);
        ctx.beginPath(); ctx.roundRect(g.x.x - l / 2, g.y.x - h / 2, l, h, l / 2); ctx.fill();
      }
      if (actif === "insere") {
        ctx.globalAlpha = alpha * lisse(0.14, 0.34, etat === "cachee" ? 1 : t0);
        ctx.strokeStyle = couleur; ctx.lineWidth = G * 0.78; ctx.lineCap = "round"; ctx.lineJoin = "round";
        ctx.beginPath(); grains.forEach((g, i) => (i ? ctx.lineTo(g.x.x, g.y.x) : ctx.moveTo(g.x.x, g.y.x))); ctx.stroke();
      }
      if (texte.x > 0.02 && libelle) {
        ctx.save();
        ctx.beginPath(); ctx.roundRect(-w / 2, -r, w - 8, HAUT, r); ctx.clip();
        ctx.globalAlpha = alpha * borne(texte.x); ctx.fillStyle = "#f4f6fa"; ctx.font = POLICE; ctx.textBaseline = "middle";
        ctx.fillText(libelle, -w / 2 + 31 - (1 - texte.x) * 5, 0.5);
        ctx.restore();
      }
    };

    const boucle = (ts) => {
      trame = 0;
      const dt = borne(dernier === null ? 1 / 60 : (ts - dernier) / 1000, 0.002, 0.04);
      dernier = ts;
      dessiner(dt);
      if (etat !== "cachee" || !vis.calme()) trame = requestAnimationFrame(boucle);
      else { dernier = null; ctx.setTransform(1, 0, 0, 1, 0, 0); ctx.clearRect(0, 0, canvas.width, canvas.height); }
    };
    const relancer = () => {
      if (fige) { for (let i = 0; i < 90; i += 1) dessiner(1 / 60); return; }
      if (!trame) trame = requestAnimationFrame(boucle);
    };
    window.addEventListener("resize", () => { taille(); if (fige) relancer(); });

    return {
      etat(suivant, mot = "") {
        if (suivant === etat && mot === libelle) return;
        if (etat !== "cachee") avant = etat;
        const arrive = etat === "cachee" && suivant !== "cachee";
        etat = suivant; t0 = 0;
        if (etat !== "cachee") libelle = mot;
        ctx.font = POLICE;
        const l = { ecoute: 96, traitement: 78, insere: 34 }[etat] || (etat === "cachee" ? larg.t : max(78, round(ctx.measureText(mot).width + 47)));
        if (arrive && vis.x < 0.05) {
          larg.pose(l); texte.pose(0);
          grains.forEach((g, i) => { g.x.pose((i - MILIEU) * 6.8); g.y.pose(0); g.h.pose(G * 0.9); g.s.pose(G * 0.9); g.o.pose(0.45); });
        }
        larg.t = l;
        vis.t = etat === "cachee" ? 0 : 1;
        reflet.t = etat === "traitement" ? 1 : 0;
        ok.t = etat === "insere" ? 1 : 0; non.t = etat === "refus" ? 1 : 0; neutre.t = etat === "neutre" ? 1 : 0;
        if (etat !== "ecoute") { cible = 0; niveau = 0; passe = [[temps, 0]]; }
        relancer();
      },
      /** Niveau de voix, de 0 à 1. */
      voix(n) { cible = borne(n); if (fige && etat === "ecoute") relancer(); },
    };
  };
})();
