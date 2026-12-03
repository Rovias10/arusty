b=$(printf '─%.0s' $(seq 1 110)); n=0
while :; do
  n=$((n+1))
  printf '╭%s╮ %d\n' "$b" "$n"
  printf '│ ⏺ %d Actualizó la configuración de la sesión: añadió más índices y corrigió la paginación │\n' "$n"
  printf '│   ⎿  %d Leyó 3 ficheros, ejecutó 2 órdenes; aún quedan pruebas por revisar en «búsqueda» │\n' "$n"
  printf '╰%s╯ %d\n' "$b" "$n"
done
