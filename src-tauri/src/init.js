// Injecté avant la page : le pont window.api (même forme que le preload d'Electron) et les boutons de la fenêtre.
(() => {
  const EVENTS = new Set(['status', 'assets', 'update', 'stats-sync', 'stretch', 'stretch-event']);
  const listeners = new Map();
  const invoke = (cmd, args) => window.__TAURI_INTERNALS__.invoke(cmd, args);

  Object.defineProperty(window, '__pg', {
    value: (channel, data) => {
      for (const cb of [...(listeners.get(channel) || [])]) {
        try { cb(data); } catch (e) { console.error(e); }
      }
    },
  });
  Object.defineProperty(window, 'api', {
    value: Object.freeze({
      call: (channel, ...args) => invoke('api', { channel, args }),
      on: (channel, cb) => {
        if (!EVENTS.has(channel)) return () => {};
        let set = listeners.get(channel);
        if (!set) listeners.set(channel, (set = new Set()));
        const fn = (d) => cb(d);
        set.add(fn);
        return () => set.delete(fn);
      },
    }),
  });

  // Pas de menu contextuel du navigateur : Electron n'en affiche aucun.
  window.addEventListener('contextmenu', (e) => e.preventDefault());

  // Boutons de la fenêtre, à la place de ceux qu'Electron dessinait par-dessus la barre de titre.
  const GLYPH = { min: '', max: '', restore: '', close: '' };
  const CSS = `
.pg-caption { position: absolute; top: 0; right: 0; height: 40px; display: flex; -webkit-app-region: no-drag; app-region: no-drag; }
.pg-caption button { width: 46px; height: 40px; border: 0; padding: 0; background: transparent; color: #ebeff4;
  font: 10px 'Segoe Fluent Icons', 'Segoe MDL2 Assets'; cursor: default; }
.pg-caption button:hover, .pg-caption button.hover { background: rgba(255, 255, 255, .08); }
.pg-caption button:active, .pg-caption button.pressed { background: rgba(255, 255, 255, .04); }
.pg-caption .close:hover { background: #c42b1c; color: #fff; }
.pg-caption .close:active { background: #b22a1b; }`;
  function mount() {
    const bar = document.querySelector('.titlebar');
    if (!bar || bar.querySelector('.pg-caption')) return;
    const style = document.createElement('style');
    style.textContent = CSS;
    document.head.appendChild(style);
    const box = document.createElement('div');
    box.className = 'pg-caption';
    const sync = (maximized) => {
      max.textContent = maximized ? GLYPH.restore : GLYPH.max;
      max.setAttribute('aria-label', maximized ? 'Restaurer' : 'Agrandir');
    };
    const button = (action, label) => {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = action;
      b.tabIndex = -1;
      b.textContent = GLYPH[action];
      b.setAttribute('aria-label', label);
      b.addEventListener('click', () => invoke('win_cmd', { action }).then(sync, () => {}));
      box.appendChild(b);
      return b;
    };
    button('min', 'Réduire');
    const max = button('max', 'Agrandir');
    button('close', 'Fermer');
    bar.appendChild(box);
    let timer = 0;
    window.addEventListener('resize', () => {
      clearTimeout(timer);
      timer = setTimeout(() => invoke('win_cmd', { action: 'state' }).then(sync, () => {}), 100);
    });
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', mount);
  else mount();
})();
