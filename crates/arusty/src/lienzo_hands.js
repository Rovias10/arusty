// Las manos de Claude en el Lienzo: leer la página, encontrar un elemento, escribir en él y probar versiones. Va en el mundo aislado,
// detrás de `lienzo_page.js` y `lienzo_inspect.js`: la página no lo ve ni lo puede cambiar. Lo que devuelve sale de ella y es dato.
(() => {
  if (globalThis.arustyAim || top !== self) return;
  const MAX = 160;
  const clip = (s, max = MAX) => { const t = String(s ?? '').slice(0, max * 8).replace(/\s+/g, ' ').trim(); return t.length > max ? t.slice(0, max - 1) + '…' : t; };
  const quiet = (f, other = null) => { try { return f(); } catch { return other; } };
  const attr = (el, k) => Element.prototype.getAttribute.call(el, k);
  const tagOf = (el) => el.localName;
  const shown = (el) => Element.prototype.checkVisibility.call(el, { visibilityProperty: true });

  // Cada elemento con el que se puede hacer algo lleva un número, el mismo mientras exista.
  const refs = new Map(), numbers = new WeakMap();
  let next = 1;
  const ref = (el) => { let n = numbers.get(el); if (!n) { numbers.set(el, (n = next++)); refs.set(n, new WeakRef(el)); } return n; };

  const ROLES = { button: 'botón', link: 'enlace', checkbox: 'casilla', radio: 'opción', switch: 'interruptor', tab: 'pestaña', menuitem: 'opción de menú', option: 'opción', textbox: 'campo', combobox: 'lista', slider: 'deslizador' };
  const kind = (el) => {
    const t = tagOf(el), role = attr(el, 'role');
    if (ROLES[role]) return ROLES[role];
    if (t === 'a' && el.hasAttribute('href')) return 'enlace';
    if (t === 'button' || t === 'summary') return 'botón';
    if (t === 'select') return 'lista';
    if (t === 'textarea' || (el.isContentEditable && !el.parentElement?.isContentEditable)) return 'campo';
    if (t === 'input') return { checkbox: 'casilla', radio: 'opción', button: 'botón', submit: 'botón', reset: 'botón', image: 'botón', range: 'deslizador', file: 'fichero', hidden: '' }[el.type] ?? 'campo';
    return '';
  };
  const words = (el) => quiet(() => el.innerText || el.textContent, '');
  const name = (el) => {
    const by = attr(el, 'aria-labelledby')?.split(/\s+/).map((i) => words(document.getElementById(i))).join(' ');
    const label = quiet(() => [...(el.labels ?? [])].map((l) => { const c = l.cloneNode(true); c.querySelectorAll('input,select,textarea,output').forEach((x) => x.remove()); return c.textContent; }).join(' '), '');
    const own = /^(select|textarea|input)$/.test(tagOf(el)) ? (/^(button|submit|reset)$/.test(el.type) ? el.value : '') : words(el);
    const inner = quiet(() => el.querySelector('img[alt],svg[aria-label],[title]'), null);
    return clip([attr(el, 'aria-label'), by, label, own, attr(el, 'alt'), inner && (attr(inner, 'alt') || attr(inner, 'aria-label') || attr(inner, 'title')), attr(el, 'placeholder'), attr(el, 'title'), attr(el, 'name')].find((x) => x && x.trim()), 80);
  };
  const secret = (el) => tagOf(el) === 'input' && el.type === 'password';
  const value = (el) => {
    if (secret(el)) return el.value ? '(contraseña escrita)' : '';
    if (tagOf(el) === 'select') return clip(el.selectedOptions[0]?.label, 80);
    return el.isContentEditable ? clip(words(el), 200) : clip(el.value, 200);
  };
  const line = (el) => {
    const k = kind(el), t = tagOf(el);
    let s = `[${ref(el)}] ${k} «${name(el)}»`;
    if (k === 'enlace') { const h = clip(attr(el, 'href'), 80); if (h) s += ` → ${h}`; }
    else if (k === 'casilla' || k === 'opción' || k === 'interruptor') s += el.checked || attr(el, 'aria-checked') === 'true' ? ' (marcada)' : '';
    else if (t === 'select') s += ` = «${value(el)}» (${[...el.options].slice(0, 12).map((o) => clip(o.label, 40)).join(' | ')}${el.options.length > 12 ? ' | …' : ''})`;
    else if (k === 'campo' || k === 'deslizador') s += ` = «${value(el)}»${k === 'deslizador' && el.max ? ` (de ${el.min || 0} a ${el.max})` : ''}`;
    if (attr(el, 'aria-expanded') === 'true') s += ' (abierto)';
    if (attr(el, 'aria-current') || attr(el, 'aria-selected') === 'true') s += ' (actual)';
    if (el.disabled || attr(el, 'aria-disabled') === 'true') s += ' (desactivado)';
    return s;
  };

  /** Lo que se busca: un número de `leer`, un selector o, si no, el nombre de algo que se pueda pulsar. */
  const find = (what) => {
    const t = String(what ?? '').trim(), n = /^\[?(\d+)\]?$/.exec(t);
    if (n) { const el = refs.get(+n[1])?.deref(); return el?.isConnected ? { el } : { error: `ya no hay ningún elemento ${n[1]}: vuelve a leer la página` }; }
    const el = quiet(() => arustyLook.find(t));
    if (el) return { el };
    const same = (a) => a.toLowerCase() === t.replace(/^[«"']|[»"']$/g, '').toLowerCase();
    const all = [...document.querySelectorAll('a[href],button,input,select,textarea,summary,[role]')].filter((e) => kind(e) && shown(e) && same(name(e)));
    if (all.length === 1) return { el: all[0] };
    return { error: all.length ? `hay ${all.length} con ese nombre: ${all.slice(0, 8).map((e) => `[${ref(e)}]`).join(' ')}` : 'no está en la página: usa un número de `leer` o un selector CSS' };
  };

  // --- Leer ----------------------------------------------------------------------------------------------------------
  const BIG = /^(header|nav|main|footer|aside|dialog|form|section|article)$/;
  const NAMES = { header: 'cabecera', nav: 'menú', main: 'contenido', footer: 'pie', aside: 'lateral', dialog: 'diálogo', form: 'formulario' };
  globalThis.arustyRead = (what, max) => {
    let root = document.body ?? document.documentElement;
    if (what) { const f = find(what); if (f.error) return { error: f.error }; root = f.el; }
    const out = [];
    let buf = '', size = 0, left = 0, seen = 0;
    const put = (s) => { if (!s) return; if (size + s.length > max) return void left++; out.push(s); size += s.length + 1; };
    const flush = () => { const t = clip(buf, 600); buf = ''; put(t); };
    const go = (n, depth) => {
      if (++seen > 30000 || depth > 200) return;
      if (n.nodeType === 3) { buf += n.data; return; }
      if (n.nodeType !== 1) return;
      const t = tagOf(n);
      if (/^(script|style|noscript|template|link|meta|head|title)$/.test(t) || (t !== 'slot' && !shown(n) && getComputedStyle(n).display !== 'contents')) return;
      if (kind(n)) { flush(); put(line(n)); return; }
      if (/^h[1-6]$/.test(t)) {
        flush();
        const inside = [...n.querySelectorAll('a[href],button')].filter((e) => kind(e));
        put(`${'#'.repeat(+t[1])} ${clip(words(n), 200)}${inside.length ? `  ${inside.slice(0, 3).map(line).join(' ')}` : ''}`);
        return;
      }
      if (t === 'img' || t === 'svg' || t === 'canvas' || t === 'video') {
        const a = clip(attr(n, 'alt') || attr(n, 'aria-label'), 80);
        if (a || t === 'canvas' || t === 'video') { flush(); put(`(${t === 'img' || t === 'svg' ? 'imagen' : t}${a ? ` «${a}»` : ''})`); }
        return;
      }
      if (t === 'iframe') {
        flush();
        const d = quiet(() => n.contentDocument);
        if (d?.body) { put('(marco dentro de la página)'); [...d.body.childNodes].forEach((c) => go(c, depth + 1)); flush(); }
        else put(`(un marco con otra web: ${clip(quiet(() => new URL(n.src).host, ''), 60)})`);
        return;
      }
      if (t === 'br') { buf += ' '; return; }
      const block = !/^(inline|contents|ruby)/.test(getComputedStyle(n).display);
      if (block) flush();
      if (NAMES[t] && BIG.test(t)) put(`== ${NAMES[t]} ==`);
      const kids = n.shadowRoot ? n.shadowRoot.childNodes : t === 'slot' && n.assignedNodes().length ? n.assignedNodes({ flatten: true }) : n.childNodes;
      for (const c of kids) go(c, depth + 1);
      if (block) flush(); else buf += ' ';
    };
    go(root, 0);
    flush();
    return { url: location.href, title: document.title, lines: out, left, x: scrollX, y: scrollY, high: document.documentElement.scrollHeight };
  };

  /** El HTML del elemento, sin guiones, comentarios, imágenes metidas dentro ni lo escrito en un campo. */
  globalThis.arustyHtml = (what, max) => {
    const f = find(what);
    if (f.error) return { error: f.error };
    const c = f.el.cloneNode(true);
    const w = document.createTreeWalker(c, 128);
    const gone = [];
    while (w.nextNode()) gone.push(w.currentNode);
    gone.forEach((x) => x.remove());
    c.querySelectorAll('script,noscript,template').forEach((x) => x.remove());
    for (const e of [c, ...c.querySelectorAll('*')]) for (const a of [...e.attributes]) if (a.value.length > 400 && a.name !== 'class' && a.name !== 'style') e.setAttribute(a.name, a.value.slice(0, 40) + '…');
    const html = c.outerHTML.replace(/\n\s*/g, '\n');
    const look = quiet(() => JSON.parse(arustyLook.describe(arustyLook.name(f.el), 0)), null);
    return { html: html.length > max ? html.slice(0, max) + '…' : html, selector: arustyLook.name(f.el) ?? '', styles: look?.styles ?? {} };
  };

  // --- Encontrar dónde actuar ------------------------------------------------------------------------------------------
  const settled = () => new Promise((done) => { setTimeout(done, 120); requestAnimationFrame(() => requestAnimationFrame(done)); });
  const inView = (r) => r.width > 0 && r.height > 0 && r.top >= 0 && r.left >= 0 && r.bottom <= innerHeight && r.right <= innerWidth;
  const deep = (x, y) => { let e = document.elementFromPoint(x, y); while (e?.shadowRoot) { const i = e.shadowRoot.elementFromPoint(x, y); if (!i || i === e) break; e = i; } return e; };
  const holds = (a, b) => { for (let p = b; p; p = p.parentNode ?? p.host) if (p === a) return true; return false; };
  // `sends` y `leads` son lo previsto, para avisar antes con buen texto. Quien decide es la barrera del navegador, con lo que de
  // verdad se pide: una página puede ir a otro sitio con un manejador, un `submit()` o una redirección.
  const sends = (form) => (form ? quiet(() => new URL(attr(form, 'action') || location.href, document.baseURI).href, '') : '');
  /** A dónde lleva pulsar algo: la dirección de su enlace o la del formulario que manda. */
  const leads = (el) => {
    const a = el.closest?.('a[href],area[href]');
    if (a) return quiet(() => new URL(attr(a, 'href'), document.baseURI).href, '');
    const b = el.closest?.('button,input');
    const form = b?.form;
    return form && /^(submit|image)$/.test(b.type) ? quiet(() => new URL(attr(b, 'formaction') || attr(form, 'action') || location.href, document.baseURI).href, '') : '';
  };
  globalThis.arustyAim = async (what, scroll) => {
    const f = find(what);
    if (f.error) return { error: f.error };
    const el = f.el;
    if (!shown(el)) return { error: 'ese elemento está en la página pero no se ve' };
    const own = el.ownerDocument === document;
    let box = el.getBoundingClientRect();
    if (scroll && !(own && inView(box))) {
      const big = box.height > innerHeight * 0.9;
      el.scrollIntoView({ block: big ? 'start' : 'center', inline: 'nearest', behavior: 'instant' });
      await settled();
      box = el.getBoundingClientRect();
    }
    if (!(box.width > 0 && box.height > 0)) return { error: 'ese elemento no ocupa sitio en la página' };
    const at = JSON.parse(arustyLook.locate(arustyLook.name(el)) ?? 'null') ?? { x: box.x, y: box.y, w: box.width, h: box.height };
    const lo = [Math.max(at.x, 0), Math.max(at.y, 0)], hi = [Math.min(at.x + at.w, innerWidth), Math.min(at.y + at.h, innerHeight)];
    if (hi[0] - lo[0] < 1 || hi[1] - lo[1] < 1) return { error: 'ese elemento queda fuera de lo que se ve' };
    let point = null, cover = null;
    for (const [i, j] of [[0.5, 0.5], [0.25, 0.5], [0.75, 0.5], [0.5, 0.2], [0.5, 0.8]]) {
      const x = lo[0] + (hi[0] - lo[0]) * i, y = lo[1] + (hi[1] - lo[1]) * j;
      const hit = own ? deep(x, y) : el;
      if (!hit || holds(el, hit) || (hit.closest?.('label')?.control === el)) { point = [x, y, hit]; break; }
      cover ??= hit;
    }
    const inner = point?.[2];
    const p = arustyPlaced({ x: point ? point[0] : lo[0], y: point ? point[1] : lo[1], w: 0, h: 0 });
    return {
      url: location.href, title: document.title, view: [innerWidth, innerHeight], scroll: [scrollX, scrollY], seen: !own || inView(box), x: p.x, y: p.y, rect: arustyPlaced(at), doc: { x: at.x + scrollX, y: at.y + scrollY, w: at.w, h: at.h },
      selector: arustyLook.name(el) ?? '', name: name(el) || clip(tagOf(el), 40), kind: kind(el), n: ref(el), leads: leads(inner ?? el), sends: sends(el.form), secret: secret(el),
      frame: tagOf(inner ?? el) === 'iframe' && !quiet(() => (inner ?? el).contentDocument), off: !!el.disabled || attr(el, 'aria-disabled') === 'true',
      cover: point ? '' : clip(name(cover) || tagOf(cover), 60),
    };
  };

  // --- Escribir --------------------------------------------------------------------------------------------------------
  const told = (el) => { for (const t of ['input', 'change']) el.dispatchEvent(new Event(t, { bubbles: true, composed: true })); };
  const setter = (el) => Object.getOwnPropertyDescriptor(tagOf(el) === 'textarea' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype, 'value').set;
  /** Prepara el campo. `{type: true}`: falta teclear el texto, con todo lo anterior elegido. */
  globalThis.arustyFill = (what, text) => {
    const f = find(what);
    if (f.error) return { error: f.error };
    const el = f.el, t = tagOf(el);
    if (el.disabled || el.readOnly) return { error: 'ese campo no se puede cambiar' };
    if (t === 'select') {
      const want = clip(text, 200).toLowerCase(), list = [...el.options];
      const o = list.find((o) => clip(o.label, 200).toLowerCase() === want || o.value.toLowerCase() === want) ?? list.find((o) => clip(o.label, 200).toLowerCase().includes(want));
      if (!o || o.disabled) return { error: `esa lista no tiene «${clip(text, 60)}». Tiene: ${list.slice(0, 20).map((o) => clip(o.label, 40)).join(' | ')}` };
      el.focus();
      if (!o.selected) { el.value = o.value; told(el); }
      return { value: value(el) };
    }
    if (t === 'input' && /^(checkbox|radio|button|submit|reset|image|file|hidden)$/.test(el.type)) return { error: el.type === 'file' ? 'el Lienzo no elige ficheros' : 'ahí no se escribe: usa `pulsar`' };
    if (t === 'input' && /^(range|color|date|time|month|week|datetime-local)$/.test(el.type)) {
      el.focus();
      setter(el).call(el, text);
      told(el);
      return el.value === text || el.type === 'range' ? { value: value(el) } : { error: `ese campo no admite «${clip(text, 40)}» (es de tipo ${el.type})` };
    }
    if (t !== 'input' && t !== 'textarea' && !el.isContentEditable) return { error: 'en ese elemento no se puede escribir' };
    el.focus();
    if (el.isContentEditable) getSelection().selectAllChildren(el); else el.select();
    return { type: true, secret: secret(el) };
  };
  /** El teclado va al campo que se acaba de rellenar, también si está dentro de un Shadow DOM o de un marco. */
  globalThis.arustyFocused = (what) => {
    const f = find(what);
    let a = document.activeElement;
    for (let i = 0; a && i < 20; i++) { const d = a.shadowRoot?.activeElement ?? quiet(() => a.contentDocument?.activeElement); if (!d) break; a = d; }
    return !f.error && a === f.el;
  };
  globalThis.arustyValue = (what) => { const f = find(what); return f.error ? '' : value(f.el); };

  globalThis.arustyView = () => ({ url: location.href, w: innerWidth, h: innerHeight, x: scrollX, y: scrollY });
  globalThis.arustyShow = (selector) => { const el = quiet(() => arustyLook.find(selector)); if (el && !inView(el.getBoundingClientRect())) el.scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'smooth' }); };

  // --- Qué cambia al actuar ----------------------------------------------------------------------------------------------
  let watching = null;
  globalThis.arustyWatch = () => {
    watching?.o.disconnect();
    const nodes = new Set();
    const o = new MutationObserver((l) => { for (const m of l) { if (nodes.size > 60) break; if (m.type === 'childList') m.addedNodes.forEach((n) => nodes.add(n)); else nodes.add(m.target); } });
    o.observe(document, { subtree: true, childList: true, characterData: true, attributes: true, attributeFilter: ['hidden', 'open', 'aria-expanded', 'aria-hidden'] });
    watching = { o, nodes };
  };
  globalThis.arustyChanged = () => {
    const w = watching;
    watching = null;
    w?.o.disconnect();
    const list = [...(w?.nodes ?? [])].filter((n) => n.isConnected).map((n) => (n.nodeType === 3 ? n.parentElement : n)).filter((e) => e?.nodeType === 1 && shown(e));
    const top = list.filter((e, i) => list.indexOf(e) === i && !list.some((o) => o !== e && holds(o, e)));
    return { url: location.href, title: document.title, texts: top.map((e) => clip(words(e), 120)).filter(Boolean).slice(0, 5) };
  };

  // --- Versiones -----------------------------------------------------------------------------------------------------------
  // Solo pasa lo de estas listas: ni guiones, ni marcos, ni manejadores (`onclick`), ni nada que se pida fuera de la web.
  const SVG = 'http://www.w3.org/2000/svg', HTML = 'http://www.w3.org/1999/xhtml';
  const TAGS = new Set('a abbr address article aside b blockquote br button caption cite code col colgroup data dd del details dfn div dl dt em fieldset figcaption figure footer form h1 h2 h3 h4 h5 h6 header hgroup hr i img input ins kbd label legend li main mark meter nav ol optgroup option output p picture pre progress q s samp section select small span strong sub summary sup table tbody td textarea tfoot th thead time tr u ul var wbr'.split(' '));
  const SHAPES = new Set('svg g path rect circle ellipse line polyline polygon text tspan defs linearGradient radialGradient stop clipPath mask pattern symbol use title desc'.split(' '));
  const ATTRS = new Set('class id role title alt lang dir tabindex type value placeholder name for checked disabled selected readonly required min max step maxlength rows cols colspan rowspan scope open width height label start reversed datetime href src viewbox preserveaspectratio d x y x1 y1 x2 y2 cx cy r rx ry points transform fill fill-rule fill-opacity clip-rule clip-path stroke stroke-width stroke-linecap stroke-linejoin stroke-dasharray stroke-opacity opacity offset stop-color stop-opacity gradientunits gradienttransform patternunits text-anchor dominant-baseline font-size font-weight focusable'.split(' '));
  const ours = (u) => { const t = u.trim(); if (/^data:image\/(png|jpeg|gif|webp|avif|svg\+xml)[;,]/i.test(t) || t.startsWith('#')) return true; const a = quiet(() => new URL(t, document.baseURI)); return !!a && a.origin === location.origin && a.origin !== 'null'; };
  /** Si un valor de CSS, ya leído por el navegador, pide algo de fuera. Una variable se guarda sin leer: con escapes no se deja. */
  const calls = (v, raw) => {
    if ((raw && v.includes('\\')) || /(image-set|cross-fade|element|src|paint)\s*\(/i.test(v)) return true;
    const urls = [...v.matchAll(/url\(\s*(?:"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)'|([^)]*))\s*\)/gi)];
    return urls.length !== (v.match(/url\(/gi) ?? []).length || urls.some((m) => !ours(m[1] ?? m[2] ?? m[3]));
  };
  const declared = (style, dropped) => { for (const k of [...style]) if (calls(style.getPropertyValue(k), k.startsWith('--'))) { style.removeProperty(k); dropped.add('recursos de fuera'); } };
  const clean = (html, dropped) => {
    const from = new DOMParser().parseFromString(html, 'text/html').body, to = document.createDocumentFragment();
    const probe = from.ownerDocument.createElement('i');
    let count = 0;
    const copy = (n, into) => {
      if (n.nodeType === 3) return void into.append(n.data);
      if (n.nodeType !== 1 || ++count > 2000) return;
      const svg = n.namespaceURI === SVG, t = n.localName;
      if (!(svg ? SHAPES.has(t) : n.namespaceURI === HTML && TAGS.has(t))) { dropped.add(`<${clip(t, 20)}>`); return; }
      const e = document.createElementNS(svg ? SVG : HTML, t);
      for (const a of n.attributes) {
        const k = a.name.toLowerCase();
        if (k === 'style') { probe.style.cssText = a.value; declared(probe.style, dropped); e.setAttribute('style', probe.style.cssText); continue; }
        if (!(ATTRS.has(k) || /^(aria|data)-[a-z0-9-]+$/.test(k))) { if (k !== 'xmlns') dropped.add(clip(k, 20)); continue; }
        if (k === 'href' && svg ? !a.value.trim().startsWith('#') && !ours(a.value) : (k === 'src' || k === 'href') && !ours(a.value)) { dropped.add('recursos de fuera'); continue; }
        if (/url\(/i.test(a.value) && calls(a.value, true)) { dropped.add('recursos de fuera'); continue; }
        e.setAttribute(a.name, a.value);
      }
      if (t === 'button') e.setAttribute('type', 'button');
      into.append(e);
      n.childNodes.forEach((c) => copy(c, e));
    };
    from.childNodes.forEach((n) => copy(n, to));
    return to;
  };
  /** Las reglas de la versión, atadas a su elemento. */
  const styled = (css, dropped) => {
    const sheet = new CSSStyleSheet();
    sheet.replaceSync(css);
    if (/@import/i.test(css)) dropped.add('@import');
    const own = [], loose = [];
    const walk = (rules) => { for (const r of rules) { if (r.style) declared(r.style, dropped); if (r.cssRules) walk(r.cssRules); } };
    walk(sheet.cssRules);
    for (const r of sheet.cssRules) {
      if (r instanceof CSSKeyframesRule) loose.push(r.cssText);
      else if (r instanceof CSSStyleRule || r instanceof CSSMediaRule || r instanceof CSSSupportsRule || r instanceof CSSContainerRule) own.push(r.cssText);
      else dropped.add(clip(r.cssText.split(/[\s{]/)[0], 20));
    }
    const out = new CSSStyleSheet();
    out.replaceSync(`${loose.join('\n')}\n@scope ([data-arusty-version]) {\n${own.join('\n')}\n}`);
    return out;
  };
  let put = null;
  globalThis.arustyPatch = async (selector, html, css) => {
    let el = null;
    for (let i = 0; i < 50 && !(el = quiet(() => arustyLook.find(selector))); i++) await new Promise((r) => setTimeout(r, 100));
    if (!el) return { error: 'Al abrir la página aparte, ese elemento no está.' };
    await settled();
    const dropped = new Set();
    let sheet;
    try { sheet = styled(css, dropped); } catch { return { error: 'Su CSS no se entiende.' }; }
    let list = [el];
    if (html.trim()) {
      const parts = clean(html, dropped);
      list = [...parts.children];
      if (!list.length) return { error: 'Su HTML se queda vacío al quitarle lo que no se deja.' };
      list.forEach((e) => e.setAttribute('data-arusty-version', ''));
      el.replaceWith(parts);
    } else el.setAttribute('data-arusty-version', '');
    const root = list[0].getRootNode();
    root.adoptedStyleSheets = [...root.adoptedStyleSheets, sheet];
    put = list;
    // Nada de lo que se pulse en una versión sale de ella.
    for (const t of ['click', 'submit', 'auxclick']) addEventListener(t, (e) => { if (t === 'submit' || e.target.closest?.('a')) e.preventDefault(); }, true);
    list[0].scrollIntoView({ block: 'center', inline: 'nearest', behavior: 'instant' });
    await settled();
    return { rect: arustyWhere(), dropped: [...dropped].slice(0, 6) };
  };
  globalThis.arustyWhere = () => {
    const boxes = (put ?? []).filter((e) => e.isConnected).map((e) => e.getBoundingClientRect());
    if (!boxes.length) return null;
    const x = Math.min(...boxes.map((b) => b.left)), y = Math.min(...boxes.map((b) => b.top));
    return arustyPlaced({ x, y, w: Math.max(...boxes.map((b) => b.right)) - x, h: Math.max(...boxes.map((b) => b.bottom)) - y });
  };
})();
