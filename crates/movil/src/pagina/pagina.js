// La página: la conexión de avisos, las dos vistas (sesiones y conversación) y el cuadro de escribir.

const $ = (id) => document.getElementById(id);
const E = estadoNuevo();
const NOMBRES = { corriendo: "Trabajando", permiso: "Pide permiso", "tu-turno": "Tu turno", fallo: "Se paró", cerrada: "Cerrada", "sin-datos": "Sin datos" };
const PIXELES = new Set(["pixel", "cosmic"]);

function guardado(clave, otro) {
  try { return JSON.parse(localStorage.getItem(clave)) ?? otro; } catch (e) { return otro; }
}
const guardar = (clave, v) => { try { localStorage.setItem(clave, JSON.stringify(v)); } catch (e) { /* sin sitio: solo se pierde el recuerdo */ } };

// La clave llega una vez en el fragmento de la URL: se guarda y se borra de la barra y del historial.
const llega = /^#clave=([0-9a-f]{64})$/.exec(location.hash);
if (llega) {
  localStorage.setItem("clave", llega[1]);
  history.replaceState(null, "", "/");
}
const cabeceras = () => ({ "X-Arusty-Clave": localStorage.getItem("clave") || "" });

class Fallo extends Error {
  constructor(msg, codigo) { super(msg); this.codigo = codigo; }
}

/** Una petición corta a la API. Lanza `Fallo`: sin `codigo`, no hubo respuesta y no se sabe si llegó. */
async function api(url, cuerpo) {
  const opciones = { headers: cabeceras(), cache: "no-store", signal: AbortSignal.timeout(20000) };
  if (cuerpo) Object.assign(opciones, { method: "POST", body: JSON.stringify(cuerpo), headers: { ...cabeceras(), "Content-Type": "application/json" } });
  let r;
  try { r = await fetch(url, opciones); } catch (e) { throw new Fallo("no hay conexión con el PC"); }
  const j = await r.json().catch(() => null);
  if (r.status === 401) fuera();
  if (!j || !j.ok) throw new Fallo((j && j.error) || "error " + r.status + " del puente", r.status);
  return j.datos;
}

// ---- Conexión de avisos ----

/** Sin bytes durante este tiempo la conexión está muerta: el puente manda un latido cada 15 s. */
const CALLADA = 40000;
let conexion = null;      // AbortController de la que hay
let despertar = null;     // corta la espera entre dos intentos
let acabada = false;      // la sesión ya no vale: no se intenta más
let intento = 0;

/** Deja la conexión que haya y abre otra ya, con lo que se tiene ahora. */
function reconectar() {
  intento = 0;
  if (conexion) conexion.abort();
  if (despertar) despertar();
}

async function vivir() {
  while (!acabada) {
    if (document.hidden) await new Promise((ok) => { despertar = ok; });
    else {
      const bien = await escuchar();
      if (!acabada && !document.hidden && !bien) {
        const ms = esperaDe(intento++, Math.random());
        enlace("cortada");
        await new Promise((ok) => { despertar = ok; setTimeout(ok, ms); });
      }
    }
    despertar = null;
  }
}

/** Una conexión hasta que se corta. `true` si se cortó adrede: la siguiente va sin espera. */
async function escuchar() {
  const mia = conexion = new AbortController();
  let reloj;
  const vigilar = () => { clearTimeout(reloj); reloj = setTimeout(() => mia.abort("callada"), CALLADA); };
  try {
    vigilar();
    const r = await fetch("/api/vivo?" + consulta(E), { headers: cabeceras(), cache: "no-store", signal: mia.signal });
    if (r.status === 401) { fuera(); return true; }
    if (!r.ok) return false;
    const lector = r.body.pipeThrough(new TextDecoderStream()).getReader();
    let resto = "";
    for (;;) {
      const { value, done } = await lector.read();
      if (done || mia.signal.aborted) break;
      vigilar();
      intento = 0;
      enlace("viva");
      const p = partirAvisos(resto + value);
      resto = p.resto;
      for (const a of p.avisos) {
        if (a.tipo === "fin") { fuera(); return true; }
        if (a.tipo === "sin-sesion") sinSesion();
        else if (!a.tipo) mostrar(recibir(E, a.datos));
      }
    }
  } catch (e) { /* cortada: se vuelve a intentar */ } finally {
    clearTimeout(reloj);
  }
  return mia.signal.aborted && mia.signal.reason !== "callada";
}

