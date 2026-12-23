// Dibujos: la letra de píxeles, los muñecos, los iconos y el cielo de «Píxel» y «Cosmic» (los mismos de `pixel_font.rs`,
// `mascot.rs` y `pixel_art.rs` de Arusty), los diagramas `mermaid` sencillos y las gráficas de barras.

const SVG = "http://www.w3.org/2000/svg";

function s(tag, attrs, ...hijos) {
  const e = document.createElementNS(SVG, tag);
  for (const [k, v] of Object.entries(attrs || {})) if (v !== null && v !== undefined) e.setAttribute(k, String(v));
  return añadir(e, hijos);
}

/** Un dibujo de píxeles: filas de letras y el color de cada letra. `p`, puntos de la página por píxel. */
function dibujo(filas, colores, clase, p = 2) {
  const w = Math.max(...filas.map((f) => f.length)), alto = filas.length, trazos = {};
  filas.forEach((f, y) => {
    for (let x = 0; x < f.length;) {
      const c = f[x];
      let n = 1;
      while (f[x + n] === c) n++;
      if (colores[c]) trazos[c] = (trazos[c] || "") + `M${x} ${y}h${n}v1h-${n}z`;
      x += n;
    }
  });
  return s("svg", { class: clase || null, viewBox: `0 0 ${w} ${alto}`, width: w * p, height: alto * p, "shape-rendering": "crispEdges", "aria-hidden": "true" },
    Object.entries(trazos).map(([c, d]) => s("path", { fill: colores[c], d })));
}

/** Letra 5×7: siete filas de cinco bits, cada una en un dígito en base 32. */
const LETRAS = {"A":"ehhvhhh","B":"uhhuhhu","C":"ehggghe","D":"uhhhhhu","E":"vgguggv","F":"vgguggg","G":"ehgnhhf","H":"hhhvhhh","I":"e44444e","J":"72222ic","K":"hikokih","L":"ggggggv","M":"hrllhhh","N":"hhpljhh","O":"ehhhhhe","P":"uhhuggg","Q":"ehhhlid","R":"uhhukih","S":"fgge11u","T":"v444444","U":"hhhhhhe","V":"hhhhha4","W":"hhhllla","X":"hha4ahh","Y":"hha4444","Z":"v1248gv","0":"ehjlphe","1":"4c4444e","2":"eh1248v","3":"v2421he","4":"26aiv22","5":"vgu11he","6":"68guhhe","7":"v124888","8":"ehhehhe","9":"ehhf12c",":":"0440440",".":"00000cc","…":"000000l","·":"0004000","-":"000v000","!":"4444404","?":"eh12404","¡":"4044444","¿":"4048ghe","/":"11248gg","%":"op248j3","+":"044v440",",":"0000448","@":"ehnlnge","↑":"4el4444","↓":"444le40","(":"48ggg84",")":"4211124","«":"05aka50","»":"0ka5ak0","✕":"0ha4ah0","\"":"aa00000","#":"aavavaa","$":"4fke5u4","&":"cik8lid","'":"4400000","*":"04lel40",";":"0440448","<":"248g842","=":"00v0v00",">":"8421248","[":"e88888e","\\":"gg84211","]":"e22222e","^":"4ah0000","_":"000000v","`":"8400000","{":"2448442","|":"4444444","}":"8442448","~":"008l200"};

