import './comun.js';

const formulario = document.querySelector('#encargo');
const muestra = document.querySelector('.muestra');
const TERCERA = '#ffffff';

const pedida = new URLSearchParams(location.search).get('forma');
if ([...formulario.forma.options].some(o => o.value === pedida)) formulario.forma.value = pedida;

function pintar() {
  const d = Object.fromEntries(new FormData(formulario));
  const dibujo = muestra.querySelector('svg');
  dibujo.style.setProperty('--tela', d.tela);
  dibujo.style.setProperty('--tela-2', d.tela2);
  dibujo.style.setProperty('--tela-3', [d.tela, d.tela2].includes(TERCERA) ? '#10284a' : TERCERA);
  dibujo.querySelector('use').setAttribute('href', `cometas.svg#${d.forma}`);
  const forma = formulario.forma.selectedOptions[0].textContent;
  muestra.querySelector('.muestra__nombre').textContent = d.bordado || 'Aquí irá tu nombre';
  muestra.querySelector('.muestra__datos').textContent = `${forma}, ${d.talla} de punta a punta`;
}

formulario.addEventListener('input', pintar);
formulario.addEventListener('submit', e => {
  e.preventDefault();
  const aviso = document.querySelector('#recibido');
  const nombre = formulario.elements.nombre.value.trim();
  aviso.querySelector('p').textContent = `Gracias, ${nombre}. Te escribiremos a ${formulario.correo.value} antes de cortar la tela.`;
  aviso.showModal();
});
pintar();