document.addEventListener("visibilitychange", () => {
  // Con la página oculta no hay conexión: ni batería en el móvil ni trabajo en el PC. Al volver llega lo que falte.
  if (document.hidden) { if (conexion) conexion.abort(); } else reconectar();
});
window.addEventListener("online", reconectar);
window.addEventListener("pageshow", (e) => { if (e.persisted) reconectar(); });

let estadoEnlace = "";
let avisoCorte;
function enlace(que) {
  if (que === estadoEnlace) return;
  estadoEnlace = que;
  document.body.dataset.enlace = que;
  // Un corte de un instante no se anuncia: solo si dura.
  clearTimeout(avisoCorte);
  if (que === "viva") $("corte").hidden = true;
  else avisoCorte = setTimeout(() => {
    $("corte").replaceChildren("Sin conexión con el PC. Reintentando…", h("button", { type: "button", class: "mini", onclick: reconectar }, "Probar ya"));
    $("corte").hidden = false;
  }, 1500);
}

/** La sesión acabó: se dice cómo volver a entrar. */
function fuera() {
  acabada = true;
  if (conexion) conexion.abort();
  localStorage.removeItem("clave");
  $("lista").hidden = false;
  $("charla").hidden = $("pie").hidden = $("abajo").hidden = $("corte").hidden = true;
  document.body.classList.remove("en-charla");
  $("cabecera").replaceChildren(h("h1", null, rotulo("Arusty")));
  $("lista").replaceChildren(h("div", { class: "vacio" }, muñeco("cerrada"), h("p", null, h("strong", null, "La sesión de este móvil ha acabado.")),
    h("p", null, "Para volver a entrar, pulsa «Móvil» en Arusty, en el PC, y escanea el código.")));
}

// ---- Aspecto ----

