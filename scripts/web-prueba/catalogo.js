import { leer, guardar, alaCesta, nombreDelViento } from './comun.js';

const control = document.querySelector('#viento');
const lectura = document.querySelector('.viento output');
const resumen = document.querySelector('#resumen-viento');
const cielo = document.querySelector('.cielo');
const fichas = [...document.querySelectorAll('.ficha')];
const quieto = matchMedia('(prefers-reduced-motion: reduce)');

const ARENA = 498;
const vuelos = [...document.querySelectorAll('.escena [data-cometa]')].map((grupo, i) => {
  const ficha = document.querySelector(`#${grupo.dataset.cometa}`);
  return {
    grupo, i, hilo: grupo.querySelector('.hilo'), cometa: grupo.querySelector('use'),
    x: +grupo.dataset.x, alto: +grupo.dataset.alto, min: +ficha.dataset.min, max: +ficha.dataset.max,
    altura: null, // 0 en la arena, 1 en su sitio del cielo
  };
});

const vuela = (c, nudos) => nudos >= c.min && nudos <= c.max;

function pintar(ms) {
  const nudos = +control.value;
  let moviendo = false;
  for (const v of vuelos) {
    const meta = vuela(v, nudos) ? 1 : 0;
    if (v.altura === null || quieto.matches) v.altura = meta;
    v.altura += (meta - v.altura) * 0.05;
    if (Math.abs(meta - v.altura) < 0.002) v.altura = meta;
    const aire = quieto.matches ? 0 : v.altura;
    moviendo ||= aire > 0;
    const vaiven = Math.sin(ms / (1500 - nudos * 25) + v.i * 1.9) * aire;
    const x = v.x + nudos * 2.2 * v.altura + vaiven * 9;
    const y = ARENA - 26 + (v.alto - ARENA + 26) * v.altura + Math.cos(ms / 1100 + v.i) * 7 * aire;
    const giro = (1 - v.altura) * (v.i % 2 ? 152 : -146) + vaiven * 5;
    v.cometa.setAttribute('transform', `translate(${x} ${y}) rotate(${giro}) scale(${0.62 + 0.38 * v.altura})`);
    const pie = v.x - 60;
    v.hilo.setAttribute('d', `M${pie} ${ARENA} Q${pie + (x - pie) * 0.72} ${ARENA + (y - ARENA) * 0.35} ${x} ${y}`);
  }
  return moviendo;
}

// En calma, o con el cielo fuera de la vista, no se pide ni un fotograma.
let pendiente = 0;
let aLaVista = true;
function fotograma(ms) {
  pendiente = 0;
  if (pintar(ms) && aLaVista) despertar();
}
function despertar() { pendiente ||= requestAnimationFrame(fotograma); }

function cambiarViento() {
  const nudos = +control.value;
  lectura.textContent = `${nudos} nudos`;
  const buenas = fichas.filter(f => vuela({ min: +f.dataset.min, max: +f.dataset.max }, nudos));
  for (const f of fichas) f.classList.toggle('ficha--en-tierra', !buenas.includes(f));
  resumen.textContent = buenas.length
    ? `${nombreDelViento(nudos)}: hoy vuelan ${buenas.length} de ${fichas.length}.`
    : nudos < 4 ? 'Calma: hoy no vuela ninguna. Buen día para coser.' : 'Demasiado viento: hoy se quedan todas en tierra.';
  guardar('viento', nudos);
  dispatchEvent(new CustomEvent('viento', { detail: nudos }));
  despertar();
}

control.value = leer('viento', 14);
control.addEventListener('input', cambiarViento);
new IntersectionObserver(([e]) => { aLaVista = e.isIntersecting; if (aLaVista) despertar(); }).observe(cielo);
cambiarViento();

document.querySelector('#hilos').addEventListener('change', e => {
  for (const f of fichas) f.hidden = e.target.value !== 'todas' && f.dataset.hilos !== e.target.value;
});

document.querySelector('.catalogo').addEventListener('click', e => {
  const boton = e.target.closest('button');
  if (!boton) return;
  const ficha = boton.closest('.ficha');
  alaCesta(ficha.querySelector('h3').textContent.trim(), +ficha.dataset.precio);
  boton.textContent = 'Añadida';
  setTimeout(() => { boton.textContent = 'Añadir'; }, 1200);
});
