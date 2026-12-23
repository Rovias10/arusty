import './comun.js';

const filas = [...document.querySelectorAll('.tabla tbody tr')];

document.querySelector('#estado').addEventListener('change', e => {
  for (const f of filas) f.hidden = e.target.value !== '' && f.dataset.estado !== e.target.value;
  document.querySelector('.vacio').hidden = filas.some(f => !f.hidden);
});

document.querySelector('.tabla').addEventListener('click', e => {
  const fila = e.target.closest('.ver')?.closest('tr');
  if (!fila) return;
  const [numero, cliente, cometa, estado, importe] = [...fila.cells].map(c => c.textContent.trim());
  const dialogo = document.querySelector('#pedido');
  dialogo.querySelector('h2').textContent = `Pedido ${numero}`;
  dialogo.querySelector('ul').replaceChildren(...Object.entries({ Cliente: cliente, Cometa: cometa, Estado: estado, Importe: importe })
    .map(([clave, valor]) => {
      const li = document.createElement('li');
      const dato = document.createElement('strong');
      dato.textContent = valor;
      li.append(clave, dato);
      return li;
    }));
  dialogo.showModal();
});

// Falla a propósito: la zona «Ceuta» no está en las tarifas.
const TARIFAS = { peninsula: { kilo: 4 }, baleares: { kilo: 7 } };
document.querySelector('#portes').addEventListener('click', () => {
  console.warn('Portes: falta la tarifa de la zona «Ceuta»');
  document.querySelector('#portes').textContent = `Portes: ${TARIFAS.ceuta.kilo * 3} €`;
});

const NOTAS = [
  'Begoña cambia el bordado: «Vuela, Ñico».', 'Llega la tela rosa de la Medusa.', 'Se parte una varilla de fibra. Quedan 14.',
  'Probada la Vencejo de Íñigo: tira a la izquierda.', 'Ajustada la brida dos centímetros. Ya vuela recta.', 'Recogen dos Brisa en el taller.',
  'El colegio La Cañada pide las 12 Ñandú para el día 14.', 'Sin luz veinte minutos. Se cose a mano.', 'Sale el envío de la Cigüeña a Logroño.',
  'Una niña trae su cometa rota. Arreglada en el momento.',
];
document.querySelector('.diario ol').append(...Array.from({ length: 80 }, (_, i) => {
  const li = document.createElement('li');
  const hora = document.createElement('time');
  const minutos = 19 * 60 + 40 - i * 7;
  hora.textContent = `${Math.floor(minutos / 60)}:${String(minutos % 60).padStart(2, '0')}`;
  li.append(hora, NOTAS[(i * 7) % NOTAS.length]);
  return li;
}));
