// Pruebas de la página sin navegador: `node --test crates/movil/tests/pagina.test.js` (también las lanza `pagina.rs`).
"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

// Un DOM mínimo: solo lo que usan `h` y `s`. Un texto nunca se convierte en elementos: si la página lo intentara con
// `innerHTML`, aquí no existe.
class Texto { constructor(t) { this.data = t; } get textContent() { return this.data; } }
class Nodo {
  constructor(tag) { this.tagName = tag.toUpperCase(); this.attrs = {}; this.childNodes = []; this.eventos = []; }
  setAttribute(k, v) { this.attrs[k] = v; }
  addEventListener(k) { this.eventos.push(k); }
  append(...n) { this.childNodes.push(...n); }
  get textContent() { return this.childNodes.map((n) => n.textContent).join(""); }
  *todos() { yield this; for (const n of this.childNodes) if (n instanceof Nodo) yield* n.todos(); }
}
const document = { createElement: (t) => new Nodo(t), createElementNS: (_, t) => new Nodo(t), createTextNode: (t) => new Texto(t) };
const dir = path.join(__dirname, "../src/pagina");
const codigo = ["texto.js", "dibujo.js", "estado.js"].map((f) => fs.readFileSync(path.join(dir, f), "utf8")).join("\n");
const P = vm.runInNewContext('"use strict";' + codigo + ";({ markdown, pintar, diagrama, estadoNuevo, abrirCharla, recibir, recibirAnteriores, consulta, bloquesDe, esperaDe, partirAvisos, sinLlegados, rotulo })", { document, URL, URLSearchParams, console });

const plano = (v) => JSON.parse(JSON.stringify(v));
/** El árbol de un texto en una línea: `p(uno strong(dos))`. */
const ver = (n) => (n instanceof Texto ? n.data : n.tagName.toLowerCase() + "(" + n.childNodes.map(ver).join("") + ")");
const md = (t) => { const raiz = new Nodo("raiz"); raiz.append(...P.pintar(P.markdown(t))); return raiz; };
const arbol = (t) => md(t).childNodes.map(ver).join("");

const PELIGROS = [
  "<script>alert(1)</script>", "<img src=x onerror=alert(1)>", "<svg/onload=alert(1)>", "<iframe src=javascript:alert(1)></iframe>",
  "[x](javascript:alert(1))", "[x](JaVaScRiPt:alert(1))", "[x](data:text/html,<script>alert(1)</script>)", "[x](vbscript:x)", "[x]( java\tscript:alert(1))",
  "![x](javascript:alert(1))", "![x\" onerror=\"alert(1)](http://a/b)", "[a\" onclick=\"alert(1)](https://ejemplo.es)", "[x](https://a.es/\"onmouseover=alert(1))",
  "`<b onclick=1>`", "```html\n<script>1</script>\n```", "```\"><script>\nx\n```", "| <script>a</script> | b |\n|---|---|\n| <img onerror=1> | c |",
  "<details open ontoggle=alert(1)><summary><img src=x onerror=1></summary><script>2</script></details>",
  "> [!NOTE]\n> <script>3</script>", "- [ ] <b>x</b>", "# <a href=javascript:1>t</a>", "<a href=\"https://malo.es\">pulsa</a>", "&lt;script&gt;", "<!-- --><script>4</script>",
  "```mermaid\ngraph TD\nA[<img src=x onerror=1>] -->|<script>| B\n```", "```mermaid\npie title <script>\n\"<img onerror=1>\" : 3\n```",
];
const PERMITIDAS = new Set("RAIZ P H3 H4 H5 H6 HR BLOCKQUOTE DIV STRONG EM DEL CODE PRE SPAN SMALL A BR UL OL LI TABLE THEAD TBODY TR TH TD DL DT DD DETAILS SUMMARY FIGURE FIGCAPTION BUTTON SVG PATH RECT TEXT DEFS MARKER".split(" "));