function vestir(a) {
  if (!a) return;
  const raiz = document.documentElement;
  for (const [k, v] of Object.entries(a.colores || {})) if (/^#[0-9a-f]{6}$/.test(v)) raiz.style.setProperty("--" + k, v);
  raiz.style.colorScheme = a.claro ? "light" : "dark";
  document.body.dataset.skin = /^[a-z]+$/.test(a.skin) ? a.skin : "pixel";
  document.body.classList.toggle("claro", !!a.claro);
  document.body.classList.toggle("pixeles", PIXELES.has(a.skin));
  document.querySelector("meta[name=theme-color]").content = (a.colores || {}).barra || "#1d1b2f";
  guardar("aspecto", a);
  escenario();
}

let ultimoCielo = "";
/** El cielo y el suelo de «Cosmic»: se pintan al cambiar el ancho, la hora o la skin, nunca al desplazar. */
function escenario() {
  if (document.body.dataset.skin !== "cosmic") return;
  const w = document.documentElement.clientWidth, al = Math.max(screen.height, innerHeight), hora = new Date().getHours();
  const clave = [w, al, hora, $("pie").hidden].join();
  if (clave === ultimoCielo) return;
  ultimoCielo = clave;
  pintarCielo($("cielo"), w, al, hora);
  pintarSuelo($("suelo"), w, 60, hora);
}
window.addEventListener("resize", escenario);

// ---- Vista de sesiones ----

function hace(ms) {
  if (!ms) return "";
  const t = Math.max(0, (Date.now() - ms) / 1000);
  return t < 60 ? "ahora" : t < 3600 ? Math.floor(t / 60) + " min" : t < 86400 ? Math.floor(t / 3600) + " h" : Math.floor(t / 86400) + " d";
}

/** El motivo que lleva un estado, en claro: `corriendo` + `Bash` → «Trabajando · Bash». */
function situacion(x) {
  const que = NOMBRES[x.estado] || x.estado || "";
  return x.detalle && x.estado !== "tu-turno" ? que + " · " + x.detalle : que;
}

const GRUPOS = [
  ["Te esperan", (x) => x.abierta && ["permiso", "fallo", "tu-turno"].includes(x.estado)],
  ["Trabajando", (x) => x.estado === "corriendo"],
  ["Abiertas en el PC", (x) => x.abierta],
  ["Recientes", () => true],
];
const URGE = { permiso: 0, fallo: 1, "tu-turno": 2 };

function pintarLista() {
  let quedan = [...E.sesiones.values()].sort((a, b) => (URGE[a.estado] ?? 3) - (URGE[b.estado] ?? 3) || b.desde - a.desde);
  const caja = $("lista"), alto = caja.scrollTop, foco = document.activeElement && document.activeElement.dataset.id;
  const hijos = [];
  for (const [titulo, es] of GRUPOS) {
    const suyas = quedan.filter(es);
    quedan = quedan.filter((x) => !es(x));
    if (titulo === "Recientes") suyas.sort((a, b) => b.desde - a.desde);
    if (suyas.length) hijos.push(h("section", null, h("h2", null, rotulo(titulo), h("span", { class: "cuenta" }, suyas.length)), h("ul", null, suyas.map((x) => h("li", null, ficha(x))))));
  }
  if (!hijos.length) hijos.push(E.lista ? h("div", { class: "vacio" }, muñeco("cerrada"), h("p", null, "No hay sesiones. Abre un chat en Arusty y saldrá aquí.")) : h("div", { class: "vacio" }, muñeco("corriendo"), h("p", null, "Conectando con el PC…")));
  caja.replaceChildren(...hijos);
  caja.scrollTop = alto;
  if (foco) { const b = [...caja.querySelectorAll("[data-id]")].find((x) => x.dataset.id === foco); if (b) b.focus({ preventScroll: true }); }
}

function ficha(x) {
  return h("a", { class: "sesion " + x.estado, href: "#s=" + encodeURIComponent(x.id), "data-id": x.id },
    muñeco(x.estado, x.agente),
    h("span", { class: "cuerpo" },
      h("span", { class: "fila" }, h("strong", null, x.titulo || "Sin título"), h("time", null, hace(x.desde))),
      h("span", { class: "fila" }, h("span", { class: "estado" }, situacion(x)), h("span", { class: "proyecto" }, x.proyecto))));
}

// ---- Vista de conversación ----

const pintados = new Map();   // clave de bloque → {sello, nodo}
const desplegados = new Set();   // herramientas abiertas, por número de mensaje
let pegado = true;   // la conversación está al final: lo nuevo la arrastra
let sinLeer = 0;
let cargando = false;
let envios = guardado("envios", []).map((p) => (p.estado === "enviando" ? { ...p, estado: "fallo", error: "la página se cerró antes de saber si llegó" } : p));

const hora = (ms) => (ms ? new Date(ms).toLocaleTimeString("es-ES", { hour: "2-digit", minute: "2-digit" }) : "");
const sesion = () => (E.charla ? E.sesiones.get(E.charla.id) : null);

function globo(clase, quien, cuando, cara, ...dentro) {
  return h("article", { class: "globo " + clase }, h("header", null, cara, rotulo(quien, "nombre"), cuando && h("time", null, hora(cuando))), h("div", { class: "texto" }, dentro, /claude/.test(clase) ? pico("sube") : /sin-leer/.test(clase) ? null : pico("baja")));
}

function pintarBloque(b) {
  const m = b.ms[0], x = sesion();
  switch (b.tipo) {
    case "usuario": return globo("tu" + (m.a_medias ? " a-medias" : ""), "Tú", m.at, null, textoMio(m.texto));
    case "respuesta": return globo("claude", x && /codex/i.test(x.agente) ? "Codex" : "Claude", m.at, retrato(x && x.agente), pintar(markdown(m.texto)));
    case "nota": return h("article", { class: "globo aparte" }, h("div", { class: "texto" }, m.autor && h("small", null, "De " + m.autor), pintar(markdown(m.texto))));
    case "corte": return h("p", { class: "corte" }, "Interrumpido");
    default: return h("section", { class: "herramientas", "aria-label": "Lo que hizo" }, b.ms.map(pintarHerramienta));
  }
}

/** Lo que escribió el usuario, tal cual; una imagen adjunta es una ruta del PC, que aquí no se puede ver. */
function textoMio(t) {
  return t.split(/(!\[imagen\]\([^)\n]*\))/).map((p) => (/^!\[imagen\]\(/.test(p) ? h("span", { class: "adjunto" }, "imagen") : p));
}

function pintarHerramienta(m) {
  const [dib, color] = herramienta(m.nombre);
  const nombre = m.nombre.replace(/^mcp__.*__/, "");
  const resumen = /^\/.*\//.test(m.resumen) && !m.resumen.includes(" ") ? "…/" + m.resumen.split("/").slice(-2).join("/") : m.resumen;
  const estado = m.error ? icono("mal", null, "marca mal") : m.acabada ? icono("bien", null, "marca bien") : trabaja() ? icono("arena", null, "marca espera") : null;
  const cabeza = [h("span", { class: "casilla-h" }, icono(dib, color)), h("span", { class: "nombre" }, nombre), h("span", { class: "resumen" }, resumen),
    m.mas || m.menos ? h("span", { class: "cambios" }, h("b", { class: "mas" }, "+" + m.mas), " ", h("b", { class: "menos" }, "−" + m.menos)) : null,
    estado, h("span", { class: "oculto" }, m.error ? "falló" : m.acabada ? "acabada" : "en marcha")];
  if (!m.resultado && !m.cambio && m.resumen.length < 30) return h("div", { class: "herramienta" }, h("div", { class: "cabeza" }, cabeza));
  const d = h("details", { class: "herramienta", open: desplegados.has(m.n) }, h("summary", { class: "cabeza" }, cabeza, icono("derecha", null, "flecha-d")));
  // El detalle se crea al abrirlo: una conversación larga tiene cientos.
  const llenar = () => {
    if (d.open) desplegados.add(m.n); else desplegados.delete(m.n);
    if (d.open && d.children.length === 1) {
      d.append(h("div", { class: "detalle" }, h("p", { class: "orden" }, m.resumen), m.cambio && h("pre", { tabindex: "0" }, h("code", null, colorear(m.cambio.trimEnd(), "diff"))), m.resultado && h("pre", { tabindex: "0", class: m.error ? "fallida" : null }, h("code", null, m.resultado))));
    }
  };
  d.addEventListener("toggle", llenar);
  if (d.open) llenar();
  return d;
}

function trabaja() {
  const x = sesion();
  return !!x && x.estado === "corriendo";
}

function pintarCharla(reinicio) {
  const c = E.charla, caja = $("charla"), lista = $("mensajes"), x = sesion();
  if (c.rev === null) return;
  if (reinicio) pintados.clear();
  const antes = envios.length;
  // Uno enviado hace mucho que no ha salido igual en la conversación ya no dice nada.
  envios = sinLlegados(envios, c).filter((p) => p.estado !== "enviado" || Date.now() - p.at < 1800000);
  if (envios.length !== antes) guardar("envios", envios);
  const nodos = [];
  if (c.mas) nodos.push(h("button", { id: "mas", type: "button", class: "mini", onclick: anteriores }, cargando ? "Cargando…" : "Mensajes anteriores"));
  const claves = new Set();
  for (const b of bloquesDe(c, x ? x.estado : "")) {
    claves.add(b.clave);
    let p = pintados.get(b.clave);
    if (!p || p.sello !== b.sello) pintados.set(b.clave, (p = { sello: b.sello, nodo: pintarBloque(b) }));
    nodos.push(p.nodo);
  }
  for (const k of pintados.keys()) if (!claves.has(k)) pintados.delete(k);
  for (const p of envios) if (p.sesion === c.id) nodos.push(pintarEnvio(p));
  if (nodos.length === 0) nodos.push(h("div", { class: "vacio" }, muñeco("tu-turno", x && x.agente), h("p", null, "Aún no hay mensajes.")));
  // Solo se toca lo que cambia de sitio: así no se pierde la selección ni lo desplegado.
  const fijos = new Set(nodos);
  for (const n of [...lista.childNodes]) if (!fijos.has(n)) n.remove();
  nodos.forEach((n, i) => { if (lista.childNodes[i] !== n) lista.insertBefore(n, lista.childNodes[i] || null); });
  if (pegado) caja.scrollTop = caja.scrollHeight;
}

function pintarEnvio(p) {
  const e = globo("tu sin-leer", "Tú", p.at, null, textoMio(p.texto));
  const quitar = () => { envios = envios.filter((q) => q !== p); guardar("envios", envios); pintarCharla(); };
  e.append(p.estado === "fallo"
    ? h("div", { class: "envio fallo", role: "alert" }, h("p", null, "No se envió: " + p.error + "."), !p.rechazado && h("button", { type: "button", class: "mini", onclick: () => mandar(p) }, "Reintentar"),
      h("button", { type: "button", class: "mini", onclick: () => { $("texto").value = p.texto; crecer(); quitar(); } }, "Editar"))
    : h("p", { class: "envio" }, p.estado === "enviando" ? "Enviando…" : "Enviado. Claude aún no lo ha leído."));
  return e;
}

async function anteriores() {
  const c = E.charla, caja = $("charla");
  if (!c || !c.mas || cargando || c.rev === null) return;
  cargando = true;
  try {
    const d = await api("/api/anteriores?sesion=" + encodeURIComponent(c.id) + "&antes=" + c.primero);
    if (E.charla !== c || !recibirAnteriores(E, d)) return;
    // Lo que se está leyendo no se mueve: crece por arriba.
    const resto = caja.scrollHeight - caja.scrollTop;
    cargando = false;
    pintarCharla();
    caja.scrollTop = caja.scrollHeight - resto;
  } catch (e) { /* el botón sigue ahí */ } finally { cargando = false; }
}

$("charla").addEventListener("scroll", () => {
  const caja = $("charla");
  pegado = caja.scrollHeight - caja.scrollTop - caja.clientHeight < 60;
  if (pegado) sinLeer = 0;
  pintarAbajo();
  if (caja.scrollTop < 300) anteriores();
}, { passive: true });

function pintarAbajo() {
  const b = $("abajo");
  b.hidden = pegado || !E.charla;
  b.replaceChildren(icono("abajo"), sinLeer ? h("span", null, sinLeer === 1 ? "1 nuevo" : sinLeer + " nuevos") : h("span", { class: "oculto" }, "Ir al final"));
}
$("abajo").addEventListener("click", () => { pegado = true; sinLeer = 0; $("charla").scrollTop = $("charla").scrollHeight; pintarAbajo(); });

// ---- Pie: qué hace la sesión y el cuadro de escribir ----

function pintarPie() {
  const x = sesion(), abierta = !!x && x.abierta;
  $("actor").replaceChildren(muñeco(x ? x.estado : "cerrada", x && x.agente));
  $("actor").className = x ? x.estado : "";
  const corta = estadoEnlace === "cortada";
  $("que").textContent = !x ? "" : x.estado === "permiso" ? "Pide permiso: contéstalo en el PC" : situacion(x);
  $("situacion").className = (x ? x.estado : "") + (corta ? " cortada" : "");
  $("escribir").hidden = !abierta;
  $("nota").textContent = !x ? "" : !abierta ? "Esta sesión no está abierta en Arusty. Ábrela en el PC para escribirle desde aquí."
    : /codex/i.test(x.agente) ? "" : "Al enviar pasa a modo auto (sin permisos).";
  $("texto").placeholder = x && x.estado === "corriendo" ? "Corrige o añade algo" : "Escribe a Claude";
}

function crecer() {
  const t = $("texto");
  t.style.height = "auto";
  // `scrollHeight` no cuenta el borde, que en las skins de píxeles es ancho.
  t.style.height = Math.min(t.scrollHeight + t.offsetHeight - t.clientHeight, 168) + "px";
  $("enviar").disabled = !t.value.trim();
  if (E.charla) guardar("borrador " + E.charla.id, t.value || null);
  if (pegado) $("charla").scrollTop = $("charla").scrollHeight;
}
$("texto").addEventListener("input", crecer);
$("texto").addEventListener("focus", () => { document.body.classList.add("escribiendo"); setTimeout(() => { if (pegado) $("charla").scrollTop = $("charla").scrollHeight; }, 250); });
$("texto").addEventListener("blur", () => document.body.classList.remove("escribiendo"));
$("texto").addEventListener("keydown", (e) => { if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) $("escribir").requestSubmit(); });