/** Un rótulo: en letra de píxeles con las skins de píxeles y en la letra normal con las demás (lo elige el CSS). */
function rotulo(texto, clase, p = 2) {
  let x = 0, d = "";
  for (const c of texto.toUpperCase()) {
    const base = c.normalize("NFD"), filas = LETRAS[c] || LETRAS[base[0]];
    if (!filas) { x += 4; continue; }
    [...filas].forEach((f, y) => {
      const bits = parseInt(f, 32);
      for (let i = 0; i < 5; i++) if (bits & (16 >> i)) d += `M${x + i} ${y + 1}h1v1h-1z`;
    });
    if (base[1] === "\u0301") d += `M${x + 3} 0h1v1h-1z`;
    if (base[1] === "\u0303") d += `M${x + 1} 0h3v1h-3z`;
    x += 6;
  }
  const w = Math.max(1, x - 1);
  return h("span", { class: "rotulo " + (clase || "") }, h("span", null, texto),
    s("svg", { viewBox: `0 0 ${w} 8`, width: w * p, height: 8 * p, "shape-rendering": "crispEdges", "aria-hidden": "true" }, s("path", { fill: "currentColor", d })));
}

function mezcla(a, b, t) {
  const n = (c, k) => parseInt(c.slice(1 + k * 2, 3 + k * 2), 16);
  return "#" + [0, 1, 2].map((k) => Math.round(n(a, k) + (n(b, k) - n(a, k)) * t).toString(16).padStart(2, "0")).join("");
}

const CLAUDE = "#e8834a", CODEX = "#2fbf6a";
const colorAgente = (agente) => (/codex/i.test(agente || "") ? CODEX : CLAUDE);

/** El muñeco en pequeño según el estado de su sesión: anda, pregunta, está listo o duerme. */
function muñeco(estado, agente) {
  const duerme = estado === "cerrada" || estado === "sin-datos";
  let color = colorAgente(agente);
  if (duerme) color = mezcla(mezcla(color, "#8a8a9a", 0.75), "#17132a", 0.35);
  const colores = { h: mezcla(color, "#ffffff", 0.4), o: color, d: mezcla(color, "#17132a", 0.35), x: "#17132a", g: "#ffd34a", v: "#5fd98a", z: "#b4a6ff", r: "#ff7b7b" };
  const ancho = "             ";
  const marca = estado === "permiso" ? [".xxxx", ".xggx", ".xggx", ".xggx", ".xxxx", ".xggx", ".xggx", ".xxxx"]
    : estado === "fallo" ? [".xxxx", ".xrrx", ".xrrx", ".xrrx", ".xxxx", ".xrrx", ".xrrx", ".xxxx"]
    : estado === "tu-turno" ? [".", "xxxx", "xvvx", "xvvx", "xxxx"]
    : duerme ? ["zzzz", "..z", ".z", "zzzz"] : [];
  const cuerpo = duerme
    ? ["", "", "", "", "", ".hhhhhhhh.", ".hoooooooo", ".xxooooxx.", "oooooooooo", "oddddddddo", ".dddddddd."]
    : ["", "", "", ".hhhhhhhh.", ".oxooooxo.", ".oooooooo.", "oooooooooo", "oooooooooo", ".dddddddd."];
  const con = (patas) => [...cuerpo, ...patas].map((f, y) => ((f + ancho).slice(0, duerme ? 10 : 9) + (marca[y] || "")).padEnd(14, " "));
  const quietas = duerme ? [] : [".d.d..d.d.", ".d.d..d.d."];
  if (estado !== "corriendo") return h("span", { class: "muñeco" }, dibujo(con(quietas), colores));
  return h("span", { class: "muñeco anda" }, dibujo(con(quietas), colores, "paso1"), dibujo(con(["..d.dd.d..", "..d.dd.d.."]), colores, "paso2"));
}

const CARA = ["", "", "...hhhhhhhhhhhh...", "..hhoooooooooood..", "..hooooooooooood..", "..hoowxoooowxood..", "..hooxxooooxxood..", "..hooxxooooxxood..",
  "..hooooooooooood..", "hhooooooooooooooho", "hooooooooooooooood", "ddoooooooooooooodd", "..oooooooooooodd..", "..oooooooooooodd..", "..dddddddddddddd..", "...ddd......ddd...", "", ""];

/** El retrato de quien contesta, para la cabecera de su globo. */
function retrato(agente) {
  const c = colorAgente(agente);
  return h("span", { class: "retrato" }, dibujo(CARA, { h: mezcla(c, "#ffffff", 0.4), o: c, d: mezcla(c, "#17132a", 0.35), x: "#17132a", w: "#ffffff" }));
}

