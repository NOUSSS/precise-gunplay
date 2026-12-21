// Overlay en jeu : la page ne fait qu'afficher ce que l'app lui envoie (window.__ov), sans rien demander.
// Sélection d'agent : vos alliés. En partie (Tab maintenue) : les deux équipes, avec le score.
(() => {
  const panel = document.getElementById('panel');
  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
  // Mêmes couleurs de groupe que la page Partie en direct.
  const PARTY_COLORS = ['#a78bfa', '#4c9dff', '#ff8c42', '#f472b6', '#b7e34a'];
  // Mêmes noms que l'app (QUEUES, app.js).
  const QUEUES = {
    competitive: 'Compétition', unrated: 'Non classé', swiftplay: 'Vélocité', spikerush: 'Spike Rush',
    deathmatch: 'Combat à mort', hurm: 'Combat à mort par équipe', ggteam: 'Escalade', premier: 'Premier',
    onefa: 'Réplication', skirmish2v2: 'Escarmouche 2c2', abilitydraftarena: 'Draft de compétences', snowball: 'Bataille de boules de neige', newmap: 'Nouvelle carte',
  };
  const fmt = (x, d = 2) => x.toLocaleString('fr-FR', { minimumFractionDigits: d, maximumFractionDigits: d });
  let lastSig = '';

  function stats(r) {
    if (r == null) return '<span class="kd muted">…</span><span class="hs muted"></span>';
    if (!r.n) return '<span class="kd muted">—</span><span class="hs muted">—</span>';
    const tone = r.loading ? 'muted' : r.kd >= 1.2 ? 'good' : r.kd < 0.8 ? 'bad' : '';
    return `<span class="kd ${tone}">${fmt(r.kd)}</span><span class="hs${r.loading ? ' muted' : ''}">${r.hs != null ? `${Math.round(r.hs)} %` : '—'}</span>`;
  }

  function form(f = []) {
    return `<span class="form">${f.slice(0, 5).map((x) => `<i class="${esc(x)}"></i>`).join('')}</span>`;
  }

  function rank(p) {
    if (!p.rank) return '<span class="rank muted">…</span>';
    if (!p.tierName) return '<span class="rank muted">Non classé</span>';
    return `<span class="rank">${p.tierIcon ? `<img src="${esc(p.tierIcon)}" alt="">` : ''}${esc(p.tierName)}</span>`;
  }

  function row(p, pregame) {
    const color = p.party ? PARTY_COLORS[(p.partyIdx || 0) % PARTY_COLORS.length] : '';
    const agent = p.agentIcon ? `<img class="agent" src="${esc(p.agentIcon)}" alt="">` : '<span class="agent empty">?</span>';
    const lock = pregame && p.state === 'locked' ? '<span class="lock" title="Verrouillé"></span>' : '';
    return `
      <div class="row${p.isMe ? ' me' : ''}${color ? ' party' : ''}"${color ? ` style="--pc:${color}"` : ''}>
        ${agent}
        <div class="who"><div class="name">${esc(p.name)}${lock}</div><div class="sub">${rank(p)}${p.rank?.rr != null && p.tierName ? `<span class="rr">${esc(p.rank.rr)} RR</span>` : ''}</div></div>
        <div class="nums">${stats(p.recent)}</div>
        ${form(p.recent?.form)}
      </div>`;
  }

  function team(title, cls, players, pregame, score) {
    if (!players.length) return '';
    return `
      <section class="team ${cls}">
        <header><span>${title}</span>${score != null ? `<b>${esc(score)}</b>` : ''}<span class="cols"><span>K/D</span><span>HS</span><span>Forme</span></span></header>
        ${players.map((p) => row(p, pregame)).join('')}
      </section>`;
  }

  function draw(d) {
    const pregame = d.state === 'pregame';
    const queue = QUEUES[d.queue] || '';
    const side = d.side === 'attack' ? 'Attaque' : d.side === 'defense' ? 'Défense' : '';
    const round = Array.isArray(d.score) ? `Round ${d.score[0] + d.score[1] + 1}` : '';
    const facts = [d.map, queue, pregame ? side : round].filter(Boolean).map(esc).join(' · ');
    panel.innerHTML = `
      <div class="head"><span class="brand">Precise <b>Gunplay</b></span><span class="facts">${facts}</span></div>
      ${team(pregame ? 'Votre équipe' : 'Alliés', 'ally', d.allies || [], pregame, pregame ? null : d.score?.[0])}
      ${pregame ? '' : team('Adversaires', 'enemy', d.enemies || [], false, d.score?.[1])}
      <div class="foot">K/D et HS : moyenne de l’acte dans ce mode · Forme : 5 dernières parties</div>`;
    panel.hidden = false;
  }

  Object.defineProperty(window, '__ov', {
    value: (d) => {
      if (!d || (d.state !== 'pregame' && d.state !== 'ingame')) {
        panel.hidden = true;
        lastSig = '';
        return;
      }
      const sig = JSON.stringify(d);
      if (sig === lastSig) return;
      lastSig = sig;
      draw(d);
    },
  });
  window.addEventListener('contextmenu', (e) => e.preventDefault());
})();