$("escribir").addEventListener("submit", (e) => {
  e.preventDefault();
  const t = $("texto").value;
  if (!t.trim() || !E.charla || E.charla.rev === null) return;
  const p = { envio: [...crypto.getRandomValues(new Uint8Array(12))].map((b) => b.toString(16).padStart(2, "0")).join(""), sesion: E.charla.id, texto: t, at: Date.now(), tras: Math.max(-1, ...E.charla.mensajes.keys()) };
  envios.push(p);
  $("texto").value = "";
  pegado = true;
  crecer();
  $("texto").focus();
  mandar(p);
});

/** Manda un mensaje. Un reintento lleva el mismo `envio`: si el primero llegó, el puente no lo envía otra vez. */
async function mandar(p) {
  Object.assign(p, { estado: "enviando", error: "", rechazado: false });
  const pintarlo = () => { guardar("envios", envios.slice(-20)); if (E.charla && E.charla.id === p.sesion) pintarCharla(); };
  pintarlo();
  try {
    if (/^\s*[/!]/.test(p.texto)) throw new Fallo("desde el móvil no se mandan órdenes, los textos que empiezan por / o por !", 400);
    await api("/api/enviar", { sesion: p.sesion, texto: p.texto, envio: p.envio });
    p.estado = "enviado";
  } catch (e) { Object.assign(p, { estado: "fallo", error: e.message.replace(/\.$/, ""), rechazado: e.codigo === 400 }); }
  pintarlo();
}