/** El pico de un globo: hacia el retrato, arriba, o hacia quien escribe, abajo a la derecha (`pixel_balloon.rs`). */
const PICOS = {
  sube: ["d.......", "bd......", "bbd.....", "bbbb....", "bbbbb...", "bbfbbb..", "bbffbbb.", "bbfffbbb", "bbffffbb"],
  baja: ["bbffffbb", "bbbfffbb", ".bbbffbb", "..bbbfbb", "...bbbbb", "....bbbb", ".....dbb", "......db", ".......d"],
};
const pico = (cual) => dibujo(PICOS[cual], { b: "var(--borde)", d: "var(--canto)", f: "var(--relleno)" }, "pico");

const ICONOS = {
  terminal: ["#########", "#+++++++#", "#+o+++++#", "#++o++++#", "#+o+++++#", "#+++oo++#", "#+++++++#", "#########", "..#####.."],
  libro: [".........", ".###.###.", "#ooo#ooo#", "#o+o#o+o#", "#ooo#ooo#", "#o+o#o+o#", "#ooo#ooo#", "####+####", "....+...."],
  lupa: [".####....", "#oo++#...", "#o+++#...", "#++++#...", "#++++#...", ".####....", ".....##..", "......##.", ".......##"],
  lapiz: [".......++", "......o++", ".....###o", "....###o.", "...###o..", "..###o...", ".o##o....", ".+oo.....", "++......."],
  cabeza: [".........", ".ooooooo.", ".#######.", ".#x###x#.", "#########", "#########", ".+++++++.", ".+.+.+.+.", "........."],
  mundo: ["..#####..", ".#oo+###.", "#ooo++###", "#oo++oo##", "#++++ooo#", "##+++ooo#", "###+++o##", ".###+++#.", "..#####.."],
  enchufe: ["..o...o..", "..o...o..", ".#######.", ".#o####+.", ".######+.", "..####+..", "...##+...", "....#....", "....####."],
  rueda: ["...###...", ".#.###.#.", "..#####..", "###+++###", "###+++###", "###+++###", "..#####..", ".#.###.#.", "...###..."],
  bien: ["......#", ".....##", "#...##.", "##.##..", ".###...", "..#...."],
  mal: ["#....#", "##..##", ".####.", ".####.", "##..##", "#....#"],
  arena: ["#######", ".#ooo#.", "..#o#..", "...#...", "..#.#..", ".#.o.#.", "#######"],
  derecha: ["#..", "##.", "###", "##.", "#.."],
  izquierda: ["...#", "..##", ".###", "####", ".###", "..##", "...#"],
  abajo: ["#######", ".#####.", "..###..", "...#..."],
  enviar: ["##.....", "####...", "######.", "#######", "######.", "####...", "##....."],
  menu: ["##", "##", "..", "##", "##", "..", "##", "##"],
};

function icono(nombre, color, clase, p) {
  return dibujo(ICONOS[nombre], color ? { "#": color, "+": mezcla(color, "#17132a", 0.45), o: mezcla(color, "#ffffff", 0.45), x: "#17132a" } : { "#": "currentColor", "+": "currentColor", o: "currentColor" }, clase || "icono", p);
}

/** Icono y color de una herramienta por su nombre (`pixel_art::tool`). */
function herramienta(n) {
  if (/^(Bash|BashOutput|KillShell|TaskOutput|PowerShell|shell|exec_command|fish)/.test(n)) return ["terminal", "#5fd99a"];
  if (/^(Read|NotebookRead)$/.test(n)) return ["libro", "#7ab8ff"];
  if (/^(Grep|Glob|ToolSearch)$/.test(n)) return ["lupa", "#6fe0e8"];
  if (/^(Edit|MultiEdit|Write|NotebookEdit|apply_patch)$/.test(n)) return ["lapiz", "#ffc45c"];
  if (/^(Task|Agent|spawn_agent)$/.test(n)) return ["cabeza", "#e8834a"];
  if (/^(WebFetch|WebSearch)$/.test(n)) return ["mundo", "#5fa8ff"];
  if (/^mcp__/.test(n)) return ["enchufe", "#e68ce0"];
  return ["rueda", "#b4b0d8"];
}

