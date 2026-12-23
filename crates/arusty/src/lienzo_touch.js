// Retocar en el Lienzo: los cambios vivos sobre la página. Va en el mundo aislado (la página no lo ve) y no escribe nada en el
// documento: los valores van a una hoja de estilos propia con `setProperty` y el texto, al nodo que ya había. Nada de lo que
// manda Arusty se pega dentro de JavaScript ni de CSS.
//
// LO QUE DEVUELVE ES DATO NO FIABLE, como lo de `lienzo_inspect.js`: `lienzo_touch.rs` lo limpia y lo acota otra vez.
//
//   read(selector, path)   todo lo de un elemento, sin contar los retoques: valores, colores, texto y qué regla decide cada uno
//   scale(selector, path)  los valores que usa la web: variables de CSS, espacios, tamaños, colores
//   sync(list, current, check)  deja puestos los retoques de `list` y solo esos; dice cómo queda cada uno y, con `check`, cómo
//                          sería la página sin ellos; `current` es el elemento elegido
//   write(selector, path, on)   escribir el texto encima del texto; al acabar (`on` falso) devuelve lo escrito
(() => {
  'use strict';
  if (globalThis.arustyTouch || top !== self) return;
  const LOOK = globalThis.arustyLook;
  const PROPS = ['margin-top', 'margin-right', 'margin-bottom', 'margin-left', 'padding-top', 'padding-right', 'padding-bottom', 'padding-left', 'row-gap', 'column-gap',
    'width', 'height', 'color', 'background-color', 'border-color', 'border-width', 'border-style', 'border-radius',
    'font-size', 'font-weight', 'line-height', 'letter-spacing', 'text-align', 'font-family'];
  const COLORS = ['color', 'background-color', 'border-color'];
  // Con qué nombres puede estar escrita una propiedad: los que dependen del sentido de la escritura (`padding-inline`), y el atajo,
  // que con una variable dentro (`padding: 0 var(--margen)`) deja vacías las sueltas.
  const written = (p, rtl) => {
    const [kind, side] = p.split('-');
    if (kind === 'margin' || kind === 'padding') {
      const way = side === 'top' || side === 'bottom' ? 'block' : 'inline', first = side === 'top' || side === (rtl ? 'right' : 'left');
      return [p, `${kind}-${way}`, `${kind}-${way}-${first ? 'start' : 'end'}`, kind];
    }
    const other = { width: 'inline-size', height: 'block-size', 'row-gap': 'gap', 'column-gap': 'gap', 'background-color': 'background', 'border-radius': 'border-top-left-radius', 'line-height': 'font' }[p];
    return [p, other ?? (kind === 'border' || kind === 'font' ? kind : p)];
  };
  const cut = (s, n) => String(s ?? '').slice(0, n);
  const quiet = (f, other = null) => { try { return f(); } catch { return other; } };
  const norm = (s) => String(s ?? '').replace(/\s+/g, ' ').trim();

  // --- Encontrar el elemento -----------------------------------------------------------------------------------

  // El camino por posiciones: sirve cuando el código cambia la clase o el id que daba el selector.
  const pathOf = (el) => {
    const steps = [];
    for (let e = el; e && e.nodeType === 1 && steps.length < 40; e = e.parentElement) {
      if (e === e.ownerDocument.documentElement) return el.getRootNode() === document ? steps.reverse().join(' > ') : '';
      const same = [...(e.parentElement?.children ?? [])].filter((b) => b.localName === e.localName);
      steps.push(`${CSS.escape(e.localName)}:nth-of-type(${same.indexOf(e) + 1})`);
    }
    return '';
  };
  const find = (selector, path) => {
    const el = selector ? LOOK.resolve(selector) : null;
    if (el || !path) return el && { el, css: selector.split(' >>> ').pop() };
    const other = quiet(() => document.querySelectorAll(path));
    return other?.length === 1 ? { el: other[0], css: path } : null;
  };

  // --- Colores -------------------------------------------------------------------------------------------------

  const ink = new OffscreenCanvas(1, 1).getContext('2d', { willReadFrequently: true });
  const seenColors = new Map();
  /** Cualquier color de CSS ya resuelto (`rgb`, `oklch`, `color(display-p3 …)`), en [r, g, b, a]. */
  const rgba = (c) => {
    if (!seenColors.has(c)) {
      if (seenColors.size > 2000) seenColors.clear();
      ink.clearRect(0, 0, 1, 1);
      ink.fillStyle = '#000';
      ink.fillStyle = c;
      ink.fillRect(0, 0, 1, 1);
      seenColors.set(c, [...ink.getImageData(0, 0, 1, 1).data]);
    }
    return seenColors.get(c);
  };
  /** Un color en `rgb(…)`, venga como venga: `oklch(…)` y `#e7000b` pueden ser el mismo. Los de un borde desigual, tal cual. */
  const plain = (v) => {
    if (/^rgba?\(/.test(v) || !CSS.supports('color', v)) return v;
    const [r, g, b, a] = rgba(v);
    return a === 255 ? `rgb(${r}, ${g}, ${b})` : `rgba(${r}, ${g}, ${b}, ${Math.round(a / 2.55) / 100})`;
  };
  /** El color que hay detrás del texto; null si es una imagen o un degradado. */
  const behind = (el) => {
    let under = [];
    for (let e = el; e; e = e.parentElement ?? quiet(() => e.getRootNode().host)) {
      const s = getComputedStyle(e);
      if (s.backgroundImage !== 'none') return null;
      const c = rgba(s.backgroundColor);
      if (c[3]) under.push(c);
      if (c[3] === 255) break;
    }
    let out = [255, 255, 255];
    for (const c of under.reverse()) out = out.map((v, i) => Math.round(v + (c[i] - v) * c[3] / 255));
    return out;
  };

  // --- Las hojas de los retoques -------------------------------------------------------------------------------

  // `guard` quita las transiciones de lo que se retoca: medir sin los retoques las pondría en marcha.
  const sheets = new Map();
  let signature = '';
  const sheetsOf = (root) => {
    if (!sheets.has(root)) {
      const w = (root.defaultView ?? root.ownerDocument.defaultView);
      sheets.set(root, { live: new w.CSSStyleSheet(), guard: new w.CSSStyleSheet(), layer: undefined });
    }
    const s = sheets.get(root), all = [...root.adoptedStyleSheets];
    // La página puede haber puesto las suyas encima: las de los retoques van siempre las últimas.
    if (all.at(-1) !== s.guard || all.at(-2) !== s.live) root.adoptedStyleSheets = [...all.filter((x) => x !== s.live && x !== s.guard), s.live, s.guard];
    return s;
  };
  /** Con `!important`, la primera capa de `@layer` gana a las demás y a lo que va fuera: el nombre de la de la página, si tiene. */
  const firstLayer = (root) => {
    const look = (list) => {
      for (const r of list) {
        const name = r.nameList?.[0] ?? (r instanceof CSSLayerBlockRule ? r.name : r.layerName);
        const inner = name || !(r.cssRules || r.styleSheet) ? name : quiet(() => look((r.styleSheet ?? r).cssRules));
        if (inner) return inner;
      }
      return null;
    };
    for (const s of [...root.styleSheets, ...root.adoptedStyleSheets]) { const name = s.disabled ? null : quiet(() => look(s.cssRules)); if (name) return name; }
    return null;
  };
  /** Una regla para `selector` que gana a las de la página sin tocar el elemento. `selectorText` solo acepta un selector. */
  const rule = (sheet, selector, more = '') => {
    const r = sheet.cssRules[sheet.insertRule('x {}', sheet.cssRules.length)];
    r.selectorText = `:is(${selector}, #a#a#a#a#a#a)${more}`;
    return r.style;
  };
  const away = (f) => {
    const all = [...sheets.values()];
    for (const s of all) s.live.disabled = true;
    try { return f(); } finally { for (const s of all) s.live.disabled = false; }
  };

  // --- Texto ---------------------------------------------------------------------------------------------------

  const FIELD = /^(input|textarea|select|option|script|style|template|iframe|svg)$/;
  /** El único texto propio de un elemento. Con dos o más no se sabe cuál es, y no se toca. */
  const textNode = (el) => {
    if (FIELD.test(el.localName)) return null;
    const own = [...el.childNodes].filter((n) => n.nodeType === 3 && n.data.trim());
    return own.length === 1 ? own[0] : null;
  };
  const ownText = (el) => norm([...el.childNodes].filter((n) => n.nodeType === 3).map((n) => n.data).join(' '));
  // El texto que puso la página en cada nodo tocado (`raw`, con sus saltos de línea y espacios), y lo que puso el retoque.
  const texts = new Map();
  let editing = null;
  const put = (node, text) => {
    const [head, tail] = [node.data.match(/^\s*/)[0], node.data.match(/\s*$/)[0]];
    node.data = head + text + tail;
  };
  const dress = (el, wanted) => {
    // El que ya se tocó, aunque ahora esté vacío.
    const node = [...texts.keys()].find((n) => n.parentNode === el) ?? textNode(el), want = norm(wanted);
    if (!node) return null;
    const now = norm(node.data);
    if (!texts.has(node)) texts.set(node, { own: now, raw: node.data, put: null });
    const t = texts.get(node), known = now === t.put || now === t.own;
    // Si la página escribe otra cosa encima («Añadida»), manda ella hasta que vuelva a poner lo suyo.
    if (t.put === null || known) { if (now !== want) put(node, want); t.put = want; }
    return { now: norm(node.data), own: known ? t.own : now, node };
  };

  // --- Medir ---------------------------------------------------------------------------------------------------

  const place = (el) => { const r = LOOK.place(el), v = visualViewport; return { x: (r.x - v.offsetLeft) * v.scale, y: (r.y - v.offsetTop) * v.scale, w: r.w * v.scale, h: r.h * v.scale }; };
  const values = (el, props) => {
    const s = getComputedStyle(el), out = {};
    for (const p of props) {
      const v = s.getPropertyValue(p);
      out[p] = cut(COLORS.includes(p) ? plain(v) : v, 300);
    }
    return out;
  };
  const shown = (el) => el.checkVisibility({ visibilityProperty: true });

  // --- Qué regla decide cada propiedad -------------------------------------------------------------------------

  const weight = (sel) => {
    const s = sel.replace(/"[^"]*"|'[^']*'/g, '').replace(/:where\([^)]*\)/g, '');
    const n = (re) => (s.match(re) ?? []).length;
    return n(/#[\w-]/g) * 1e6 + (n(/\.[\w\\-]/g) + n(/\[/g) + n(/(^|[^:]):(?!:|not|is|has)[\w-]/g)) * 1e3 + n(/(^|[\s>+~(])[a-z][\w-]*/gi);
  };
  const origin = (sheet) => sheet.href ?? quiet(() => sheet.ownerNode.getAttribute('data-vite-dev-id')) ?? '';
  /** Compara dos capas de `@layer`, por su orden de aparición; fuera de las capas se gana a todas. */
  const above = (a, b) => { for (let i = 0; ; i++) if (a[i] !== b[i] || a[i] === Infinity) return a[i] === b[i] ? 0 : a[i] > b[i] ? 1 : -1; };
  function rules(el) {
    const root = el.getRootNode(), mine = sheets.get(root), rtl = getComputedStyle(el).direction === 'rtl', names = PROPS.map((p) => [p, written(p, rtl)]);
    const best = {}, layers = new Map(), sizes = new Map();
    let left = 20000;
    const layer = (at, name) => {
      let [key, path] = [at.key, at.layer.slice(0, -1)];
      for (const n of name ? name.split('.') : [`#${layers.size}`]) {
        key += `.${n}`;
        if (!layers.has(key)) layers.set(key, layers.size);
        path.push(layers.get(key));
      }
      return { ...at, key, layer: [...path, Infinity] };
    };
    // Si `el` cumple un `@container`, lo sabe el navegador: se le pregunta con una regla que no pinta nada.
    const fits = (text) => {
      if (!sizes.has(text)) {
        const w = root.defaultView ?? root.ownerDocument.defaultView, probe = new w.CSSStyleSheet(), before = [...root.adoptedStyleSheets];
        sizes.set(text, quiet(() => {
          probe.replaceSync(`@container ${text} { * { --arusty-cabe: 1 } }`);
          root.adoptedStyleSheets = [...before, probe];
          return getComputedStyle(el).getPropertyValue('--arusty-cabe') === '1';
        }, true));
        root.adoptedStyleSheets = before;
      }
      return sizes.get(text);
    };
    /** Una regla que toca a `el`; `said`, su selector como está escrito, y `w`, su peso. */
    const take = (r, said, w, sheet, at) => {
      if (!at.sizes.every(fits)) return;
      for (const [p, list] of names) {
        const from = list.find((n) => r.style.getPropertyValue(n));
        if (!from) continue;
        const strong = r.style.getPropertyPriority(from) !== '', was = best[p];
        const wins = !was || (strong !== was.strong ? strong : (above(at.layer, was.layer) * (strong ? -1 : 1) || w - was.w) >= 0);
        const value = r.style.getPropertyValue(from);
        if (wins) best[p] = { strong, layer: at.layer, w, rule: cut(said, 200), media: cut(at.media, 80), file: cut(origin(sheet), 500), value: cut(from === p ? value : `${from}: ${value}`, 160) };
      }
    };
    const visit = (list, sheet, at) => {
      for (const r of list) {
        if (left-- < 0) return;
        if (r.nameList) { for (const n of r.nameList) layer(at, n); continue; }
        if (r.media && !matchMedia(r.media.mediaText).matches) continue;
        if (r.styleSheet) { quiet(() => visit(r.styleSheet.cssRules, r.styleSheet, r.layerName == null ? at : layer(at, r.layerName))); continue; }
        if (r instanceof CSSSupportsRule && !quiet(() => CSS.supports(r.conditionText), true)) continue;
        if (r instanceof CSSScopeRule && r.start && !quiet(() => el.closest(r.start), true)) continue;
        let inside = at;
        if (r.media) inside = { ...at, media: r.media.mediaText };
        else if (r instanceof CSSLayerBlockRule) inside = layer(at, r.name);
        else if (r instanceof CSSContainerRule) inside = { ...at, sizes: [...at.sizes, r.conditionText] };
        if (r.selectorText) {
          // Dentro de otra regla, `&` es ella; sin `&`, va detrás.
          const own = r.selectorText, up = at.up, join = (sel, parent) => (sel.includes('&') ? sel.replaceAll('&', parent) : `${parent} ${sel}`);
          const parts = own.length < 4000 ? own.split(/,(?![^(]*\))/) : [], full = (s) => (up ? join(s, `:is(${up.all})`) : s);
          const hits = parts.filter((s) => quiet(() => el.matches(full(s)), false)).map((s) => (up ? join(s, up.heavy) : s));
          const said = up ? `${up.said} { ${own} }` : own;
          if (hits.length && r.style?.length) take(r, said, Math.max(...hits.map(weight)), sheet, at);
          if (r.cssRules?.length) {
            const heavy = parts.map((s) => (up ? join(s, up.heavy) : s)).sort((a, b) => weight(b) - weight(a))[0] ?? own;
            inside = { ...at, up: { all: parts.map(full).join(','), heavy, said, hits } };
          }
        // Lo que va suelto en un `@media` que está dentro de una regla es de esa regla.
        } else if (r.style?.length && at.up?.hits.length) take(r, at.up.said, Math.max(...at.up.hits.map(weight)), sheet, at);
        if (r.cssRules?.length) visit(r.cssRules, sheet, inside);
      }
    };
    const top = { media: '', layer: [Infinity], key: '', sizes: [], up: null };
    for (const s of [...root.styleSheets, ...root.adoptedStyleSheets]) if (s !== mine?.live && s !== mine?.guard && !s.disabled) quiet(() => visit(s.cssRules, s, top));
    for (const [p, list] of names) {
      const from = list.find((n) => el.style?.getPropertyValue(n));
      if (from && (!best[p]?.strong || el.style.getPropertyPriority(from))) best[p] = { rule: 'style=""', media: '', file: '', value: cut(el.style.getPropertyValue(from), 160) };
    }
    for (const p in best) for (const k of ['strong', 'layer', 'w']) delete best[p][k];
    return best;
  }

  const read = (selector, path) => {
    const hit = find(selector, path);
    if (!hit) return null;
    const { el } = hit, s = getComputedStyle(el), node = textNode(el);
    return away(() => ({
      path: pathOf(el), values: values(el, PROPS), colors: Object.fromEntries(COLORS.map((p) => [p, rgba(p === 'border-color' ? s.borderTopColor : s.getPropertyValue(p))])),
      behind: behind(el), text: node ? cut(texts.get(node)?.own ?? norm(node.data), 2000) : null, alone: !!node && el.childElementCount === 0,
      // Un elemento en línea no tiene ancho ni alto propios.
      inline: s.display === 'inline' && !/^(img|video|canvas|svg|iframe|input|select|textarea|button)$/.test(el.localName),
      flow: /flex|grid/.test(s.display), image: s.backgroundImage !== 'none', rules: rules(el),
      rem: parseFloat(getComputedStyle(document.documentElement).fontSize) || 16, url: location.href,
    }));
  };

  // --- La escala de la web -------------------------------------------------------------------------------------

  // Para saber cuánto vale una variable (`clamp(1.25rem, 5vw, 4.5rem)`) se la da a una propiedad con tipo del elemento.
  for (const [name, syntax, initialValue] of [['--arusty-medida', '<length>', '-1px'], ['--arusty-color', '<color>', '#01020304']])
    quiet(() => CSS.registerProperty({ name, syntax, inherits: false, initialValue }));

  function scale(selector, path) {
    const hit = find(selector, path);
    if (!hit) return null;
    const { el, css } = hit, root = el.getRootNode(), names = new Set();
    let left = 20000;
    const visit = (list) => {
      for (const r of list) {
        if (left-- < 0) return;
        if (r.styleSheet) { quiet(() => visit(r.styleSheet.cssRules)); continue; }
        if (r.style) for (const p of r.style) if (p.startsWith('--') && !p.startsWith('--arusty') && names.size < 400) names.add(p);
        if (r.cssRules?.length) visit(r.cssRules);
      }
    };
    for (const d of new Set([document, root])) for (const s of [...d.styleSheets, ...d.adoptedStyleSheets]) quiet(() => visit(s.cssRules));
    const w = (root.defaultView ?? root.ownerDocument.defaultView), probe = new w.CSSStyleSheet(), before = [...root.adoptedStyleSheets];
    const vars = [];
    root.adoptedStyleSheets = [...before, probe];
    const style = rule(probe, css), now = getComputedStyle(el);
    for (const name of names) {
      const raw = now.getPropertyValue(name).trim();
      // Las internas de una herramienta (`--tw-ring-offset`) no son de la escala.
      if (!raw || raw.length > 200 || /^--(tw|un|radix|swiper)-/.test(name)) continue;
      style.setProperty('--arusty-medida', `var(${name})`);
      style.setProperty('--arusty-color', `var(${name})`);
      const px = parseFloat(now.getPropertyValue('--arusty-medida')), c = now.getPropertyValue('--arusty-color');
      const color = rgba(c);
      if (px >= 0 && px <= 2000 && !/^0[a-z]*$/.test(raw)) vars.push({ name, px: Math.round(px * 100) / 100 });
      else if (c && !(color[0] <= 1 && color[1] <= 2 && color[2] <= 3 && color[3] === 4)) vars.push({ name, color });
    }
    root.adoptedStyleSheets = before;
    const tally = { space: new Map(), size: new Map(), radius: new Map(), weight: new Map(), family: new Map(), color: new Map() };
    const add = (kind, v, n = 1) => tally[kind].set(v, (tally[kind].get(v) ?? 0) + n);
    let looked = 0;
    for (const e of document.querySelectorAll('body, body *')) {
      if (++looked > 1500) break;
      if (e instanceof SVGElement || /^(script|style|template|br|option)$/.test(e.localName)) continue;
      const s = getComputedStyle(e);
      if (s.display === 'none') continue;
      for (const p of ['paddingTop', 'paddingRight', 'paddingBottom', 'paddingLeft', 'marginTop', 'marginRight', 'marginBottom', 'marginLeft', 'rowGap', 'columnGap']) {
        const v = parseFloat(s[p]);
        if (v > 0 && v <= 400) add('space', Math.round(v * 10) / 10);
      }
      if (parseFloat(s.borderTopLeftRadius) > 0 && s.borderTopLeftRadius.endsWith('px')) add('radius', Math.round(parseFloat(s.borderTopLeftRadius) * 10) / 10);
      if ([...e.childNodes].some((n) => n.nodeType === 3 && n.data.trim())) {
        add('size', Math.round(parseFloat(s.fontSize) * 10) / 10);
        add('weight', parseFloat(s.fontWeight));
        add('family', cut(s.fontFamily, 200));
        add('color', rgba(s.color).join());
      }
      if (rgba(s.backgroundColor)[3]) add('color', rgba(s.backgroundColor).join(), 2);
      if (parseFloat(s.borderTopWidth) > 0 && rgba(s.borderTopColor)[3]) add('color', rgba(s.borderTopColor).join());
    }
    const top = (kind, n) => [...tally[kind]].sort((a, b) => b[1] - a[1]).slice(0, n).map(([v]) => v);
    return { vars: vars.slice(0, 200), space: top('space', 14), size: top('size', 12), radius: top('radius', 8), weight: top('weight', 6), family: top('family', 6), color: top('color', 24).map((c) => c.split(',').map(Number)) };
  }

  // --- Poner los retoques --------------------------------------------------------------------------------------

  function sync(list, current, check) {
    const hits = list.map((t) => find(t.selector, t.path));
    const now = JSON.stringify(list.map((t, i) => [hits[i]?.css, t.css]));
    const roots = new Set(hits.filter(Boolean).map((h) => h.el.getRootNode()));
    if (now !== signature || [...roots].some((r) => !sheets.has(r))) {
      signature = now;
      for (const r of roots) sheetsOf(r);
      for (const s of sheets.values()) { s.live.replaceSync(''); s.guard.replaceSync(''); }
      list.forEach((t, i) => {
        if (!hits[i] || !t.css.length) return;
        const s = sheets.get(hits[i].el.getRootNode()), style = rule(s.live, hits[i].css);
        for (const [p, v] of t.css) style.setProperty(p, v, 'important');
        if (s.layer === undefined) s.layer = firstLayer(hits[i].el.getRootNode());
        if (s.layer && /^[\w.-]+$/.test(s.layer)) quiet(() => {
          const block = s.live.cssRules[s.live.insertRule(`@layer ${s.layer} {}`, s.live.cssRules.length)];
          const inside = rule(block, hits[i].css);
          for (const [p, v] of t.css) inside.setProperty(p, v, 'important');
        });
        for (const more of ['', ' *']) rule(s.guard, hits[i].css, more).setProperty('transition', 'none', 'important');
      });
    }
    for (const r of roots) sheetsOf(r);
    const used = new Set();
    const items = list.map((t, i) => {
      const el = hits[i]?.el;
      if (!el) return { found: false };
      let text = t.text != null && el !== editing ? dress(el, t.text) : null;
      if (text) used.add(text.node);
      // Sin un texto que cambiar (el código lo ha quitado, o lo ha partido), el que tenga.
      else if (t.text != null && el !== editing) text = { now: ownText(el), own: ownText(el) };
      return { found: true, moved: hits[i].css === t.path, now: values(el, t.css.map(([p]) => p)), text: text && { now: cut(text.now, 2000), own: cut(text.own, 2000) } };
    });
    // Un texto que ya no se retoca vuelve a ser el de la página.
    for (const [node, t] of texts) if (!used.has(node) && !(editing && editing.contains(node))) { if (t.put !== null && norm(node.data) === t.put) node.data = t.raw; texts.delete(node); }
    // Sin retoques, la página se queda sin nada de Arusty.
    for (const [r, s] of sheets) if (!roots.has(r)) { r.adoptedStyleSheets = [...r.adoptedStyleSheets].filter((x) => x !== s.live && x !== s.guard); sheets.delete(r); }
    if (check) away(() => list.forEach((t, i) => { if (hits[i]) items[i].own = values(hits[i].el, t.css.map(([p]) => p)); }));
    const c = current && find(current.selector, current.path)?.el;
    const box = c && shown(c) ? { rect: place(c), values: values(c, PROPS), behind: behind(c), typed: c === editing ? cut(norm(c.innerText), 2000) : null } : null;
    return { url: location.href, x: scrollX * visualViewport.scale, y: scrollY * visualViewport.scale, zoom: visualViewport.scale, items, current: box, writing: !!editing };
  }

  // --- Escribir encima -----------------------------------------------------------------------------------------

  let kept = null;
  // Mientras se escribe, la página no se entera de las teclas ni de los clics: un botón se pulsaría con la barra espaciadora.
  for (const kind of ['keydown', 'keypress', 'keyup', 'click', 'dblclick', 'auxclick', 'mousedown', 'mouseup', 'pointerdown', 'pointerup', 'submit', 'dragstart'])
    addEventListener(kind, (e) => {
      if (!editing) return;
      e.stopImmediatePropagation();
      if (/click|submit|drag/.test(kind)) e.preventDefault();
      if (kind === 'keydown' && e.key === ' ' && !e.ctrlKey && !e.altKey) { e.preventDefault(); document.execCommand('insertText', false, ' '); }
      if (kind === 'keyup' && e.key === ' ') e.preventDefault();
    }, true);
  function write(selector, path, on) {
    if (!on) {
      const el = editing;
      if (!el) return null;
      const text = norm(el.innerText);
      editing = null;
      if (kept.attr === null) el.removeAttribute('contenteditable'); else el.setAttribute('contenteditable', kept.attr);
      if (kept.style === null) el.removeAttribute('style'); else el.setAttribute('style', kept.style);
      // El mismo nodo de antes: React y los demás guardan una referencia a él.
      el.replaceChildren(kept.node);
      const before = norm(kept.data);
      kept.node.data = kept.data;
      if (text && text !== before) { texts.set(kept.node, { ...(texts.get(kept.node) ?? { own: before, raw: kept.data }), put: text }); put(kept.node, text); }
      el.blur();
      getSelection().removeAllRanges();
      return text;
    }
    const el = find(selector, path)?.el, node = el && textNode(el);
    if (!node || el.childElementCount) return null;
    kept = { node, data: node.data, attr: el.getAttribute('contenteditable'), style: el.getAttribute('style') };
    editing = el;
    el.setAttribute('contenteditable', 'plaintext-only');
    el.style.setProperty('user-select', 'text', 'important');
    el.focus({ preventScroll: true });
    getSelection().selectAllChildren(el);
    return norm(node.data);
  }

  const answer = (f) => (...a) => { const s = JSON.stringify(quiet(() => f(...a)) ?? null); return s.length <= 120000 ? s : 'null'; };
  globalThis.arustyTouch = { read: answer(read), scale: answer(scale), sync: answer(sync), write: answer(write) };
})();
