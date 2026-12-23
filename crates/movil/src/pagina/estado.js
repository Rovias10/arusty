// Lo que la página sabe, sin DOM: qué llega por los avisos y cómo se junta con lo que ya había. Cada mensaje tiene un número
// (`n`) que no cambia: el mismo dos veces ocupa el mismo sitio.

function estadoNuevo() {
  return { lista: 0, sesiones: new Map(), aspecto: null, charla: null, sello: 0 };
}

/** Abre la conversación `id`: su `rev` es `null` hasta que llega la primera página. */
function abrirCharla(e, id) {
  e.charla = id === null ? null : { id, rev: null, mensajes: new Map(), primero: 0, mas: false };
}

function ponerMensajes(e, lista) {
  for (const m of lista) e.charla.mensajes.set(m.n, Object.assign({}, m, { sello: ++e.sello }));
}

/** Aplica un aviso. Devuelve qué cambió: `{lista, aspecto, charla, reinicio}`. */
function recibir(e, d) {
  const cambia = { lista: false, aspecto: false, charla: false, reinicio: false };
  if (Number.isFinite(d.lista)) e.lista = d.lista;
  if (d.sesiones) {
    if (d.completa) e.sesiones = new Map();
    for (const s of d.sesiones) e.sesiones.set(s.id, s);
    cambia.lista = true;
  }
  if (d.aspecto) { e.aspecto = d.aspecto; cambia.aspecto = true; }
  const c = d.conversacion;
  // Un aviso de la conversación que se acaba de dejar no toca a la de ahora.
  if (c && e.charla && c.sesion === e.charla.id) {
    if (c.reinicio) {
      Object.assign(e.charla, { mensajes: new Map(), mas: !!c.mas, primero: c.mensajes.length ? c.mensajes[0].n : 0 });
      cambia.reinicio = true;
    }
    // Uno anterior a lo cargado (el resultado tardío de una herramienta vieja) llegará con su página.
    ponerMensajes(e, c.mensajes.filter((m) => m.n >= e.charla.primero));
    e.charla.rev = c.rev;
    cambia.charla = true;
  }
  return cambia;
}

/** Junta una página de mensajes anteriores. */
function recibirAnteriores(e, d) {
  if (!e.charla || d.sesion !== e.charla.id) return false;
  ponerMensajes(e, d.mensajes.filter((m) => m.n < e.charla.primero));
  if (d.mensajes.length) e.charla.primero = d.mensajes[0].n;
  e.charla.mas = !!d.mas;
  return true;
}

/** La consulta de `/api/vivo` con lo que ya se tiene: Arusty manda solo lo que falta. */
function consulta(e) {
  const q = new URLSearchParams({ lista: String(e.lista) });
  if (e.charla) {
    q.set("sesion", e.charla.id);
    if (e.charla.rev !== null) q.set("rev", String(e.charla.rev));
  }
  return q.toString();
}

/** Los mensajes en bloques para pintar: las herramientas seguidas van juntas, y con el turno acabado su último comentario es
 * la respuesta. `clave` identifica el bloque y `sello` cambia cuando hay que volver a pintarlo. */
function bloquesDe(charla, estado) {
  const ms = [...charla.mensajes.values()].sort((a, b) => a.n - b.n);
  let final = -1;
  if (estado !== "corriendo" && estado !== "permiso") {
    for (let i = ms.length - 1; i >= 0; i--) {
      const m = ms[i];
      if (m.tipo === "corte" || m.tipo === "respuesta" || (m.tipo === "usuario" && !m.a_medias)) break;
      if (m.tipo === "nota" && !m.autor) { final = m.n; break; }
    }
  }
  const out = [];
  for (const m of ms) {
    const tipo = m.n === final ? "respuesta" : m.tipo;
    const antes = out[out.length - 1];
    if (tipo === "herramienta" && antes && antes.tipo === tipo) { antes.ms.push(m); antes.sello += "." + m.sello; continue; }
    out.push({ clave: tipo + m.n, tipo, ms: [m], sello: String(m.sello) });
  }
  return out;
}

/** Espera antes de volver a conectar: 1 s, 2 s, 4 s… hasta 30 s, con un poco de azar para no ir todos a la vez. */
function esperaDe(intento, azar) {
  return Math.min(30000, 1000 * 2 ** Math.min(intento, 5)) * (0.75 + azar / 2);
}

/** Parte lo recibido en avisos enteros: `{avisos: [{tipo, datos}], resto}`. Un latido no da aviso. */
function partirAvisos(texto) {
  const partes = texto.split("\n\n"), resto = partes.pop(), avisos = [];
  for (const p of partes) {
    let tipo = "", datos = "";
    for (const l of p.split("\n")) {
      if (l.startsWith("event: ")) tipo = l.slice(7);
      if (l.startsWith("data: ")) datos += l.slice(6);
    }
    if (datos) avisos.push({ tipo, datos: JSON.parse(datos) });
  }
  return { avisos, resto };
}

/** Quita de los envíos los que ya salen en la conversación como mensajes del usuario: el primero con su texto después del
 * mensaje `tras`, el último que había al enviarlo. Uno que se quedó sin respuesta (`fallo` sin `rechazado`) también pudo
 * llegar, pero antes cuentan los confirmados. */
function sinLlegados(envios, charla) {
  const vistos = [...charla.mensajes.values()].filter((m) => m.tipo === "usuario"), llegados = new Set();
  for (const p of [...envios].sort((a, b) => (a.estado === "fallo") - (b.estado === "fallo"))) {
    if (p.sesion !== charla.id || p.rechazado) continue;
    const i = vistos.findIndex((m) => m.n > p.tras && m.texto.trim().slice(0, 200) === p.texto.trim().slice(0, 200));
    if (i < 0) continue;
    vistos.splice(i, 1);
    llegados.add(p);
  }
  return envios.filter((p) => !llegados.has(p));
}