// ---- El escenario de «Cosmic» ----

const CIELOS = {
  madrugada: ["#10132a", "#131731", "#171c39", "#1b2342", "#202b4c"],
  alba: ["#181631", "#1f193a", "#291d42", "#352246", "#402848"],
  dia: ["#161a37", "#19203f", "#1d2648", "#202b4e", "#253253"],
  ocaso: ["#191531", "#221839", "#2e1b3e", "#3b203e", "#48283c"],
  noche: ["#15132a", "#191730", "#1d1b37", "#231f42", "#2b244f"],
};
const franja = (hora) => (hora < 6 ? "madrugada" : hora < 9 ? "alba" : hora < 17 ? "dia" : hora < 20 ? "ocaso" : "noche");

function azar(semilla) {
  let x = semilla >>> 0;
  return (n) => { x ^= x << 13; x >>>= 0; x ^= x >>> 17; x ^= x << 5; x >>>= 0; return x % n; };
}
const BAYER = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
const trama = (x, y) => (BAYER[y % 4][x % 4] + 0.5) / 16;

function banda(cs, v, x, y) {
  const f = Math.min(1, Math.max(0, v)) * (cs.length - 1), i = Math.min(Math.floor(f), cs.length - 2);
  return cs[i + (Math.min(1, Math.max(0, (f - i - 0.3) / 0.4)) > trama(x, y) ? 1 : 0)];
}

/** Pinta el cielo en `lienzo` (un píxel del dibujo son 2 puntos): bandas tramadas y estrellas quietas. */
function pintarCielo(lienzo, ancho, alto, hora) {
  const w = lienzo.width = Math.ceil(ancho / 2), al = lienzo.height = Math.ceil(alto / 2), g = lienzo.getContext("2d");
  const f = franja(hora), cs = CIELOS[f];
  for (let y = 0; y < al; y++) {
    const v = 1 - (al - 1 - y) / 460;
    // Una fila lisa se pinta de una vez; solo el paso entre dos bandas va píxel a píxel.
    const fila = [0, 1, 2, 3].map((x) => banda(cs, v, x, y));
    g.fillStyle = fila[0];
    g.fillRect(0, y, w, 1);
    for (let k = 1; k < 4; k++) {
      if (fila[k] === fila[0]) continue;
      g.fillStyle = fila[k];
      for (let x = k; x < w; x += 4) g.fillRect(x, y, 1, 1);
    }
  }
  const n = azar(0x9e3779b9);
  for (let k = Math.floor((w * al) / (f === "dia" ? 2600 : 900)); k > 0; k--) {
    const x = n(w), y = n(al), tipo = n(24);
    g.fillStyle = ["#ffffff", "#b4a6ff", "#ffd9a0"][n(3)];
    if (tipo === 0) {
      g.globalAlpha = 0.75; g.fillRect(x + 1, y + 1, 1, 1);
      g.globalAlpha = 0.28; for (const [a, b] of [[1, 0], [0, 1], [2, 1], [1, 2]]) g.fillRect(x + a, y + b, 1, 1);
    } else { g.globalAlpha = tipo < 6 ? 0.5 : 0.2; g.fillRect(x, y, 1, 1); }
  }
  g.globalAlpha = 1;
}

