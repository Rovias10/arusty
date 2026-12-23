// Lo que comparten las tres pantallas: el viento elegido, la cesta y los diálogos.
export const leer = (clave, defecto) => JSON.parse(sessionStorage.getItem(clave) ?? 'null') ?? defecto;
export const guardar = (clave, valor) => sessionStorage.setItem(clave, JSON.stringify(valor));
export const euros = n => n.toLocaleString('es-ES', { style: 'currency', currency: 'EUR', maximumFractionDigits: 0 });

export const nombreDelViento = nudos =>
  nudos < 1 ? 'Calma' : nudos < 7 ? 'Brisa' : nudos < 17 ? 'Levante suave' : nudos < 28 ? 'Levante' : 'Levantera';

// El viento de la cabecera, con su propio Shadow DOM.
customElements.define('medidor-viento', class extends HTMLElement {
  connectedCallback() {
    this.attachShadow({ mode: 'open' }).innerHTML = `
      <style>
        .medidor { display: flex; align-items: center; gap: .5rem; font-weight: 600; white-space: nowrap; }
        svg { width: 22px; height: 22px; transition: transform .4s; }
      </style>
      <span class="medidor">
        <svg viewBox="0 0 24 24" aria-hidden="true"><path fill="#ffd23f" d="M2 12 22 4l-6 8 6 8z"/></svg>
        <span class="lectura"></span>
      </span>`;
    this.pintar(leer('viento', 14));
    addEventListener('viento', e => this.pintar(e.detail));
  }
  pintar(nudos) {
    this.shadowRoot.querySelector('.lectura').textContent = `${nombreDelViento(nudos)}, ${nudos} nudos`;
    this.shadowRoot.querySelector('svg').style.transform = `rotate(${nudos ? -nudos : -90}deg)`;
  }
});

const dialogo = document.querySelector('#cesta');
const boton = document.querySelector('.abrir-cesta');

function pintarCesta() {
  const cesta = leer('cesta', []);
  boton.textContent = cesta.length ? `Cesta (${cesta.length})` : 'Cesta';
  const lista = dialogo.querySelector('ul');
  lista.replaceChildren(...cesta.map(({ nombre, precio }) => {
    const fila = document.createElement('li');
    const cifra = document.createElement('strong');
    cifra.textContent = euros(precio);
    fila.append(nombre, cifra);
    return fila;
  }));
  dialogo.querySelector('p').textContent = cesta.length
    ? `Total: ${euros(cesta.reduce((suma, c) => suma + c.precio, 0))}. El envío a la península es gratis.`
    : 'Todavía no hay ninguna cometa. Elige una en el catálogo.';
  dialogo.querySelector('.vaciar').hidden = !cesta.length;
}

export function alaCesta(nombre, precio) {
  guardar('cesta', [...leer('cesta', []), { nombre, precio }]);
  pintarCesta();
}

boton.addEventListener('click', () => dialogo.showModal());
dialogo.querySelector('.vaciar').addEventListener('click', () => { guardar('cesta', []); pintarCesta(); });
for (const d of document.querySelectorAll('dialog'))
  d.addEventListener('click', e => { if (e.target === d || e.target.closest('.cerrar')) d.close(); });
pintarCesta();
