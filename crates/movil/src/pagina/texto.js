// Markdown → árbol de nodos → DOM. El HTML que venga en el texto se enseña como texto: aquí todo se crea con `createElement`
// y `createTextNode`, y la CSP de la página (`trusted-types 'none'`) impide cualquier otra vía.

/** Crea un elemento. `props`: `class`, `aria-*`, `data-*`, `on…` (función) y atributos; `hijos`: nodos, textos o nada. */
function h(tag, props, ...hijos) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v === null || v === undefined || v === false) continue;
    if (typeof v === "function") e.addEventListener(k.slice(2), v);
    else e.setAttribute(k, v === true ? "" : String(v));
  }
  añadir(e, hijos);
  return e;
}

function añadir(e, hijos) {
  for (const x of hijos.flat(Infinity)) {
    if (x !== null && x !== undefined && x !== false) e.append(typeof x === "object" ? x : document.createTextNode(String(x)));
  }
  return e;
}

const AVISOS = { note: "Nota", tip: "Consejo", important: "Importante", warning: "Atención", caution: "Cuidado" };
const MAX_FONDO = 8;

/** Bloques de un texto en Markdown. */
function markdown(texto) {
  return bloques(texto.replace(/\r\n?/g, "\n").replace(/\t/g, "    ").split("\n"), 0);
}