/** Colinas con pinos, hierba y tierra, sobre fondo transparente. */
function pintarSuelo(lienzo, ancho, alto, hora) {
  const w = lienzo.width = Math.ceil(ancho / 2), al = lienzo.height = Math.ceil(alto / 2), g = lienzo.getContext("2d");
  const cs = CIELOS[franja(hora)], tierra = 7, base = al - tierra;
  const lejos = mezcla(cs[4], cs[0], 0.35), cerca = mezcla(cs[3], "#17132a", 0.45);
  const hierba = ["#6fb08c", "#3f7a66", "#2a5550"].map((c) => mezcla(c, cs[4], 0.3));
  const onda = (x, partes) => partes.reduce((t, [n, a, f]) => t + a * Math.sin((x * n * 2 * Math.PI) / 512 + f), 0);
  const px = (x, y, c, n = 1, m = 1) => { g.fillStyle = c; g.fillRect(x, y, n, m); };
  const k = Math.min(1, base / 40);
  for (let x = 0; x < w; x++) {
    const atras = Math.floor((24 + onda(x, [[3, 9, 0.4], [7, 4, 2], [17, 1.5, 1]])) * k);
    px(x, base - atras, lejos, 1, atras);
  }
  const delante = (x) => Math.floor((10 + onda(x, [[2, 5, 3], [5, 3, 0], [13, 1.2, 0.5]])) * k);
  for (let x = 0; x < w; x++) px(x, base - delante(x), cerca, 1, delante(x));
  const n = azar(0x12345671);
  for (let i = 0; i < Math.ceil(w / 18); i++) {
    const x = n(w), alt = 7 + n(5), pie = delante(x) - 2;
    for (let j = 0; j < alt; j++) {
      const medio = Math.max(0, Math.floor((alt - 1 - j) / 2) - (j % 3 === 2 && j + 2 < alt ? 1 : 0));
      px(x - medio, base - 1 - pie - j, cerca, medio * 2 + 1);
    }
  }
  for (let x = 0; x < w; x++) {
    px(x, base, hierba[0]);
    px(x, base + 1, trama(x, 1) < 0.4 ? hierba[0] : hierba[1]);
    px(x, base + 2, hierba[1]);
    px(x, base + 3, Math.floor((x * 7) / 5) % 4 < 2 ? hierba[1] : hierba[2]);
    px(x, base + 4, Math.floor((x * 7) / 5) % 4 < 2 ? hierba[2] : "#2c2444", 1, 1);
    px(x, base + 5, "#241d3a", 1, 2);
  }
  for (let i = 0; i < w / 7; i++) {
    const x = n(w);
    [[0, 1], [1, 1], [1, 2], [2, 1]].slice(0, 1 + n(4)).forEach(([a, b]) => px(x + a, base - b, hierba[b - 1]));
  }
}

// ---- Diagramas y gráficas ----

/** El dibujo de un `mermaid`, o `null` si no es de los que se entienden: entonces sale el código. */
function diagrama(texto) {
  if (texto.length > 8192) return null;
  const lineas = texto.split("\n").map((l) => l.replace(/%%.*$/, "").trim()).filter(Boolean);
  const b = barras(lineas);
  if (b) return b;
  const g = grafo(lineas);
  return g && pintarGrafo(g);
}