test("el Markdown nunca mete HTML ni direcciones que ejecuten", () => {
  for (const malo of [...PELIGROS, ...PELIGROS.map((p) => "- " + p), ...PELIGROS.map((p) => "**" + p + "**\n\n> " + p)]) {
    const raiz = md(malo);
    for (const n of raiz.todos()) {
      assert.ok(PERMITIDAS.has(n.tagName), `${n.tagName} en ${malo}`);
      for (const [k, v] of Object.entries(n.attrs)) {
        assert.ok(!/^on/i.test(k) && k !== "style" && k !== "src" && k !== "srcdoc", `${k} en ${malo}`);
        if (k === "href") assert.match(v, /^https?:\/\//, malo);
      }
      assert.ok(n.eventos.every((e) => e === "click" && n.tagName === "BUTTON"), malo);
      if (n.tagName === "A") assert.equal(n.attrs.rel, "noopener noreferrer");
    }
  }
  assert.equal(arbol("a <b>negrita</b> <script>x</script>"), "p(a <b>negrita</b> <script>x</script>)", "el HTML se lee tal cual");
});

test("la página no usa ninguna vía que convierta texto en HTML o en código", () => {
  const todo = codigo + fs.readFileSync(path.join(dir, "pagina.js"), "utf8");
  assert.doesNotMatch(todo, /innerHTML|outerHTML|insertAdjacentHTML|document\.write|DOMParser|createContextualFragment|\beval\(|new Function|setHTML|srcdoc|\.style\s*=|https?:\/\/(?!www\.w3\.org)[a-z]/);
});

test("un enlace dice a dónde va si su texto no lo dice", () => {
  assert.equal(arbol("[mi banco](https://malo.es/x)"), "p(a(mi banco)small( (malo.es)))");
  assert.equal(arbol("mira https://ejemplo.es/a_b_c. Y ya"), "p(mira a(https://ejemplo.es/a_b_c). Y ya)");
  assert.equal(arbol("[x](fichero.rs)"), "p(span(x))");
  // Un corchete o una imagen dentro del texto del enlace: antes se perdía el sitio, y con `[[1]](…)` la página se colgaba.
  assert.equal(arbol("[![insignia](https://a.es/b.svg)](https://a.es) fin"), "p(a(span(imagen: insignia))small( (a.es)) fin)");
  assert.equal(arbol("según [[1]](https://a.es/x)"), "p(según a([1])small( (a.es)))");
});

test("bloques y texto en línea", () => {
  assert.equal(arbol("# T\n\nuno **dos** *tres* ~~no~~ `c*d*`\nsigue"), "h3(T)p(uno strong(dos) em(tres) del(no) code(c*d*) sigue)");
  assert.equal(arbol("a * b * c, snake_case_x y 2*3*4"), "p(a * b * c, snake_case_x y 2em(3)4)");
  assert.equal(arbol("**sin cerrar y `tampoco"), "p(**sin cerrar y `tampoco)");
  assert.equal(arbol("- uno\n  - dos\n  - tres\n- cuatro"), "ul(li(unoul(li(dos)li(tres)))li(cuatro))");
  assert.equal(arbol("3. tres\n4. cuatro\n\ntexto"), "ol(li(tres)li(cuatro))p(texto)");
  assert.equal(arbol("- a\n\n  ```sh\n  ls\n  ```\n- b"), "ul(li(afigure(figcaption(span(sh)button(Copiar))pre(code(ls))))li(b))");
  assert.equal(arbol("- [x] hecho\n- [ ] no"), "ul(li(span()hecho)li(span()no))");
  assert.equal(arbol("> cita\nsigue\n\n---"), "blockquote(p(cita sigue))hr()");
  assert.equal(arbol("> [!WARNING]\n> ojo"), "div(strong(Atención)p(ojo))");
  assert.equal(arbol("| a | b |\n|---|--:|\n| `x|y` | 2 |\n\nfin"), "div(table(thead(tr(th(a)th(b)))tbody(tr(td(code(x|y))td(2)))))p(fin)");
  assert.match(arbol("|a|b|c|d|\n|-|-|-|-|\n|1|2|3|4|"), /^div\(dl\(dt\(a\)dd\(1\)/, "con muchas columnas, fichas");
  assert.equal(arbol("<details><summary>Más</summary>\n\ndentro\n\n</details>\n\nfuera"), "details(summary(Más)p(dentro))p(fuera)");
  assert.equal(arbol("```\nsin cerrar\n**x**"), "figure(figcaption(span(texto)button(Copiar))pre(code(sin cerrar\n**x**)))");
});

test("un texto hecho para tardar no tarda", () => {
  const t = Date.now();
  for (const malo of ["*".repeat(20000), "**a ".repeat(5000), "`".repeat(20000), "` `` ".repeat(4000), "[".repeat(20000), "[a](".repeat(5000), "> ".repeat(10000), "- ".repeat(10000), "<details>".repeat(2000), "|".repeat(20000) + "\n" + "|-".repeat(9000), "_a_".repeat(6000), "((".repeat(9000), "```mermaid\ngraph TD\n" + "A-->".repeat(1900) + "\n```", "- - - - x ".repeat(2000), "https://".repeat(2500), "[" + "\\]".repeat(9000)]) md(malo);
  assert.ok(Date.now() - t < 4000, `${Date.now() - t} ms`);
});

test("diagramas sencillos y gráficas; lo que no se entiende sale como código", () => {
  const d = md("```mermaid\nflowchart LR\nA[Uno] --> B{¿Dos?}\nB -->|sí| C\nB -- no --> A\nC -.-> D((Fin))\n```");
  assert.deepEqual(plano([...d.todos()].filter((n) => n.tagName === "TEXT").map((n) => n.textContent)).sort(), ["C", "Fin", "Uno", "no", "sí", "¿Dos?"]);
  assert.match(arbol('```mermaid\npie title Reparto\n"a" : 3\n"b" : 1\n```'), /^figure\(figcaption\(Reparto\)table.*75 %.*25 %/);
  assert.match(arbol("```mermaid\nxychart-beta\nx-axis [ene, feb]\nbar [3, 4.5]\n```"), /ene.*3.*feb.*4,5/);
  for (const otro of ["sequenceDiagram\nA->>B: hola", "graph TD\nsubgraph x\nA-->B\nend", "gantt"]) assert.match(arbol("```mermaid\n" + otro + "\n```"), /^figure\(figcaption\(span\(mermaid\)/, otro);
});

const m = (n, tipo, mas) => ({ n, tipo, texto: tipo + n, at: 1000 + n, ...mas });

test("tras un corte no se pierde ni se repite nada", () => {
  const e = P.estadoNuevo();
  P.abrirCharla(e, "s");
  assert.equal(P.consulta(e), "lista=0&sesion=s");
  P.recibir(e, { lista: 3, completa: true, sesiones: [{ id: "s" }, { id: "t" }], conversacion: { sesion: "s", rev: 10, reinicio: true, mas: true, mensajes: [m(5, "usuario"), m(7, "herramienta", { acabada: false })] } });
  assert.equal(P.consulta(e), "lista=3&sesion=s&rev=10", "al volver se pide desde lo último");
  // El resultado de la orden y lo siguiente; el aviso llega dos veces porque la respuesta del primero se perdió.
  const aviso = { lista: 3, conversacion: { sesion: "s", rev: 12, mensajes: [m(7, "herramienta", { acabada: true }), m(8, "nota")] } };
  P.recibir(e, aviso);
  P.recibir(e, aviso);
  assert.deepEqual(plano([...e.charla.mensajes.keys()]), [5, 7, 8]);
  assert.equal(e.charla.mensajes.get(7).acabada, true);
  // Uno de otra conversación, o anterior a lo cargado, no entra.
  P.recibir(e, { lista: 3, conversacion: { sesion: "t", rev: 99, mensajes: [m(1, "nota")] } });
  P.recibir(e, { lista: 3, conversacion: { sesion: "s", rev: 13, mensajes: [m(2, "herramienta")] } });
  assert.deepEqual(plano([[...e.charla.mensajes.keys()], e.charla.rev]), [[5, 7, 8], 13]);
  // Los anteriores, por delante y sin huecos.
  assert.ok(P.recibirAnteriores(e, { sesion: "s", mensajes: [m(1, "usuario"), m(2, "herramienta"), m(5, "usuario")], mas: false }));
  assert.deepEqual(plano(P.bloquesDe(e.charla, "corriendo").flatMap((b) => b.ms.map((x) => x.n))), [1, 2, 5, 7, 8]);
  assert.equal(P.recibirAnteriores(e, { sesion: "t", mensajes: [], mas: true }), false);
  // La lista: solo cambia lo que llega; con `completa`, se van las que faltan.
  P.recibir(e, { lista: 4, completa: false, sesiones: [{ id: "t", estado: "permiso" }] });
  assert.equal(e.sesiones.size, 2);
  P.recibir(e, { lista: 5, completa: true, sesiones: [{ id: "t" }] });
  assert.equal(e.sesiones.size, 1);
});

test("los bloques juntan herramientas y dan la respuesta al acabar el turno", () => {
  const e = P.estadoNuevo();
  P.abrirCharla(e, "s");
  P.recibir(e, { conversacion: { sesion: "s", rev: 1, reinicio: true, mensajes: [m(0, "usuario"), m(1, "nota"), m(2, "herramienta"), m(3, "herramienta"), m(4, "usuario", { a_medias: true }), m(5, "nota"), m(6, "nota", { autor: "otro" })] } });
  const tipos = (estado) => plano(P.bloquesDe(e.charla, estado).map((b) => b.tipo + b.ms.length));
  assert.deepEqual(tipos("corriendo"), ["usuario1", "nota1", "herramienta2", "usuario1", "nota1", "nota1"]);
  assert.deepEqual(tipos("tu-turno"), ["usuario1", "nota1", "herramienta2", "usuario1", "respuesta1", "nota1"]);
  const antes = P.bloquesDe(e.charla, "corriendo")[2].sello;
  P.recibir(e, { conversacion: { sesion: "s", rev: 2, mensajes: [m(3, "herramienta", { acabada: true })] } });
  assert.notEqual(P.bloquesDe(e.charla, "corriendo")[2].sello, antes, "se vuelve a pintar");
});

test("la espera entre intentos crece hasta 30 s", () => {
  assert.deepEqual([0, 1, 2, 3, 4, 5, 50].map((i) => P.esperaDe(i, 0.5)), [1000, 2000, 4000, 8000, 16000, 30000, 30000]);
  assert.ok(P.esperaDe(9, 0) >= 22500 && P.esperaDe(9, 1) <= 37500);
});

test("los avisos se parten bien aunque lleguen a trozos", () => {
  const a = P.partirAvisos('data: {"a":1}\n\n:\n\nevent: fin\ndata: {}\n\ndata: {"b"');
  assert.deepEqual(plano(a), { avisos: [{ tipo: "", datos: { a: 1 } }, { tipo: "fin", datos: {} }], resto: 'data: {"b"' });
  assert.deepEqual(plano(P.partirAvisos(a.resto + ":2}\n\n").avisos), [{ tipo: "", datos: { b: 2 } }]);
});

test("un envío desaparece cuando su mensaje sale en la conversación, y solo él", () => {
  const e = P.estadoNuevo();
  P.abrirCharla(e, "s");
  P.recibir(e, { conversacion: { sesion: "s", rev: 1, reinicio: true, mensajes: [m(0, "usuario", { texto: "sigue" })] } });
  const envio = (texto, mas) => ({ sesion: "s", texto, tras: 0, estado: "enviado", ...mas });
  const quedan = (l) => plano(P.sinLlegados(l, e.charla).map((p) => p.texto));
  assert.deepEqual(quedan([envio("sigue")]), ["sigue"], "el de antes no es este");
  P.recibir(e, { conversacion: { sesion: "s", rev: 2, mensajes: [m(1, "usuario", { texto: "sigue " })] } });
  assert.deepEqual(quedan([envio("sigue"), envio("sigue"), envio("otro"), envio("sigue", { sesion: "t" })]), ["sigue", "otro", "sigue"]);
  // Sin respuesta del PC no se sabía si llegó: si sale en la conversación, llegó, y no hay nada que reintentar.
  assert.deepEqual(quedan([envio("sigue", { estado: "fallo" })]), []);
  assert.deepEqual(quedan([envio("sigue", { estado: "fallo", rechazado: true })]), ["sigue"], "uno que Arusty rechazó no llegó");
  const dos = [envio("sigue", { estado: "fallo" }), envio("sigue")];
  assert.deepEqual(plano(P.sinLlegados(dos, e.charla).map((p) => p.estado)), ["fallo"], "el confirmado va primero");
});

test("los rótulos llevan su texto para quien no ve el dibujo", () => {
  assert.equal(P.rotulo("¿Sesión?").childNodes[0].textContent, "¿Sesión?");
});

test("el aviso de sin conexión se lee en todas las skins", () => {
  // La franja de «Retro» es clara: encima solo se lee su propio color de texto.
  const css = fs.readFileSync(path.join(dir, "pagina.css"), "utf8");
  assert.match(css, /#corte \{[^}]*background: var\(--franja\); color: var\(--franja-texto\)/);
});