const RE = {
  valla: /^ {0,3}(`{3,}|~{3,}) *([^\s`]*)[^`]*$/,
  titulo: /^ {0,3}(#{1,6})(?: +(.*?))?(?: +#+)? *$/,
  raya: /^ {0,3}(?:(?:- *){3,}|(?:\* *){3,}|(?:_ *){3,})$/,
  cita: /^ {0,3}> ?/,
  lista: /^( *)([-*+]|\d{1,9}[.)])(?: +(.*)|)$/,
  separador: /^ {0,3}\|? *:?-+:? *(?:\| *:?-+:? *)*\|? *$/,
  detalles: /^ {0,3}<details(?: open)?>/i,
};

function bloques(lineas, fondo) {
  const out = [];
  let parrafo = [];
  const cerrar = () => {
    if (parrafo.length) out.push({ t: "p", x: enLinea(parrafo.join("\n")) });
    parrafo = [];
  };
  let i = 0;
  while (i < lineas.length) {
    const l = lineas[i];
    if (!l.trim()) { cerrar(); i++; continue; }
    let m;
    if ((m = RE.valla.exec(l))) {
      cerrar();
      const sangria = l.search(/\S/), marca = m[1], cuerpo = [];
      for (i++; i < lineas.length; i++) {
        const c = lineas[i].trim();
        if (c.length >= marca.length && c[0] === marca[0] && c === marca[0].repeat(c.length)) { i++; break; }
        cuerpo.push(lineas[i].slice(0, sangria).trim() ? lineas[i] : lineas[i].slice(sangria));
      }
      out.push({ t: "codigo", lengua: m[2].toLowerCase(), texto: cuerpo.join("\n") });
      continue;
    }
    if ((m = RE.titulo.exec(l))) { cerrar(); out.push({ t: "titulo", n: m[1].length, x: enLinea(m[2] || "") }); i++; continue; }
    if (parrafo.length && /^ {0,3}(=+|-+) *$/.test(l)) {
      const x = enLinea(parrafo.join("\n"));
      parrafo = [];
      out.push({ t: "titulo", n: l.includes("=") ? 1 : 2, x });
      i++;
      continue;
    }
    if (RE.raya.test(l)) { cerrar(); out.push({ t: "raya" }); i++; continue; }
    if (fondo < MAX_FONDO && RE.cita.test(l)) {
      cerrar();
      const dentro = [];
      while (i < lineas.length && (RE.cita.test(lineas[i]) || (lineas[i].trim() && !otroBloque(lineas[i])))) dentro.push(lineas[i++].replace(RE.cita, ""));
      const aviso = /^\[!(note|tip|important|warning|caution)\] *$/i.exec(dentro[0].trim());
      if (aviso) out.push({ t: "aviso", clase: aviso[1].toLowerCase(), dentro: bloques(dentro.slice(1), fondo + 1) });
      else out.push({ t: "cita", dentro: bloques(dentro, fondo + 1) });
      continue;
    }
    if (fondo < MAX_FONDO && RE.detalles.test(l)) {
      cerrar();
      const dentro = [l.replace(RE.detalles, "")];
      let abiertos = 1 - (l.match(/<\/details>/gi) || []).length;
      for (i++; i < lineas.length && abiertos > 0; i++) {
        abiertos += (lineas[i].match(/<details/gi) || []).length - (lineas[i].match(/<\/details>/gi) || []).length;
        dentro.push(lineas[i]);
      }
      const todo = dentro.join("\n").replace(/<\/details>\s*$/i, "");
      const s = /^\s*<summary>([\s\S]*?)<\/summary>/i.exec(todo);
      const resto = s ? todo.slice(s[0].length) : todo;
      out.push({ t: "detalles", x: enLinea(s ? s[1].trim() : "Detalles"), dentro: bloques(resto.split("\n"), fondo + 1) });
      continue;
    }
    if (fondo < MAX_FONDO && (m = RE.lista.exec(l)) && (!parrafo.length || m[3])) {
      cerrar();
      const r = lista(lineas, i, fondo);
      out.push(r.bloque);
      i = r.i;
      continue;
    }
    if (l.includes("|") && !parrafo.length && i + 1 < lineas.length && lineas[i + 1].includes("-") && RE.separador.test(lineas[i + 1])) {
      const cabeza = celdas(l), lados = celdas(lineas[i + 1]);
      if (cabeza.length === lados.length) {
        const filas = [];
        for (i += 2; i < lineas.length && lineas[i].trim() && lineas[i].includes("|"); i++) {
          const f = celdas(lineas[i]).slice(0, cabeza.length);
          while (f.length < cabeza.length) f.push("");
          filas.push(f.map(enLinea));
        }
        const lado = lados.map((s) => (/^:.*:$/.test(s) ? "centro" : /:$/.test(s) ? "derecha" : ""));
        out.push({ t: "tabla", cabeza: cabeza.map(enLinea), lado, filas });
        continue;
      }
    }
    parrafo.push(l.replace(/^ +/, ""));
    i++;
  }
  cerrar();
  return out;
}

function otroBloque(l) {
  return RE.valla.test(l) || RE.titulo.test(l) || RE.raya.test(l) || RE.lista.test(l);
}

/** La lista que empieza en la línea `i`: sus elementos son lo que va sangrado hasta el siguiente punto. */
function lista(lineas, i, fondo) {
  const primero = RE.lista.exec(lineas[i]);
  const orden = /\d/.test(primero[2]), base = primero[1].length;
  const elementos = [];
  let suelta = false;
  while (i < lineas.length) {
    const m = RE.lista.exec(lineas[i]);
    if (!m || m[1].length > base + 1 || /\d/.test(m[2]) !== orden || RE.raya.test(lineas[i])) break;
    const sangria = m[1].length + m[2].length + 1;
    const dentro = [m[3] || ""];
    let vacias = 0;
    for (i++; i < lineas.length; i++) {
      const l = lineas[i];
      if (!l.trim()) { vacias++; continue; }
      const hueco = l.search(/\S/);
      const punto = RE.lista.exec(l);
      if (hueco < sangria && (vacias || (punto && hueco <= base + 1) || otroBloque(l))) break;
      for (; vacias; vacias--) dentro.push("");
      dentro.push(hueco >= sangria ? l.slice(sangria) : l.trimStart());
    }
    const sigue = i < lineas.length && RE.lista.exec(lineas[i]);
    if (vacias && sigue && sigue[1].length <= base + 1) suelta = true;
    const tarea = /^\[([ xX])\] +/.exec(dentro[0]);
    if (tarea) dentro[0] = dentro[0].slice(tarea[0].length);
    elementos.push({ hecha: tarea ? tarea[1] !== " " : null, dentro: bloques(dentro, fondo + 1) });
  }
  return { i, bloque: { t: "lista", desde: orden ? parseInt(primero[2], 10) : null, suelta, elementos } };
}

/** Las celdas de una fila; `\|` no separa y lo que va entre comillas invertidas tampoco. */
function celdas(l) {
  const out = [];
  let c = "", codigo = false;
  const t = l.trim().replace(/^\|/, "");
  for (let i = 0; i < t.length; i++) {
    if (t[i] === "\\" && t[i + 1] === "|") { c += "|"; i++; continue; }
    if (t[i] === "`") codigo = !codigo;
    if (t[i] === "|" && !codigo) { out.push(c.trim()); c = ""; } else c += t[i];
  }
  if (c.trim()) out.push(c.trim());
  return out;
}