/** `pie` y `xychart-beta` de una serie: `{titulo, filas: [[rótulo, valor]], parte}`. */
function datosBarras(lineas) {
  const limpio = (t) => t.trim().replace(/^"(.*)"$/, "$1");
  if (/^pie\b/.test(lineas[0] || "")) {
    let titulo = (/title +(.+)$/.exec(lineas[0]) || [])[1] || "";
    const filas = [];
    for (const l of lineas.slice(1)) {
      const t = /^title +(.+)$/.exec(l), m = /^"([^"]+)" *: *(\d+(?:\.\d+)?)$/.exec(l);
      if (t) titulo = t[1]; else if (m) filas.push([m[1], Number(m[2])]); else if (l !== "showData") return null;
    }
    return filas.length ? { titulo, filas, parte: true } : null;
  }
  if (!/^xychart(-beta)?\b/.test(lineas[0] || "")) return null;
  let titulo = "", nombres = null, valores = null;
  for (const l of lineas.slice(1)) {
    const m = /^(title|x-axis|y-axis|bar|line)\b *(.*)$/.exec(l);
    if (!m) return null;
    const corchetes = /\[([^\]]*)\]/.exec(m[2]);
    if (m[1] === "title") titulo = limpio(m[2]);
    else if (m[1] === "x-axis" && corchetes) nombres = corchetes[1].match(/"[^"]*"|[^,]+/g).map(limpio);
    else if (m[1] === "bar" || m[1] === "line") {
      if (valores || !corchetes) return null;
      valores = corchetes[1].split(",").map(Number);
    }
  }
  if (!nombres || !valores || nombres.length !== valores.length || valores.some((v) => !Number.isFinite(v) || v < 0)) return null;
  return { titulo, filas: nombres.map((n, i) => [n, valores[i]]), parte: false };
}

/** Barras horizontales de un solo color, con su rótulo y su valor escritos: se leen sin eje ni leyenda. */
function barras(lineas) {
  const d = datosBarras(lineas);
  if (!d || d.filas.length > 24) return null;
  const max = Math.max(...d.filas.map((f) => f[1])) || 1, total = d.filas.reduce((t, f) => t + f[1], 0) || 1;
  const num = (v) => v.toLocaleString("es-ES", { maximumFractionDigits: 2 });
  return h("figure", { class: "grafica" }, d.titulo && h("figcaption", null, d.titulo),
    h("table", null, h("tbody", null, d.filas.map(([n, v]) => h("tr", null, h("th", { scope: "row" }, n),
      h("td", null, s("svg", { class: "barra", viewBox: "0 0 100 10", preserveAspectRatio: "none", "aria-hidden": "true" }, s("rect", { width: 100, height: 10 }), s("rect", { width: (v / max) * 100, height: 10 }))),
      h("td", { class: "valor" }, num(v), d.parte && h("small", null, " " + Math.round((v / total) * 100) + " %")))))));
}

