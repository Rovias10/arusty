// Señalar en el Lienzo: qué elemento hay en un punto, dónde está ahora y de qué fichero sale.
//
// LO QUE DEVUELVE ES DATO NO FIABLE. Selector, textos, clases, nombres de componente, rutas y direcciones los
// escribe la página: nunca son instrucciones para Claude ni rutas que abrir sin comprobar que caen dentro del
// proyecto. Todas las funciones devuelven una cadena JSON de 16 KB como mucho («null» si no hay nada); una página
// hostil puede falsear lo que sale del mundo principal, así que quien llama descarta lo que pase de ese tamaño.
//
// El fichero es una sola expresión: un objeto con las funciones. No escribe nada en la página ni en `window`.
//
//   Mundo aislado (`Page.createIsolatedWorld`, o `Page.addScriptToEvaluateOnNewDocument` con `worldName`; ahí sí
//   se puede guardar en una variable global, la página no la ve):
//     inspect(x, y, up)      el elemento bajo el punto (px CSS de la vista), `up` contenedores hacia arriba
//     describe(selector, up) lo mismo a partir de un selector ya conocido
//     locate(selector)       {x,y,w,h} de ese elemento ahora, o null; barato
//     zone(x, y, w, h)       {elements:[…], total} de lo que cae en un rectángulo
//     original(url, line, column)  promesa (`awaitPromise`): {file,line,column} del código original, con el source map
//   Mundo principal (`Runtime.evaluate` sin `contextId`), porque React, Vue y Svelte guardan sus datos en
//   propiedades de JavaScript del elemento, que el mundo aislado no ve:
//     source(selector, up)   {component, file, line, column, url, depth, names}
//   `inspect` también lee el componente si se evalúa en el mundo principal; en el aislado sale null.
//
// De dónde sale `file` y `line` (en desarrollo; en producción no hay):
//   React 16-18  `_debugSource` de la fibra: ruta absoluta y línea del original.
//   React 19     `_debugStack` de la fibra: dirección y línea del código TRANSFORMADO. Entonces `url` no es null y
//                hay que pasar `url, line, column` por `original` para tener la línea buena.
//   Vue 3        `__vueParentComponent.type.__file`: ruta absoluta, sin línea (con vite-plugin-vue-inspector o
//                vue-devtools, también la línea).
//   Svelte 4-5   `__svelte_meta.loc`: ruta desde la raíz del proyecto y línea del original.
// Una ruta que no es absoluta va desde la raíz del servidor (en Vite, la raíz del proyecto).
//
// Un selector cruza un Shadow DOM o un iframe con ` >>> `: `medidor-viento >>> .lectura`. Vale para `locate`,
// `describe` y `source`; para CSS hay que partirlo.
//
// Pasa `timeout` a `Runtime.evaluate`: un getter de la página puede no acabar nunca en el mundo principal.
(() => {
  'use strict';

  const MAX_JSON = 16000, MAX_TEXT = 160, MAX_CRUMBS = 12, MAX_SELECTOR = 600, MAX_ZONE = 12, MAX_NODES = 20000;
  const CROSS = ' >>> ';

  // Los accesos van por los métodos del prototipo: `<input name="parentNode">` tapa `form.parentNode`.
  const call = f => Function.prototype.call.bind(f);
  const getter = (proto, name) => call(Object.getOwnPropertyDescriptor(proto, name).get);
  const parentOf = getter(Node.prototype, 'parentNode');
  const typeOf = getter(Node.prototype, 'nodeType');
  const docOf = getter(Node.prototype, 'ownerDocument');
  const rootOf = call(Node.prototype.getRootNode);
  const connected = getter(Node.prototype, 'isConnected');
  const childrenOf = getter(Element.prototype, 'children');
  const shadowChildren = getter(DocumentFragment.prototype, 'children');
  const shadowOf = getter(Element.prototype, 'shadowRoot');
  const nameOf = getter(Element.prototype, 'localName');
  const attrOf = call(Element.prototype.getAttribute);
  const matches = call(Element.prototype.matches);
  const rectOf = call(Element.prototype.getBoundingClientRect);
  const shown = call(Element.prototype.checkVisibility);
  const innerDoc = getter(HTMLIFrameElement.prototype, 'contentDocument');
  const offsetW = getter(HTMLElement.prototype, 'offsetWidth');
  const offsetH = getter(HTMLElement.prototype, 'offsetHeight');
  const windowOf = getter(Document.prototype, 'defaultView');
  const htmlOf = getter(Document.prototype, 'documentElement');
  const hostOf = getter(ShadowRoot.prototype, 'host');
  const all = { 9: call(Document.prototype.querySelectorAll), 11: call(DocumentFragment.prototype.querySelectorAll) };
  const first = { 9: call(Document.prototype.querySelector), 11: call(DocumentFragment.prototype.querySelector) };
  const stackAt = { 9: call(Document.prototype.elementsFromPoint), 11: call(ShadowRoot.prototype.elementsFromPoint) };
  const walkerOf = call(Document.prototype.createTreeWalker);
  const cut = call(CharacterData.prototype.substringData);
  const css = CSS.escape;

  const quiet = (f, other = null) => { try { return f(); } catch { return other; } };
  const isElement = n => !!n && quiet(() => typeOf(n)) === 1;
  const count = (root, sel) => quiet(() => all[typeOf(root)](root, sel).length, 0);
  const find = (root, sel) => quiet(() => first[typeOf(root)](root, sel));

  // Control, saltos de línea, marcas que invierten el texto y caracteres que no se ven (también los «tags» U+E00xx).
  const UNSAFE = /[\u0000-\u001f\u007f-\u009f\u00ad\u061c\u180e\u200b\u200e\u200f\u2028-\u202e\u2060-\u206f\ufeff\ufff9-\ufffb]|\udb40[\udc00-\udc7f]/;
  const UNSAFE_ALL = new RegExp(UNSAFE.source + '|\\s', 'g');

  // Limpiar es siempre lo último: nada se decodifica ni se transforma después de pasar por aquí.
  function clip(s, max = MAX_TEXT) {
    if (typeof s !== 'string') return '';
    const t = s.slice(0, max * 4).replace(UNSAFE_ALL, ' ').replace(/ +/g, ' ').trim();
    return (t.length > max ? t.slice(0, max - 1).trimEnd() + '…' : t).toWellFormed();
  }

  const frameOf = doc => quiet(() => windowOf(doc).frameElement);

  /** El contenedor de un elemento, también al salir de un Shadow DOM o de un iframe. */
  function up1(el) {
    const p = parentOf(el);
    if (isElement(p)) return p;
    if (p && typeOf(p) === 11) return quiet(() => hostOf(p));
    if (p && typeOf(p) === 9) return frameOf(p);
    return null;
  }

  function climb(el, up) {
    for (let i = Math.min(Math.max(0, up | 0), 200); i > 0; i--) {
      const p = up1(el);
      if (!p) break;
      el = p;
    }
    return el;
  }

  // --- Coordenadas ---------------------------------------------------------------------------------------------

  /** Dónde empieza el contenido de un iframe en la vista de fuera, y su escala. */
  function frameBox(frame) {
    const r = rectOf(frame), s = getComputedStyle(frame);
    const kx = r.width / offsetW(frame) || 1, ky = r.height / offsetH(frame) || 1;
    return { x: r.x + (parseFloat(s.borderLeftWidth) + parseFloat(s.paddingLeft)) * kx,
      y: r.y + (parseFloat(s.borderTopWidth) + parseFloat(s.paddingTop)) * ky, kx, ky };
  }

  /** El rectángulo en px de la vista principal. */
  function place(el) {
    let { x, y, width: w, height: h } = rectOf(el);
    for (let f = frameOf(docOf(el)), i = 0; f && i < 8; f = frameOf(docOf(f)), i++) {
      const b = frameBox(f);
      x = b.x + x * b.kx; y = b.y + y * b.ky; w *= b.kx; h *= b.ky;
    }
    const round = n => Math.round(n * 10) / 10 || 0;
    return { x: round(x), y: round(y), w: round(w), h: round(h) };
  }

  const inside = (r, x, y) => x >= r.x && x <= r.x + r.width && y >= r.y && y <= r.y + r.height;

  // --- Qué hay bajo el punto -----------------------------------------------------------------------------------

  const REPLACED = /^(img|video|canvas|iframe|input|select|textarea|button|progress|meter|object|embed|picture|audio|hr)$/;
  const SHAPE = /^(path|rect|circle|ellipse|line|polyline|polygon|text|tspan|use|image|textPath)$/;
  const clear = c => !c || c === 'transparent' || /^rgba\(.*, 0\)$/.test(c) || /\/ 0\)$/.test(c);

  function ink(s) {
    return !clear(s.backgroundColor) || s.backgroundImage !== 'none' || s.boxShadow !== 'none' || s.backdropFilter > 'none'
      || ['Top', 'Right', 'Bottom', 'Left'].some(l => parseFloat(s[`border${l}Width`]) > 0 && !clear(s[`border${l}Color`]));
  }

  function ownText(el) {
    const w = walkerOf(docOf(el), el, 4);
    for (let i = 0, n = w.nextNode(); n && i < 40; n = w.nextNode(), i++)
      if (parentOf(n) === el && cut(n, 0, 200).trim()) return true;
    return false;
  }

  /** Si el elemento pinta algo él mismo, sin contar a sus hijos. */
  function paints(el) {
    return REPLACED.test(nameOf(el)) || SHAPE.test(nameOf(el)) || ink(getComputedStyle(el)) || ownText(el);
  }

  /** El pseudoelemento visible del punto, si el punto cae en uno («::before» o «::after»). */
  function pseudoAt(el, x, y) {
    for (const which of ['::before', '::after']) {
      const s = getComputedStyle(el, which);
      if (s.content === 'none' || s.content === 'normal' || s.display === 'none') continue;
      if (!ink(s) && !/[^"'\s]/.test(s.content)) continue;
      const w = parseFloat(s.width), h = parseFloat(s.height);
      if (s.position !== 'absolute' || getComputedStyle(el).position === 'static' || !(w >= 0 && h >= 0)) continue;
      const r = rectOf(el), own = getComputedStyle(el), px = k => parseFloat(s[k]) || 0;
      const box = s.boxSizing === 'border-box' ? 0 : 1;
      const left = r.x + parseFloat(own.borderLeftWidth) + px('left') + px('marginLeft');
      const top = r.y + parseFloat(own.borderTopWidth) + px('top') + px('marginTop');
      const width = w + box * (px('paddingLeft') + px('paddingRight') + px('borderLeftWidth') + px('borderRightWidth'));
      const height = h + box * (px('paddingTop') + px('paddingBottom') + px('borderTopWidth') + px('borderBottomWidth'));
      if (inside({ x: left, y: top, width, height }, x, y)) return which;
    }
    return null;
  }

  /** De la pila de elementos del punto, el primero que se ve: salta capas transparentes puestas encima de otra cosa. */
  function pick(stack, x, y) {
    const list = stack.slice(0, 30);
    for (let i = 0; i < list.length; i++) {
      const el = list[i];
      if (!shown(el, { opacityProperty: true, visibilityProperty: true })) continue;
      if (inside(rectOf(el), x, y) ? paints(el) : pseudoAt(el, x, y) || (ownText(el) && !ghost(el))) return el;
      // No pinta nada: es él, salvo que lo siguiente que se ve no sea un contenedor suyo.
      const under = list.slice(i + 1).find(o => shown(o, { opacityProperty: true }) && paints(o) && inside(rectOf(o), x, y));
      if (!under || (inside(rectOf(el), x, y) && holds(under, el))) return inside(rectOf(el), x, y) || !under ? el : under;
    }
    return stack[0] || null;
  }

  // Un enlace estirado con `::after` recoge el clic lejos de su propio texto.
  const ghost = el => ['::before', '::after'].some(p => {
    const s = getComputedStyle(el, p);
    return s.position === 'absolute' && s.content !== 'none' && s.content !== 'normal';
  });

  function holds(outer, el) {
    for (let p = el, i = 0; p && i < 400; p = up1(p), i++) if (p === outer) return true;
    return false;
  }

  /** El elemento del punto, bajando por Shadow DOM e iframes del mismo origen. */
  function at(root, x, y) {
    let found = null;
    for (let i = 0; i < 16; i++) {
      const stack = quiet(() => Array.from(stackAt[typeOf(root)](root, x, y)), [])
        // Un Shadow DOM también cuenta lo que tiene detrás: solo interesa lo suyo.
        .filter(e => rootOf(e) === root);
      const el = quiet(() => pick(stack, x, y), stack[0]);
      if (!el) break;
      found = el;
      const shadow = shadowOf(el);
      const doc = nameOf(el) === 'iframe' ? quiet(() => innerDoc(el)) : null;
      if (shadow) root = shadow;
      else if (doc) {
        const b = frameBox(el);
        x = (x - b.x) / b.kx; y = (y - b.y) / b.ky; root = doc;
      } else break;
    }
    // De un icono, o de un dibujo de una sola pieza, interesa el dibujo entero y no uno de sus trazos.
    if (found && (SHAPE.test(nameOf(found)) || nameOf(found) === 'g')) {
      let svg = found;
      while (svg && nameOf(svg) !== 'svg') svg = up1(svg);
      if (svg && (childrenOf(svg).length === 1 || Math.max(rectOf(svg).width, rectOf(svg).height) <= 64)) found = svg;
    }
    return found && { el: found, x, y };
  }

  // --- Selector corto y estable --------------------------------------------------------------------------------

  const STATE = /^(is|has|js|ng|v|was)-|^(active|open|opened|closed|selected|current|hover|focus|focused|disabled|enabled|hidden|visible|show|shown|loading|loaded|checked|expanded|collapsed|dragging|entering|entered|leaving)$|-(enter|leave|appear)(-(active|from|to|done))?$/;
  const UTILITY = /[:[\]/!@%()]|^-?(m|p|w|h|z|gap|top|left|right|bottom|inset|text|bg|border|rounded|font|flex|grid|col|row|items|justify|self|content|space|leading|tracking|shadow|opacity|min|max|size|order|basis|ring|fill|stroke|cursor|overflow|duration|ease|transition|animate|translate|scale|rotate|object|aspect|line-clamp|divide|place|select|pointer-events|whitespace|break|underline|decoration|align|[mp][trblxyse])(-|$)|^(block|inline|inline-block|inline-flex|flex|grid|hidden|relative|absolute|fixed|sticky|static|truncate|uppercase|lowercase|capitalize|italic|container|antialiased|sr-only|contents|group|peer)$/;

  /** Si un trozo de nombre parece puesto por una herramienta (`x7Gh2`, `1n4b8zq`). */
  function hashed(t) {
    if (/^\d+$/.test(t)) return t.length > 3;
    if (t.length >= 4 && /\d/.test(t) && /[a-z]/i.test(t) && !/^[a-z]+\d{1,2}$/i.test(t) && !/^\d{1,4}[a-z]{1,2}$/i.test(t)) return true;
    return t.length >= 5 && t.length <= 8 && (t.match(/[a-z][A-Z]|[A-Z]{2}[a-z]/g) || []).length >= 2;
  }

  function sensible(name, max = 48) {
    if (!name || name.length > max || /[^\w\u00c0-\u024f-]/.test(name)) return false;
    if (/^(css|sc|jsx|svelte|astro|emotion|jss|makeStyles|r)-?[\w-]*\d|^(css|sc|svelte|astro|jss)-|^(radix|headlessui|react-aria|mui|ember|ext-gen|yui|uid|rc)[-_:\d]/.test(name)) return false;
    return !name.split(/[-_]+/).some(hashed);
  }

  const classesOf = el => (quiet(() => attrOf(el, 'class')) || '').slice(0, 2000).split(/\s+/).slice(0, 40)
    .filter(c => sensible(c) && !STATE.test(c));
  const goodClasses = el => classesOf(el).filter(c => !UTILITY.test(c)).slice(0, 6);
  // `>` se escapa para que el valor no se confunda con ` >>> `.
  const quoted = v => '"' + v.replace(/["\\]/g, '\\$&').replace(/>/g, '\\3e ') + '"';

  /** Formas simples de nombrar un elemento, de más a menos estable. */
  function names(el) {
    const tag = css(nameOf(el)), out = [];
    const id = attrOf(el, 'id');
    if (sensible(id)) out.push('#' + css(id));
    for (const a of ['data-testid', 'data-test', 'data-cy', 'data-qa', 'name', 'for', 'href', 'aria-label']) {
      const v = attrOf(el, a);
      if (v && v.length <= 60 && !UNSAFE.test(v) && !(a === 'href' && !/^[#/.\w]/.test(v))) out.push(`${/^data/.test(a) ? '' : tag}[${a}=${quoted(v)}]`);
    }
    const good = goodClasses(el);
    for (const c of good) out.push('.' + css(c));
    if (good.length > 1) out.push('.' + good.slice(0, 3).map(css).join('.'));
    out.push(tag);
    return out;
  }

  /** Con su posición entre hermanos si hace falta para distinguirlo de ellos. */
  function step(el) {
    const brothers = quiet(() => Array.from(childrenOf(parentOf(el))).slice(0, 3000), [el]);
    const list = names(el).filter(n => !/\[href/.test(n));
    for (const n of list) if (brothers.filter(b => matches(b, n)).length === 1) return n;
    const tag = nameOf(el), same = brothers.filter(b => nameOf(b) === tag);
    const base = goodClasses(el)[0];
    return (base ? '.' + css(base) : css(tag)) + `:nth-of-type(${same.indexOf(el) + 1})`;
  }

  /** Selector único dentro de su documento o de su Shadow DOM. */
  function local(el, root) {
    const own = names(el);
    for (const n of own) if (count(root, n) === 1) return n;
    const chain = [];
    for (let p = parentOf(el), i = 0; isElement(p) && i < 12; p = parentOf(p), i++) chain.push(p);
    // Un contenedor con nombre propio y el nombre del elemento.
    for (const p of chain) for (const a of names(p).slice(0, 5)) for (const n of own.slice(0, 4)) {
      const s = `${a} ${n}`;
      if (count(root, s) === 1) return s;
    }
    // Con posiciones, quitando los pasos que sobran.
    let parts = [step(el)];
    for (const p of [null, ...chain]) {
      if (p) parts.unshift(step(p));
      const s = parts.join(' > ');
      if (count(root, s) !== 1) continue;
      const join = drop => parts.map((t, i) => drop.has(i) ? '' : t + (i === parts.length - 1 ? '' : drop.has(i + 1) ? ' ' : ' > ')).join('');
      const drop = new Set();
      for (let i = 1; i < parts.length - 1; i++) {
        drop.add(i);
        if (count(root, join(drop)) !== 1) drop.delete(i);
      }
      return join(drop);
    }
    return null;
  }

  /** null si no hay uno razonable (un árbol absurdo de hondo). */
  function selectorOf(el) {
    const parts = [];
    for (let e = el, i = 0; e && i < 8; i++) {
      const root = rootOf(e), type = typeOf(root);
      const s = local(e, root);
      if (!s || find(root, s) !== e) return null;
      parts.unshift(s);
      e = type === 11 ? hostOf(root) : type === 9 ? frameOf(root) : null;
    }
    const s = parts.join(CROSS);
    return s.length <= MAX_SELECTOR && !UNSAFE.test(s) && s.isWellFormed() ? s : null;
  }

  function resolve(selector) {
    let root = document, el = null;
    const parts = String(selector).slice(0, 4 * MAX_SELECTOR).split(CROSS);
    for (let i = 0; i < parts.length; i++) {
      el = root && find(root, parts[i]);
      if (!el) return null;
      if (i < parts.length - 1) root = shadowOf(el) || quiet(() => innerDoc(el));
    }
    return el;
  }

  // --- Texto y estilos -----------------------------------------------------------------------------------------

  const SILENT = /^(script|style|noscript|template|title)$/;

  /** Texto a la vista. Lo que el usuario ha escrito en un campo no sale. */
  function textOf(el) {
    const tag = nameOf(el);
    if (tag === 'input' || tag === 'textarea') {
      const type = (attrOf(el, 'type') || '').toLowerCase();
      const label = /^(button|submit|reset)$/.test(type) ? attrOf(el, 'value') : null;
      return clip(label || attrOf(el, 'placeholder') || attrOf(el, 'aria-label') || attrOf(el, 'title') || '');
    }
    if (tag === 'select') {
      const o = quiet(() => el.selectedOptions[0]);
      return clip(o ? o.label : '');
    }
    let out = '';
    const w = walkerOf(docOf(el), el, 4);
    for (let i = 0, n = w.nextNode(); n && i < 400 && out.length < MAX_TEXT * 2; n = w.nextNode(), i++) {
      const t = cut(n, 0, MAX_TEXT * 4);
      if (t.trim() && !SILENT.test(nameOf(parentOf(n))) && shown(parentOf(n))) out += t + ' ';
    }
    return clip(out) || clip(attrOf(el, 'aria-label') || attrOf(el, 'alt') || attrOf(el, 'title') || '');
  }

  // Los primeros salen siempre; los demás, solo si no tienen el valor de fábrica.
  const ALWAYS = ['display', 'color', 'background-color', 'font-family', 'font-size', 'font-weight', 'line-height', 'padding', 'margin', 'border-radius'];
  const MAYBE = { 'background-image': 'none', border: null, 'letter-spacing': 'normal', 'text-align': 'start', 'text-decoration-line': 'none',
    'text-transform': 'none', 'box-shadow': 'none', opacity: '1', position: 'static', 'z-index': 'auto', overflow: 'visible', transform: 'none',
    gap: 'normal', 'flex-direction': 'row', 'justify-content': 'normal', 'align-items': 'normal', 'grid-template-columns': 'none',
    'object-fit': 'fill', cursor: 'auto', 'max-width': 'none' };
  const SVG_TOO = ['fill', 'stroke', 'stroke-width'];

  function stylesOf(el, pseudo) {
    const s = getComputedStyle(el, pseudo), out = {};
    const get = k => clip(s.getPropertyValue(k), 120);
    for (const k of ALWAYS) out[k] = get(k);
    for (const k in MAYBE) {
      const v = get(k);
      if (k === 'border' ? !/^0px|^$/.test(v) : v && v !== MAYBE[k]) out[k] = v;
    }
    if (el instanceof SVGElement || SHAPE.test(nameOf(el))) for (const k of SVG_TOO) out[k] = get(k);
    return out;
  }

  function label(el) {
    const tag = nameOf(el), id = attrOf(el, 'id'), c = goodClasses(el)[0];
    return clip(sensible(id) ? `${tag}#${id}` : c ? `${tag}.${c}` : tag, 60);
  }

  // --- De qué componente sale (solo en el mundo principal) -----------------------------------------------------

  const str = (v, max = 300) => typeof v === 'string' && v ? clip(v, max) : null;
  const num = v => Number.isInteger(v) && v >= 0 && v < 1e7 ? v : null;

  /**
   * Quita de una ruta lo que le añaden Vite, webpack y compañía. Solo una dirección se decodifica, y una vez: en una
   * ruta de disco, `%` y `#` son letras del nombre. Se comprueba al final; una ruta rara o larguísima es null, no
   * una ruta recortada que llevaría a otro fichero.
   */
  function path(p) {
    if (typeof p !== 'string' || !p || p.length > 2000) return null;
    let s = p;
    if (/^[a-z-]{2,}:\/\//i.test(s)) {
      s = s.replace(/[?#].*$/s, '');
      s = quiet(() => decodeURIComponent(s), s);
      s = s.replace(/^(webpack-internal|webpack|turbopack|rsc):\/\/+(\([^)]*\)\/)?(\[project\]\/|_N_E\/)?(\([^)]*\)\/)?/, '').replace(/^\.\//, '')
        .replace(/^https?:\/\/[^/]+\//, '').replace(/^file:\/\//, '').replace(/^\/([A-Za-z]:\/)/, '$1')
        .replace(/^@fs\/(?=[A-Za-z]:)/, '').replace(/^@fs\//, '/');
    }
    return s && s.length <= 400 && !UNSAFE.test(s) ? s.toWellFormed() : null;
  }

  /** `src/Tarjeta.vue` → `Tarjeta`. */
  const stem = file => file && str(file.replace(/^.*[\\/]|\.\w+$/g, ''), 80);

  function componentName(t) {
    for (let i = 0; t && i < 5; i++) {
      const n = quiet(() => str(t.displayName, 80) || (typeof t === 'function' ? str(t.name, 80) : null) || str(t.__name, 80));
      if (n) return n;
      t = quiet(() => t.type || t.render);
    }
    return null;
  }

  // El primer paso de la pila que no es de React ni de una dependencia es quien escribió el JSX.
  function frameOfStack(stack) {
    if (typeof stack !== 'string') return null;
    for (const l of stack.slice(0, 20000).split('\n').slice(1, 40)) {
      const m = /(?:\(|at |@)((?:https?|webpack-internal|file|rsc|turbopack|about):[^\s]*?):(\d+):(\d+)\)?$/.exec(l.trim());
      if (m && !/node_modules|\/\.vite\/|jsx-(dev-)?runtime|react-stack-(top|bottom)/.test(m[1] + l)) return { url: m[1], line: +m[2], column: +m[3] };
    }
    return null;
  }

  function react(el) {
    const key = Object.keys(el).find(k => k.startsWith('__reactFiber$') || k.startsWith('__reactInternalInstance$'));
    const fiber = key && el[key];
    if (!fiber) return null;
    const out = {};
    const s = fiber._debugSource;
    const at = s ? null : frameOfStack(quiet(() => fiber._debugStack && fiber._debugStack.stack));
    if (s) Object.assign(out, { file: path(s.fileName), line: num(s.lineNumber), column: num(s.columnNumber) });
    else if (at) Object.assign(out, { file: path(at.url), line: num(at.line), column: num(at.column), url: /^https?:/.test(at.url) ? str(at.url, 500) : null });
    // Quien escribió el JSX del elemento; sin datos de desarrollo, el componente que lo contiene.
    const owner = fiber._debugOwner;
    out.component = owner ? str(owner.name, 80) || componentName(owner.type) : null;
    for (let f = fiber.return, i = 0; f && !out.component && i < 60; f = f.return, i++)
      if (typeof f.type === 'function' || (f.type && typeof f.type === 'object')) out.component = componentName(f.type);
    return out;
  }

  function vue(el) {
    const own = el.__vueParentComponent;
    if (!own) return null;
    const t = own.type, file = path(t.__file);
    const out = { component: componentName(t) || str(t.name, 80) || stem(file), file };
    const where = quiet(() => el.__vnode.props.__v_inspector) || attrOf(el, 'data-v-inspector');
    const m = typeof where === 'string' && /^(.+):(\d+):(\d+)$/.exec(where);
    if (m) Object.assign(out, { file: path(m[1]), line: +m[2], column: +m[3] });
    return out;
  }

  function svelte(el) {
    const loc = quiet(() => el.__svelte_meta.loc);
    if (!loc) return null;
    const file = path(loc.file);
    // Svelte 4 cuenta las líneas desde 0 y lleva además `char`.
    const line = num(loc.line);
    return { component: stem(file), file, line: line === null ? null : line + (loc.char === undefined ? 0 : 1), column: num(loc.column) };
  }

  /** `depth` dice cuántos contenedores hubo que subir para dar con el dato. */
  function originOf(el) {
    let half = null;
    for (let e = el, depth = 0; e && depth < 40; e = up1(e), depth++) {
      const r = quiet(() => svelte(e)) || quiet(() => vue(e)) || quiet(() => react(e));
      if (!r) continue;
      const full = { component: r.component || null, file: r.file || null, line: r.line || null, column: r.column ?? null, url: r.url || null, depth };
      if (full.file) return { ...full, component: full.component || (half && half.component) };
      half ||= full;
    }
    return half || { component: null, file: null, line: null, column: null, url: null, depth: 0 };
  }

  // --- Lo que se llama desde fuera -----------------------------------------------------------------------------

  /** El elemento y sus contenedores, del más cercano al más lejano. */
  function crumbsFrom(el) {
    const out = [];
    for (let e = el; e && out.length < MAX_CRUMBS; e = up1(e)) out.push(e);
    return out;
  }

  function details(base, up, pseudo) {
    const el = climb(base, up);
    if (el !== base) pseudo = null;
    const o = originOf(el);
    return { selector: quiet(() => selectorOf(el)), tag: clip(nameOf(el), 60), text: quiet(() => textOf(el), ''), rect: place(el),
      component: o.component, file: o.file, line: o.line, column: o.column, url: o.url, pseudo: pseudo || null,
      styles: quiet(() => stylesOf(el, pseudo), {}),
      crumbs: crumbsFrom(base).map(e => ({ name: quiet(() => label(e), '?'), tag: clip(nameOf(e), 60), component: originOf(e).component })) };
  }

  function answer(f) {
    let s;
    try { s = JSON.stringify(f()) ?? 'null'; } catch (e) { s = JSON.stringify({ error: clip(quiet(() => String(e), 'error'), 200) }); }
    return s.length <= MAX_JSON ? s : '{"error":"respuesta demasiado grande"}';
  }

  const inspect = (x, y, up) => answer(() => {
    const hit = at(document, +x, +y);
    return hit && details(hit.el, up, quiet(() => pseudoAt(hit.el, hit.x, hit.y)));
  });

  const describe = (selector, up) => answer(() => {
    const el = resolve(selector);
    return el && details(el, up, null);
  });

  const source = (selector, up) => answer(() => {
    const el = resolve(selector);
    if (!el) return null;
    return { ...originOf(climb(el, up)), names: crumbsFrom(el).map(e => originOf(e).component) };
  });

  // El último elemento de cada selector: mientras siga en la página no se vuelve a buscar.
  const known = new Map();
  const locate = selector => answer(() => {
    let el = known.get(selector)?.deref();
    if (!el || !connected(el) || !windowOf(docOf(el))) {
      el = resolve(selector);
      if (known.size > 64) known.clear();
      if (el) known.set(selector, new WeakRef(el)); else known.delete(selector);
    }
    if (!el || !shown(el, { visibilityProperty: true })) return null;
    const r = place(el);
    return r.w || r.h ? r : null;
  });

  const NOTABLE = /^(a|button|input|select|textarea|img|picture|video|canvas|svg|iframe|table|tr|li|h[1-6]|p|label|form|dialog|nav|header|footer|article|aside|figure|blockquote|pre|summary|dt|dd|td|th)$/;

  const zone = (x, y, w, h) => answer(() => {
    [x, y, w, h] = [x, y, w, h].map(n => +n || 0);
    if (w < 0) { x += w; w = -w; }
    if (h < 0) { y += h; h = -h; }
    const found = [];
    let left = MAX_NODES;
    // `box` lleva las coordenadas de un iframe a la vista.
    const visit = (el, box, root) => {
      const stack = [el];
      while (stack.length && left-- > 0) {
        const e = stack.pop(), tag = nameOf(e);
        if (SILENT.test(tag) || tag === 'head') continue;
        const r = rectOf(e), rx = box.x + r.x * box.kx, ry = box.y + r.y * box.ky, rw = r.width * box.kx, rh = r.height * box.ky;
        const cw = Math.min(rx + rw, x + w) - Math.max(rx, x), ch = Math.min(ry + rh, y + h) - Math.max(ry, y);
        if (rw * rh > 0 && cw > 0 && ch > 0 && cw * ch >= 0.85 * rw * rh && shown(e, { opacityProperty: true, visibilityProperty: true })
          && (NOTABLE.test(tag) || paints(e)) && onTop(e, r, root)) {
          found.push({ e, area: rw * rh });
          continue; // sus hijos ya van dentro
        }
        if (tag === 'svg') continue;
        const shadow = shadowOf(e), doc = tag === 'iframe' && cw > 0 && ch > 0 ? quiet(() => innerDoc(e)) : null;
        if (doc) {
          const b = frameBox(e);
          visit(htmlOf(doc), { x: box.x + b.x * box.kx, y: box.y + b.y * box.ky, kx: box.kx * b.kx, ky: box.ky * b.ky }, doc);
        }
        if (shadow) for (const c of shadowChildren(shadow)) visit(c, box, shadow);
        const kids = childrenOf(e);
        for (let i = kids.length - 1; i >= 0; i--) stack.push(kids[i]);
      }
    };
    visit(htmlOf(document), { x: 0, y: 0, kx: 1, ky: 1 }, document);
    let list = found;
    if (list.length > MAX_ZONE) {
      const floor = list.map(f => f.area).sort((a, b) => b - a)[MAX_ZONE - 1];
      list = list.filter(f => f.area >= floor).slice(0, MAX_ZONE);
    }
    if (!list.length) {
      const hit = at(document, x + w / 2, y + h / 2);
      if (hit) { list = [{ e: hit.el }]; found.push(list[0]); }
    }
    return { elements: list.map(({ e }) => ({ selector: quiet(() => selectorOf(e)), tag: clip(nameOf(e), 60), name: label(e), text: clip(quiet(() => textOf(e), ''), 80), rect: place(e) })), total: found.length };
  });

  /** Si no lo tapa otra cosa (un diálogo, una cabecera fija). Lo que no recibe el ratón se da por bueno. */
  function onTop(e, r, root) {
    const top = quiet(() => stackAt[typeOf(root)](root, r.x + r.width / 2, r.y + r.height / 2)[0]);
    return !top || holds(e, top) || holds(top, e) || getComputedStyle(e).pointerEvents === 'none' || !paints(top);
  }

  // --- Source maps ---------------------------------------------------------------------------------------------

  const B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';

  /** El tramo del source map que cubre la posición (línea y columna desde 0). */
  function seek(mappings, line, column) {
    let src = 0, sl = 0, sc = 0, best = null, row = 0, col = 0, field = 0, value = 0, shift = 0, seg = [0, 0, 0, 0, 0];
    const close = () => {
      if (field) {
        col += seg[0];
        if (field >= 4) {
          src += seg[1]; sl += seg[2]; sc += seg[3];
          if (row === line && (col <= column || !best)) best = { src, line: sl, column: sc };
        }
      }
      field = 0;
    };
    for (let i = 0; i < mappings.length && row <= line; i++) {
      const c = mappings[i];
      if (c === ',' || c === ';') { close(); if (c === ';') { row++; col = 0; } continue; }
      const d = B64.indexOf(c);
      if (d < 0) return null;
      value += (d & 31) * 2 ** shift;
      if (d & 32) { shift += 5; continue; }
      seg[field++ % 5] = value % 2 ? -(value - 1) / 2 : value / 2;
      value = shift = 0;
    }
    if (row <= line) close();
    return best;
  }

  async function read(url) {
    const r = await fetch(url, { signal: AbortSignal.timeout(3000), credentials: 'same-origin', redirect: 'error' });
    const t = r.ok ? await r.text() : '';
    return t.length < 2e7 ? t : '';
  }

  // Sin `fetch`: una política `connect-src` de la página lo impediría.
  function inline(data) {
    const [head, body] = [data.slice(0, data.indexOf(',')), data.slice(data.indexOf(',') + 1)];
    return head.endsWith(';base64') ? new TextDecoder().decode(Uint8Array.from(atob(body), c => c.charCodeAt(0))) : decodeURIComponent(body);
  }

  async function original(url, line, column) {
    let out = null;
    try {
      const u = new URL(url, location.href);
      if (u.origin === location.origin) {
        const code = await read(u);
        const ref = [...code.matchAll(/^\/\/[#@] sourceMappingURL=(\S+)\s*$/gm)].pop()?.[1];
        const where = ref && new URL(ref, u);
        if (where && (where.protocol === 'data:' || where.origin === location.origin)) {
          const map = JSON.parse(where.protocol === 'data:' ? inline(where.href) : await read(where));
          const hit = seek(map.mappings, line - 1, column - 1);
          const name = hit && map.sources[hit.src];
          if (name) {
            const full = /^([a-z-]+:\/\/|\/|[A-Za-z]:)/.test(name) ? name : new URL((map.sourceRoot || '') + name, where.protocol === 'data:' ? u : where).href;
            out = { file: path(full), line: hit.line + 1, column: hit.column + 1 };
          }
        }
      }
    } catch { /* sin source map: quien llama se queda con la línea transformada */ }
    return answer(() => out);
  }

  // Dan o reciben elementos, solo dentro del mundo aislado: `resolve` y `place`, para los retoques (`lienzo_touch.js`); `find` y
  // `name`, para las manos de Claude (`lienzo_hands.js`).
  return { inspect, describe, locate, zone, source, original, resolve, find: resolve, place, name: selectorOf };
})()