const SIGNO = /[!-/:-@[-`{-~]/;
const LETRA = /[\p{L}\p{N}]/u;
const ENLACE = /\[((?:[^[\]\\]|\\.|\[[^[\]]*\])*)\]\( *<?([^\s<>()]*(?:\([^\s()]*\)[^\s<>()]*)*)>?(?: +"[^"]*")? *\)/y;
const URL_SUELTA = /https?:\/\/[^\s<>"`]+/y;

/** Texto con negritas, código, enlaces… → lista de textos y nodos `{t, x}`. */
function enLinea(t) {
  const out = [];
  let llano = "";
  // Un cierre que no está no se vuelve a buscar: si no, un texto lleno de asteriscos tardaría el cuadrado de su largo.
  const sinCierre = new Set();
  const nodo = (n) => { if (llano) out.push(llano); llano = ""; out.push(n); };
  const cierre = (marca, desde) => {
    if (sinCierre.has(marca)) return -1;
    let j = desde;
    while ((j = t.indexOf(marca, j)) >= 0) {
      const justo = marca.length > 1 || (t[j + 1] !== marca && t[j - 1] !== marca);
      if (j > desde && justo && !/\s/.test(t[j - 1]) && !(marca[0] === "_" && LETRA.test(t[j + marca.length] || ""))) return j;
      j += marca.length;
    }
    sinCierre.add(marca);
    return -1;
  };
  for (let i = 0; i < t.length;) {
    const c = t[i];
    if (c === "\\" && t[i + 1] && SIGNO.test(t[i + 1])) { llano += t[i + 1]; i += 2; continue; }
    if (c === "`") {
      const marca = /^`+/.exec(t.slice(i, i + 32))[0];
      let j = sinCierre.has(marca) ? -1 : t.indexOf(marca, i + marca.length);
      while (j >= 0 && t[j + marca.length] === "`") j = t.indexOf(marca, j + marca.length + 1);
      if (j < 0) sinCierre.add(marca);
      if (j > 0) {
        nodo({ t: "c", x: t.slice(i + marca.length, j).replace(/\n/g, " ").replace(/^ (.*[^ ].*) $/, "$1") });
        i = j + marca.length;
      } else { llano += marca; i += marca.length; }
      continue;
    }
    if (c === "[" || (c === "!" && t[i + 1] === "[")) {
      ENLACE.lastIndex = c === "!" ? i + 1 : i;
      const m = ENLACE.exec(t), fin = ENLACE.lastIndex;   // `enLinea` de dentro lo cambia
      if (m) {
        nodo({ t: c === "!" ? "img" : "a", url: m[2], x: c === "!" ? [m[1]] : enLinea(m[1]) });
        i = fin;
        continue;
      }
    }
    if (c === "h" && !LETRA.test(t[i - 1] || "")) {
      URL_SUELTA.lastIndex = i;
      const m = URL_SUELTA.exec(t);
      if (m) {
        let u = m[0].replace(/[.,;:!?*_~'"»]+$/, "");
        while (u.endsWith(")") && !u.includes("(")) u = u.slice(0, -1);
        nodo({ t: "a", url: u, x: [u] });
        i += u.length;
        continue;
      }
    }
    if ((c === "*" || c === "_" || c === "~") && !(c === "_" && LETRA.test(t[i - 1] || ""))) {
      const doble = t[i + 1] === c, marca = doble ? c + c : c;
      if ((doble || c !== "~") && t[i + marca.length] && !/\s/.test(t[i + marca.length])) {
        const j = cierre(marca, i + marca.length);
        if (j > 0) {
          nodo({ t: c === "~" ? "del" : doble ? "strong" : "em", x: enLinea(t.slice(i + marca.length, j)) });
          i = j + marca.length;
          continue;
        }
      }
      llano += marca;
      i += marca.length;
      continue;
    }
    if (c === "<") {
      const br = /^<br *\/?>/i.exec(t.slice(i, i + 8));
      if (br) { nodo({ t: "br" }); i += br[0].length; continue; }
    }
    if (c === "\n") {
      if (/ {2}$/.test(llano)) nodo({ t: "br" }); else llano += " ";
      i++;
      continue;
    }
    llano += c;
    i++;
  }
  if (llano) out.push(llano);
  return out;
}

/** Una dirección que se puede abrir: solo `http` y `https`. */
function direccion(u) {
  try {
    const url = new URL(u);
    return url.protocol === "https:" || url.protocol === "http:" ? url : null;
  } catch (e) { return null; }
}

function llanoDe(x) {
  return typeof x === "string" ? x : Array.isArray(x) ? x.map(llanoDe).join("") : llanoDe(x.x || "");
}

function pintarLinea(x) {
  return x.map((n) => {
    if (typeof n === "string") return n;
    if (n.t === "br") return h("br");
    if (n.t === "c") return h("code", null, n.x);
    if (n.t === "img") return h("span", { class: "adjunto" }, "imagen" + (llanoDe(n.x) && llanoDe(n.x) !== "imagen" ? ": " + llanoDe(n.x) : ""));
    if (n.t !== "a") return h(n.t, null, pintarLinea(n.x));
    const url = direccion(n.url);
    if (!url) return h("span", { class: "ruta" }, pintarLinea(n.x));
    // Si el texto no dice a dónde va, se dice detrás.
    const visto = llanoDe(n.x).toLowerCase().includes(url.hostname);
    return [h("a", { href: url.href, target: "_blank", rel: "noopener noreferrer" }, pintarLinea(n.x)), visto ? null : h("small", { class: "sitio" }, " (" + url.hostname + ")")];
  });
}

/** Un bloque de código con su lengua y «Copiar». */
function pintarCodigo(b) {
  const boton = h("button", { class: "mini", type: "button", onclick: () => copiar(b.texto, boton) }, "Copiar");
  return h("figure", { class: "codigo" },
    h("figcaption", null, h("span", null, b.lengua || "texto"), boton),
    h("pre", { tabindex: "0" }, h("code", null, colorear(b.texto, b.lengua))));
}

const CLAVES = new Set(("abstract as async await bool break case catch class const continue def defer del do dyn elif else end enum except export extends extern false finally float fn for from func function go if impl import in int interface is lambda let local loop match mod mut new nil none not null or package pass pub raise ref return select self static str string struct super switch then this throw trait true try type undefined unsafe use var void where while with yield echo exit export fi done esac set").split(" "));
const FICHAS = /(\/\/[^\n]*|\/\*[\s\S]*?\*\/|(?:^|(?<=\s))#(?![[!])[^\n]*|--(?= )[^\n]*)|("(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*'|`(?:[^`\\]|\\.)*`)|(\b\d[\d_.a-fx]*\b)|([A-Za-z_][\w]*)(\()?/g;

/** Colores sencillos: comentarios, textos, números, palabras clave y llamadas; en `diff`, lo que entra y lo que sale. */
function colorear(texto, lengua) {
  if (lengua === "diff" || lengua === "patch") {
    return texto.split("\n").map((l) => h("span", { class: "linea " + (l[0] === "+" ? "entra" : l[0] === "-" ? "sale" : l[0] === "@" ? "trozo" : "") }, l || " "));
  }
  if (!lengua || ["text", "txt", "texto", "markdown", "md", "mermaid"].includes(lengua) || texto.length > 20000) return [texto];
  const out = [];
  let fin = 0;
  for (const m of texto.matchAll(FICHAS)) {
    const clase = m[1] ? "nota" : m[2] ? "cadena" : m[3] ? "numero" : CLAVES.has(m[4]) ? "clave" : m[5] ? "llama" : "";
    if (!clase) continue;
    const s = m[4] || m[0];
    out.push(texto.slice(fin, m.index), h("span", { class: "k-" + clase }, s));
    fin = m.index + s.length;
  }
  out.push(texto.slice(fin));
  return out;
}

function pintarTabla(b) {
  const lado = (k) => b.lado[k] || null;
  // Con muchas columnas, una ficha por fila: en el ancho de un móvil una tabla obligaría a leer de lado.
  if (b.cabeza.length > 3) {
    return h("div", { class: "fichas" }, b.filas.map((f) => h("dl", null, f.map((c, k) => [h("dt", null, pintarLinea(b.cabeza[k])), h("dd", null, pintarLinea(c))]))));
  }
  return h("div", { class: "tabla" }, h("table", null,
    h("thead", null, h("tr", null, b.cabeza.map((c, k) => h("th", { class: lado(k) }, pintarLinea(c))))),
    h("tbody", null, b.filas.map((f) => h("tr", null, f.map((c, k) => h("td", { class: lado(k) }, pintarLinea(c))))))));
}

/** Los bloques de `markdown` como nodos del DOM. */
function pintar(bs) {
  return bs.map((b) => {
    switch (b.t) {
      case "p": return h("p", null, pintarLinea(b.x));
      case "titulo": return h("h" + Math.min(6, b.n + 2), { class: "t" + b.n }, pintarLinea(b.x));
      case "raya": return h("hr");
      case "cita": return h("blockquote", null, pintar(b.dentro));
      case "aviso": return h("div", { class: "aviso-md " + b.clase, role: "note" }, h("strong", null, AVISOS[b.clase]), pintar(b.dentro));
      case "detalles": return h("details", null, h("summary", null, pintarLinea(b.x)), pintar(b.dentro));
      case "codigo": return (b.lengua === "mermaid" && diagrama(b.texto)) || pintarCodigo(b);
      case "tabla": return pintarTabla(b);
      case "lista": return h(b.desde === null ? "ul" : "ol", { class: b.suelta ? "suelta" : null, start: b.desde > 1 ? b.desde : null },
        b.elementos.map((e) => h("li", { class: e.hecha === null ? null : e.hecha ? "tarea hecha" : "tarea" },
          e.hecha === null ? null : h("span", { class: "casilla", role: "img", "aria-label": e.hecha ? "Hecho" : "Sin hacer" }),
          // El texto de un elemento va sin párrafo propio, salvo en una lista con aire.
          pintar(e.dentro).map((n, k) => (k === 0 && !b.suelta && n.tagName === "P" ? [...n.childNodes] : n)))));
      default: return null;
    }
  }).flat();
}

/** Copia `texto`. Por HTTP el navegador no deja usar `navigator.clipboard`: se copia de un campo que no se ve. */
async function copiar(texto, boton) {
  let bien = false;
  try {
    if (navigator.clipboard) { await navigator.clipboard.writeText(texto); bien = true; }
  } catch (e) { /* se prueba de la otra forma */ }
  if (!bien) {
    const campo = h("textarea", { class: "fuera", readonly: true, "aria-hidden": "true" });
    campo.value = texto;
    document.body.append(campo);
    campo.select();
    bien = document.execCommand("copy");
    campo.remove();
  }
  boton.textContent = bien ? "Copiado" : "No se pudo";
  setTimeout(() => { boton.textContent = "Copiar"; }, 1500);
}
