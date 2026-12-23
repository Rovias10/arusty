// Mundo aislado de cada página del Lienzo: la página no ve nada de aquí. Avisa del cursor que toca y del título, y abre en Arusty los
// `<select>`, cuyo menú nativo no sale en las imágenes. `arusty` es el aviso a Arusty (`Runtime.addBinding`).
(() => {
  if (globalThis.arustyChoose) return;
  const say = (o) => { try { arusty(JSON.stringify(o)); } catch { /* la página se está cerrando */ } };
  // Un enlace a otro programa (`mailto:`, `vscode:`): se avisa y no se sigue, porque Chrome abriría un diálogo que nadie ve y que deja
  // la página sin ratón. No es una barrera: aquí no llegan ni un iframe de otro sitio ni una redirección del servidor. En Linux,
  // Chrome no tiene con qué abrir programas (`plataforma::no_launchers`); en Windows no hay barrera y esto es todo.
  globalThis.navigation?.addEventListener('navigate', (e) => {
    const scheme = e.destination.url.split(':')[0].toLowerCase();
    if (!e.cancelable || /^(https?|file|blob|data|about|javascript)$/.test(scheme)) return;
    e.preventDefault();
    say({ outside: scheme });
  });
  if (top !== self) return;
  // Con zoom de móvil, lo que se ve no empieza donde empieza la página ni a su escala.
  const seen = (r) => { const v = visualViewport; return { x: (r.x - v.offsetLeft) * v.scale, y: (r.y - v.offsetTop) * v.scale, w: r.width * v.scale, h: r.height * v.scale }; };
  let last = '', open = null;
  const cursor = (e) => {
    const el = e.composedPath()[0];
    if (!(el instanceof Element)) return 'default';
    const c = getComputedStyle(el).cursor;
    if (c !== 'auto') return c;
    const at = document.caretRangeFromPoint(e.clientX, e.clientY);
    if (at?.startContainer.nodeType !== 3 || !el.contains(at.startContainer) || getComputedStyle(el).userSelect === 'none') return 'default';
    const r = document.createRange();
    r.selectNodeContents(at.startContainer);
    return [...r.getClientRects()].some((b) => e.clientX >= b.left && e.clientX <= b.right && e.clientY >= b.top && e.clientY <= b.bottom) ? 'text' : 'default';
  };
  addEventListener('mousemove', (e) => { const c = cursor(e); if (c !== last) say({ cursor: (last = c) }); }, { capture: true, passive: true });
  const select = (e) => { const s = e.composedPath()[0]; const el = s instanceof Element ? s.closest('select') : null; return el && !el.multiple && el.size < 2 && !el.disabled ? el : null; };
  const menu = (s) => {
    open = s;
    const items = [...s.options].slice(0, 500).map((o) => ({ t: (o.label || o.text).slice(0, 200), g: o.parentElement.localName === 'optgroup' ? o.parentElement.label.slice(0, 200) : '', off: o.disabled || !!o.parentElement.disabled }));
    say({ select: { rect: seen(s.getBoundingClientRect()), items, index: s.selectedIndex } });
  };
  addEventListener('mousedown', (e) => { const s = e.button === 0 && select(e); if (s) { e.preventDefault(); s.focus(); menu(s); } }, true);
  addEventListener('keydown', (e) => {
    const s = select(e);
    if (s && (e.key === ' ' || e.key === 'Enter' || e.key === 'F4' || (e.altKey && e.key.startsWith('Arrow')))) { e.preventDefault(); menu(s); }
  }, true);
  globalThis.arustyChoose = (i) => {
    const s = open;
    open = null;
    if (!s || i < 0 || i === s.selectedIndex) return;
    s.selectedIndex = i;
    s.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
    s.dispatchEvent(new Event('change', { bubbles: true }));
  };
  let title = '';
  const titled = () => { if (document.title !== title) say({ title: (title = document.title) }); };
  document.addEventListener('DOMContentLoaded', () => { titled(); if (document.head) new MutationObserver(titled).observe(document.head, { childList: true, subtree: true, characterData: true }); });
  const focused = () => { let a = document.activeElement; while (a?.shadowRoot?.activeElement) a = a.shadowRoot.activeElement; return a; };
  // Lo seleccionado, también dentro de un campo (nunca el de una contraseña).
  globalThis.arustySelection = () => {
    const a = focused();
    if (a && /^(input|textarea)$/.test(a.localName) && a.type !== 'password' && a.selectionStart != null && a.selectionEnd > a.selectionStart) return a.value.slice(a.selectionStart, a.selectionEnd);
    return String(getSelection());
  };
  // `true` si la página no se ha quedado con el pegado: entonces lo escribe Arusty.
  globalThis.arustyPaste = (text) => {
    const d = new DataTransfer();
    d.setData('text/plain', text);
    return (focused() ?? document.body).dispatchEvent(new ClipboardEvent('paste', { clipboardData: d, bubbles: true, cancelable: true, composed: true }));
  };

  // --- Señalar (`lienzo_inspect.js` queda en `arustyLook`). Los puntos y los rectángulos van y vienen como se ven en la imagen.
  const real = (x, y) => { const v = visualViewport; return [x / v.scale + v.offsetLeft, y / v.scale + v.offsetTop]; };
  const placed = (r) => r && seen({ x: r.x, y: r.y, width: r.w, height: r.h });
  globalThis.arustyPlaced = placed;
  const here = () => ({ url: location.href, title: document.title });
  // `doc`: el rectángulo desde el principio del documento, para recortarlo; `size`: el del elemento, sin el zoom de un móvil.
  // `view`: lo que se ve de la página, sin sus barras de desplazamiento.
  const told = (e) => { if (!e || e.error || !e.rect) return null; const r = e.rect; return { view: view(), ...e, ...here(), size: [r.w, r.h], doc: { x: r.x + scrollX, y: r.y + scrollY, w: r.w, h: r.h }, rect: placed(r) }; };
  const view = () => { const v = visualViewport; return [v.width * v.scale, v.height * v.scale]; };
  // `near`: lo que hay alrededor (sus hermanos y los de sus contenedores), para que el globo no lo tape.
  const near = (selector) => {
    const out = [];
    if (!selector || selector.includes('>>>')) return out;
    try {
      let el = document.querySelector(selector);
      for (let i = 0; el?.parentElement && i < 4; i++, el = el.parentElement)
        for (const s of [...el.parentElement.children].slice(0, 200)) {
          if (s === el || out.length >= 40) continue;
          const r = seen(s.getBoundingClientRect());
          if (r.w > 0 && r.h > 0 && r.y < innerHeight * 2 && r.y + r.h > -innerHeight) out.push(r);
        }
    } catch { /* un selector que solo entiende `lienzo_inspect.js` */ }
    return out;
  };
  globalThis.arustySee = (x, y, up, around) => { const e = told(JSON.parse(arustyLook.inspect(...real(x, y), up))); return e && { ...e, up, near: around ? near(e.selector) : [] }; };
  globalThis.arustyZone = (x, y, w, h) => {
    const [a, b] = real(x, y), [c, d] = real(x + w, y + h), z = JSON.parse(arustyLook.zone(a, b, c - a, d - b));
    return { elements: (z?.elements ?? []).map((e) => ({ ...e, rect: placed(e.rect) })), total: z?.total ?? 0, view: view(), ...here(), size: [c - a, d - b], doc: { x: a + scrollX, y: b + scrollY, w: c - a, h: d - b } };
  };
  globalThis.arustyTrack = (list) => ({ url: location.href, x: scrollX * visualViewport.scale, y: scrollY * visualViewport.scale, rects: list.map((s) => (s ? placed(JSON.parse(arustyLook.locate(s))) : null)) });
  // La página se actualiza sola al cambiar un fichero: lleva el código de recarga de su servidor de desarrollo.
  globalThis.arustyHot = () => [...document.scripts].some((s) => /@vite|@id\/|hot-update|webpack|_next|livereload|browser-sync|astro|nuxt/i.test(s.src) || /EventSource|WebSocket|__vite|webpackHot/.test(s.textContent.slice(0, 20000)));
})();