// ---- Cabecera, menú y navegación ----

function pintarCabecera() {
  const x = sesion();
  const menu = h("button", { type: "button", class: "redondo", "aria-label": "Menú", onclick: abrirMenu }, icono("menu"));
  if (!E.charla) $("cabecera").replaceChildren(muñeco("corriendo"), h("h1", null, rotulo("Arusty")), h("span", { class: "luz", role: "img", "aria-label": "Conexión con el PC" }), menu);
  else $("cabecera").replaceChildren(h("a", { class: "redondo", href: "#", "aria-label": "Volver a las sesiones" }, icono("izquierda")),
    h("div", { class: "titulo" }, h("h1", null, x ? x.titulo || "Sin título" : "Sesión"), h("p", null, x ? [x.proyecto, x.cuenta].filter(Boolean).join(" · ") : "")),
    h("span", { class: "luz", role: "img", "aria-label": "Conexión con el PC" }), menu);
}

function abrirHoja(...dentro) {
  $("hoja").replaceChildren(h("div", null, dentro));
  $("hoja").showModal();
}
$("hoja").addEventListener("click", (e) => { if (e.target === $("hoja")) $("hoja").close(); });

function abrirMenu() {
  const cerrar = () => $("hoja").close();
  abrirHoja(h("h2", null, rotulo("Arusty")),
    h("p", null, "El aspecto es el de Arusty en el PC: cámbialo allí en «Apariencia» y aquí cambia solo."),
    h("button", { type: "button", onclick: () => { cerrar(); reconectar(); } }, "Volver a conectar"),
    h("button", { type: "button", class: "peligro", onclick: confirmarSalir }, "Cerrar la sesión de este móvil"),
    h("button", { type: "button", class: "llano", onclick: cerrar }, "Volver"));
}