/** Lee un `flowchart` sencillo: `{nodos: [{id, texto, forma}], flechas: [{de, a, texto, linea}]}`. */
function grafo(lineas) {
  if (!/^(graph|flowchart)\b/.test(lineas[0] || "")) return null;
  const nodos = new Map(), flechas = [];
  const limpio = (t) => t.trim().replace(/^["`]+|["`]+$/g, "").replace(/<br *\/?>|\\n/gi, "\n").replace(/<\/?[bi]>/gi, "").replace(/#quot;|&quot;/g, '"').replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&amp;/g, "&");
  const NODO = /^([\p{L}\p{N}_]+(?:[-.][\p{L}\p{N}_]+)*) *(\(\((.+?)\)\)|\(\[(.+?)\]\)|\[\[(.+?)\]\]|\[\((.+?)\)\]|\[("[^"]*"|[^\]]*)\]|\(("[^"]*"|[^)]*)\)|\{\{(.+?)\}\}|\{("[^"]*"|[^}]*)\})?(?::::[\w-]+)?/u;
  const FLECHA = /^(<?(?:--+|==+|-\.+-)[>xo]?)(?: *\|([^|]*)\|)?|^(--|==|-\.) +(.+?) +(-->|---|==>|===|\.->|\.-)/;
  const leerNodos = (r) => {
    const ids = [];
    for (;;) {
      const m = NODO.exec(r);
      if (!m) return null;
      const texto = m.slice(3).find((t) => t !== undefined);
      if (!nodos.has(m[1])) nodos.set(m[1], { id: m[1], texto: m[1], forma: "caja" });
      if (texto !== undefined) Object.assign(nodos.get(m[1]), { texto: limpio(texto), forma: m[2][0] === "{" ? "rombo" : m[2][0] === "(" ? "redonda" : "caja" });
      ids.push(m[1]);
      r = r.slice(m[0].length).trimStart();
      if (r[0] !== "&") return { ids, r };
      r = r.slice(1).trimStart();
    }
  };
  const horizontal = /^\w+ +(LR|RL)/.test(lineas[0]);
  for (const l of lineas.slice(1).flatMap((x) => x.split(";")).map((x) => x.trim()).filter(Boolean)) {
    if (/^(classDef|class|style|linkStyle|click|direction)\b/.test(l)) continue;
    let a = leerNodos(l);
    if (!a) return null;
    while (a.r) {
      const m = FLECHA.exec(a.r);
      if (!m) return null;
      const b = leerNodos(a.r.slice(m[0].length).trimStart());
      if (!b) return null;
      const raya = m[1] || m[3] + m[5];
      for (const de of a.ids) for (const c of b.ids) flechas.push({ de, a: c, texto: limpio(m[2] || m[4] || ""), punta: /[>xo]$/.test(raya), linea: raya.includes(".") ? "puntos" : raya.includes("=") ? "gruesa" : "" });
      a = b;
    }
  }
  return nodos.size && nodos.size <= 60 && flechas.length <= 90 ? { nodos: [...nodos.values()], flechas, horizontal } : null;
}

/** Coloca los nodos por capas, de arriba abajo (en un móvil no cabe a lo ancho), y traza las flechas en ángulo recto. */
function pintarGrafo(g) {
  const LETRA_W = 7.4, LINEA = 17, MAX = 20;
  const partir = (t) => t.split("\n").flatMap((l) => {
    const out = [""];
    for (const p of l.split(" ")) {
      if ((out[out.length - 1] + " " + p).trim().length > MAX && out[out.length - 1]) out.push(p); else out[out.length - 1] = (out[out.length - 1] + " " + p).trim();
    }
    return out;
  });
  const por = new Map(g.nodos.map((n) => [n.id, Object.assign(n, { capa: 0, lineas: partir(n.texto) })]));
  // Las flechas que vuelven a un nodo aún abierto cierran un ciclo: no cuentan para las capas.
  const vista = new Map(), vueltas = new Set();
  const salen = new Map(g.nodos.map((n) => [n.id, g.flechas.filter((f) => f.de === n.id)]));
  const andar = (id) => {
    vista.set(id, 1);
    for (const f of salen.get(id)) { if (vista.get(f.a) === 1) vueltas.add(f); else if (!vista.has(f.a)) andar(f.a); }
    vista.set(id, 2);
  };
  for (const n of g.nodos) if (!vista.has(n.id)) andar(n.id);
  for (let k = 0, cambia = true; cambia && k <= g.nodos.length; k++) {
    cambia = false;
    for (const f of g.flechas) if (!vueltas.has(f) && por.get(f.a).capa < por.get(f.de).capa + 1) { por.get(f.a).capa = por.get(f.de).capa + 1; cambia = true; }
  }
  const capas = [];
  for (const n of g.nodos) (capas[n.capa] = capas[n.capa] || []).push(n);
  for (const n of g.nodos) {
    n.w = Math.max(44, Math.max(...n.lineas.map((l) => l.length)) * LETRA_W + (n.forma === "rombo" ? 44 : 24));
    n.h = n.lineas.length * LINEA + (n.forma === "rombo" ? 26 : 14);
  }
  // Cada nodo, cerca de quien lo señala.
  for (const c of capas.slice(1)) {
    const centro = (n) => { const e = g.flechas.filter((f) => f.a === n.id && !vueltas.has(f)).map((f) => capas[por.get(f.de).capa].indexOf(por.get(f.de))); return e.length ? e.reduce((a, b) => a + b, 0) / e.length : 0; };
    c.map((n) => [centro(n), n]).sort((a, b) => a[0] - b[0]).forEach((p, i) => { c[i] = p[1]; });
  }
  const ancho = Math.max(...capas.map((c) => c.reduce((t, n) => t + n.w + 18, -18)));
  let y = 4;
  for (const c of capas) {
    const alto = Math.max(...c.map((n) => n.h));
    let x = (ancho - c.reduce((t, n) => t + n.w + 18, -18)) / 2;
    for (const n of c) { n.x = x; n.y = y + (alto - n.h) / 2; x += n.w + 18; }
    y += alto + (g.flechas.some((f) => f.texto) ? 44 : 30);
  }
  let carril = ancho + 4, derecha = ancho;
  const trazos = [], rotulos = [], cajas = [];
  const cartel = (x, yy, t) => {
    const w = t.length * 6.6 + 8;
    derecha = Math.max(derecha, x + w / 2);
    rotulos.push(s("rect", { class: "fondo", x: x - w / 2, y: yy - 9, width: w, height: 17 }), s("text", { class: "sobre", x, y: yy + 4 }, t));
  };
  for (const f of g.flechas) {
    const a = por.get(f.de), b = por.get(f.a), salidas = salen.get(f.de).filter((x) => !vueltas.has(x));
    let d;
    if (b.capa === a.capa + 1) {
      const i = salidas.indexOf(f), x1 = a.x + (a.w * (i + 1)) / (salidas.length + 1), y1 = a.forma === "rombo" ? a.y + a.h - (Math.abs(x1 - a.x - a.w / 2) / (a.w / 2)) * (a.h / 2) : a.y + a.h;
      const x2 = b.x + b.w / 2, medio = b.y - 16;
      d = `M${x1} ${y1}V${medio}H${x2}V${b.y - 2}`;
      if (f.texto) cartel(Math.abs(x1 - x2) < 12 ? x2 : (x1 + x2) / 2, Math.abs(x1 - x2) < 12 ? (y1 + medio) / 2 + 2 : medio, f.texto);
    } else {
      // Vuelta atrás o salto de varias capas: por un carril a la derecha, sin pasar por encima de otros nodos.
      carril += 14;
      derecha = Math.max(derecha, carril + 2);
      d = `M${a.x + a.w} ${a.y + a.h / 2}H${carril}V${b.y + b.h / 2 + (b.capa < a.capa ? 5 : -5)}H${b.x + b.w + 2}`;
      if (f.texto) cartel(carril, (a.y + b.y + b.h) / 2, f.texto);
    }
    trazos.push(s("path", { class: "flecha " + f.linea, d, "marker-end": f.punta ? "url(#punta)" : null }));
  }
  for (const n of g.nodos) {
    const { x, y: ny, w, h: al } = n;
    cajas.push(n.forma === "rombo" ? s("path", { class: "nodo rombo", d: `M${x + w / 2} ${ny}L${x + w} ${ny + al / 2}L${x + w / 2} ${ny + al}L${x} ${ny + al / 2}Z` })
      : s("rect", { class: "nodo", x, y: ny, width: w, height: al, rx: n.forma === "redonda" ? al / 2 : 0 }));
    n.lineas.forEach((l, i) => cajas.push(s("text", { x: x + w / 2, y: ny + al / 2 + (i - (n.lineas.length - 1) / 2) * LINEA + 4.5 }, l)));
  }
  const w = derecha + 6, alto = Math.max(...g.nodos.map((n) => n.y + n.h)) + 5;
  return h("div", { class: "diagrama", tabindex: "0" }, s("svg", { viewBox: `-3 0 ${w + 3} ${alto}`, width: Math.round(w + 3), height: Math.round(alto), role: "img", "aria-label": "Diagrama: " + g.flechas.map((f) => por.get(f.de).texto + " → " + por.get(f.a).texto).join("; ") },
    s("defs", null, s("marker", { id: "punta", viewBox: "0 0 8 8", refX: 6, refY: 4, markerWidth: 8, markerHeight: 8, orient: "auto", markerUnits: "userSpaceOnUse" }, s("path", { class: "punta", d: "M0 0L8 4L0 8Z" }))),
    trazos, rotulos, cajas));
}