function confirmarSalir() {
  $("hoja").close();
  const error = h("p", { class: "error", role: "alert" });
  abrirHoja(h("h2", null, rotulo("¿Cerrar sesión?")), h("p", null, "Este móvil dejará de ver tus sesiones. Para volver a entrar hace falta el código nuevo que enseña Arusty en el PC."), error,
    h("button", { type: "button", class: "peligro", onclick: async () => {
      try {
        await api("/api/salir", {});
        $("hoja").close();
        for (const k of Object.keys(localStorage)) if (k !== "aspecto") localStorage.removeItem(k);
        fuera();
      } catch (e) { error.textContent = "No se cerró: " + e.message + "."; }
    } }, "Cerrar la sesión"),
    h("button", { type: "button", class: "llano", onclick: () => $("hoja").close() }, "Volver"));
}

function navegar() {
  if (acabada) return;
  const m = /^#s=(.+)$/.exec(location.hash);
  let id = null;
  try { id = m && decodeURIComponent(m[1]); } catch (e) { /* un enlace roto: la lista */ }
  abrirCharla(E, id);
  pintados.clear();
  desplegados.clear();
  pegado = true;
  sinLeer = 0;
  $("lista").hidden = !!id;
  $("charla").hidden = $("pie").hidden = !id;
  $("mensajes").replaceChildren(h("div", { class: "vacio" }, muñeco("corriendo"), h("p", null, "Leyendo la conversación…")));
  document.body.classList.toggle("en-charla", !!id);
  pintarCabecera();
  pintarAbajo();
  if (id) {
    $("texto").value = guardado("borrador " + id, "") || "";
    crecer();
    pintarPie();
  } else pintarLista();
  escenario();
  reconectar();
}

function sinSesion() {
  $("mensajes").replaceChildren(h("div", { class: "vacio" }, muñeco("cerrada"), h("p", null, "Esta sesión ya no está en Arusty."), h("a", { href: "#", class: "mini" }, "Ver las sesiones")));
}

/** Pinta lo que cambió en un aviso. */
function mostrar(c) {
  if (c.aspecto) vestir(E.aspecto);
  if (!E.charla) { if (c.lista) pintarLista(); return; }
  if (c.lista) { pintarCabecera(); pintarPie(); }
  if (c.charla && !c.reinicio && !pegado) { sinLeer++; pintarAbajo(); }
  if (c.charla || (c.lista && E.charla.rev !== null)) pintarCharla(c.reinicio);
}

window.addEventListener("hashchange", navegar);
$("enviar").append(icono("enviar"), rotulo("Enviar"));
vestir(guardado("aspecto", null));
// Los «hace 3 min» de la lista, al día.
setInterval(() => { if (!document.hidden && !E.charla && !acabada) pintarLista(); }, 60000);
if (window.visualViewport) {
  // En iOS el teclado tapa la página en vez de encogerla: el alto útil es el del `visualViewport`.
  const medir = () => { document.documentElement.style.setProperty("--alto", visualViewport.height + "px"); window.scrollTo(0, 0); if (pegado && E.charla) $("charla").scrollTop = $("charla").scrollHeight; };
  visualViewport.addEventListener("resize", medir);
  medir();
}
navegar();
vivir();
