//! Los cambios de un turno agrupados por intención en el modo Cambios del visor. Se le pide a Claude con una pregunta
//! al margen (`side_question`, `question`) que no entra en la conversación; `parse` lee su respuesta y `arrange` la
//! cruza con los ficheros del turno: un fichero que Claude no nombró sale en «Sin agrupar», al final. Sin egui.

use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;

/// Un grupo tal como lo contó Claude.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub title: String,
    pub note: String,
    /// Hay que mirarlo con calma.
    pub look: bool,
    files: Vec<String>,
}

/// Un grupo listo para pintar: `files` son índices en los ficheros del turno.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub title: String,
    pub note: String,
    pub look: bool,
    pub files: Vec<usize>,
}

/// Título del grupo con los ficheros que Claude no nombró.
pub const LOOSE: &str = "Sin agrupar";

/// Los grupos de la sesión del modo Cambios, por número de turno.
#[derive(Default)]
pub struct Groups {
    by_turn: HashMap<usize, Vec<Group>>,
    /// Turno cuya respuesta se espera.
    pub waiting: Option<usize>,
    pub error: Option<String>,
    /// Lo que cuesta preguntar, en $ (`savings::read_cost` con el contexto de la sesión); `None`: no se sabe.
    pub cost: Option<f64>,
    /// `arrange` del turno a la vista, para no repetirlo en cada frame: turno, número de ficheros y grupos.
    view: Option<(usize, usize, Vec<View>)>,
    /// Capturas (`ARUSTY_VISOR_AGRUPAR=1`): pide los grupos en cuanto llegan los cambios.
    pub demo: bool,
}

impl Groups {
    /// Guarda la respuesta de Claude (`Ask::Groups`) para el turno que se preguntó.
    pub fn answered(&mut self, result: Result<Value, String>) {
        let Some(turn) = self.waiting.take() else { return };
        match result.map(|v| parse(v["response"].as_str().unwrap_or_default())) {
            Ok(Some(groups)) => {
                self.by_turn.insert(turn, groups);
                self.refresh();
            }
            Ok(None) => self.error = Some("Claude no contestó con los grupos. Prueba otra vez.".into()),
            Err(e) if e.contains("busy") => self.error = Some("Claude está contestando una pregunta al margen. Prueba otra vez cuando acabe.".into()),
            Err(e) => self.error = Some(format!("No se pudo agrupar: {e}")),
        }
    }

    /// Los ficheros de los turnos pudieron cambiar: `view` se vuelve a calcular.
    pub fn refresh(&mut self) {
        self.view = None;
    }

    pub fn has(&self, turn: usize) -> bool {
        self.by_turn.contains_key(&turn)
    }

    /// Los grupos del turno, si se han pedido. `files`: sus ficheros como se enseñan (`review::shown_path`).
    pub fn view(&mut self, turn: usize, count: usize, files: impl FnOnce() -> Vec<String>) -> Option<Vec<View>> {
        let groups = self.by_turn.get(&turn)?;
        if self.view.as_ref().is_none_or(|(t, n, _)| (*t, *n) != (turn, count)) {
            self.view = Some((turn, count, arrange(groups, &files())));
        }
        self.view.as_ref().map(|(.., v)| v.clone())
    }
}

/// Lo que se le pregunta a Claude: `files` son la ruta y las líneas añadidas y quitadas, si se saben.
pub fn question(prompt: &str, files: &[(String, Option<(usize, usize)>)]) -> String {
    let list: String = files.iter().map(|(p, n)| n.map_or_else(|| format!("- {p} (sin diff)\n"), |(a, d)| format!("- {p} +{a} −{d}\n"))).collect();
    format!(
        "Voy a revisar los cambios que hiciste en el turno que empieza por «{prompt}». Agrupa estos ficheros por intención: \
         los que cambian por el mismo motivo van juntos.\n\n{list}\n\
         Contesta solo con JSON, sin texto antes ni después, con esta forma:\n\
         {{\"grupos\": [{{\"titulo\": \"…\", \"nota\": \"…\", \"mirar\": true, \"ficheros\": [\"…\"]}}]}}\n\
         - titulo: qué hace el cambio, en 6 palabras como máximo.\n\
         - nota: una frase corta con lo que hay que saber para revisarlo.\n\
         - mirar: true si cambia el comportamiento o puede romper algo; false si es mecánico (renombrar, mover, formato).\n\
         - ficheros: las rutas, copiadas tal cual de la lista. Cada fichero va en un solo grupo.\n\
         Ordena los grupos de más a menos importante para la revisión, con los mecánicos al final."
    )
}

/// Los grupos de la respuesta de Claude, que puede venir con texto alrededor o dentro de una valla de código. Un campo
/// que falte queda vacío. `None` si no hay ninguno.
pub fn parse(text: &str) -> Option<Vec<Group>> {
    text.char_indices().filter(|(_, c)| matches!(c, '{' | '[')).find_map(|(i, _)| {
        let v = serde_json::Deserializer::from_str(&text[i..]).into_iter::<Value>().next()?.ok()?;
        let list = v["grupos"].as_array().or(v.as_array())?;
        let str_of = |g: &Value, k: &str| g[k].as_str().unwrap_or_default().trim().to_string();
        let groups: Vec<Group> = list
            .iter()
            .map(|g| Group {
                title: str_of(g, "titulo"),
                note: str_of(g, "nota"),
                look: g["mirar"].as_bool().unwrap_or(false),
                files: g["ficheros"].as_array().into_iter().flatten().filter_map(|f| f.as_str()).map(|f| f.trim().trim_start_matches("./").to_string()).collect(),
            })
            .filter(|g| !g.files.is_empty())
            .collect();
        (!groups.is_empty()).then_some(groups)
    })
}

/// Cruza los grupos con los ficheros del turno: primero los que hay que mirar con calma, luego los demás en el orden
/// de Claude y al final `LOOSE` con lo que nadie nombró. Un fichero sale una sola vez, en su primer grupo.
fn arrange(groups: &[Group], files: &[String]) -> Vec<View> {
    let mut left: Vec<bool> = vec![true; files.len()];
    let mut order: Vec<&Group> = groups.iter().collect();
    order.sort_by_key(|g| !g.look);
    let mut out: Vec<View> = vec![];
    for g in order {
        let mut mine = vec![];
        for name in g.files.iter().filter(|n| !n.is_empty()) {
            // La ruta exacta o, si se preguntó o se contestó con más o menos carpetas delante, la única que acaba igual.
            let ends: Vec<usize> = files.iter().enumerate().filter(|(_, f)| Path::new(f).ends_with(name) || Path::new(name).ends_with(f)).map(|(i, _)| i).collect();
            let i = files.iter().position(|f| f == name).or(if let [one] = ends[..] { Some(one) } else { None });
            if let Some(i) = i.filter(|&i| left[i]) {
                left[i] = false;
                mine.push(i);
            }
        }
        if !mine.is_empty() {
            let title = if g.title.is_empty() { files[mine[0]].clone() } else { g.title.clone() };
            out.push(View { title, note: g.note.clone(), look: g.look, files: mine });
        }
    }
    let loose: Vec<usize> = (0..files.len()).filter(|&i| left[i]).collect();
    if !loose.is_empty() {
        out.push(View { title: LOOSE.into(), note: "Claude no dijo de qué son".into(), look: false, files: loose });
    }
    out
}

/// Grupo siguiente (`by` = 1) o anterior (−1) al que tiene el fichero `file`, dando la vuelta. Devuelve su primer fichero.
pub fn step(views: &[View], file: usize, by: isize) -> Option<usize> {
    let at = views.iter().position(|v| v.files.contains(&file)).unwrap_or(0) as isize;
    views.get((at + by).rem_euclid(views.len().max(1) as isize) as usize)?.files.first().copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const JSON: &str = r#"{"grupos": [
        {"titulo": "Renombrar", "nota": "Mecánico", "mirar": false, "ficheros": ["src/c.rs"]},
        {"titulo": "Avisar una vez", "nota": "Cambia cuándo avisa", "mirar": true, "ficheros": ["./src/a.rs", "b.rs", "no/existe.rs"]},
        {"titulo": "Vacío", "ficheros": []}]}"#;

    fn files(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn lee_la_respuesta_con_valla_y_con_texto() {
        let plain = parse(JSON).unwrap();
        assert_eq!(plain.len(), 2, "un grupo sin ficheros no cuenta");
        assert_eq!(parse(&format!("Aquí van {{los grupos}} [2]:\n```json\n{JSON}\n```\nListo.")).unwrap(), plain);
        let list = &JSON[JSON.find('[').unwrap()..=JSON.rfind(']').unwrap()];
        assert_eq!(parse(list).unwrap(), plain, "una lista sin «grupos» también vale");
        for bad in ["", "No puedo", "{\"grupos\": []}", "{\"grupos\": [{\"titulo\": \"a\"", "[1, 2]"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn primero_lo_que_hay_que_mirar_y_nunca_se_pierde_un_fichero() {
        let f = files(&["src/c.rs", "src/a.rs", "src/b.rs", "x/z.rs", "y/z.rs"]);
        let mut groups = parse(JSON).unwrap();
        // Repetido en otro grupo, y una ruta corta que vale para dos ficheros.
        groups[0].files.extend(["src/a.rs".into(), "z.rs".into(), "/repo/src/b.rs".into()]);
        let v = arrange(&groups, &f);
        assert_eq!(v.iter().map(|v| (v.title.as_str(), v.look, &v.files[..])).collect::<Vec<_>>(), [
            ("Avisar una vez", true, &[1, 2][..]),
            ("Renombrar", false, &[0]),
            (LOOSE, false, &[3, 4]),
        ]);
        let mut all: Vec<usize> = v.into_iter().flat_map(|v| v.files).collect();
        all.sort();
        assert_eq!(all, [0, 1, 2, 3, 4]);
    }

    #[test]
    fn la_pregunta_no_inventa_cifras() {
        let q = question("arregla", &[("a.rs".into(), Some((3, 1))), ("b.rs".into(), None)]);
        assert!(q.contains("\n- a.rs +3 −1\n- b.rs (sin diff)\n"), "{q}");
    }

    #[test]
    fn j_y_k_dan_la_vuelta() {
        let v = arrange(&parse(JSON).unwrap(), &files(&["src/c.rs", "src/a.rs", "src/b.rs", "z.rs"]));
        assert_eq!([step(&v, 1, 1), step(&v, 2, 1), step(&v, 3, 1), step(&v, 1, -1)], [Some(0), Some(0), Some(1), Some(3)]);
        assert_eq!(step(&[], 0, 1), None);
    }

    #[test]
    fn la_respuesta_va_al_turno_que_se_pregunto() {
        let mut g = Groups { waiting: Some(3), ..Default::default() };
        g.answered(Ok(json!({"response": JSON, "synthetic": false})));
        assert!(g.has(3) && g.waiting.is_none() && g.error.is_none());
        assert_eq!(g.view(3, 1, || files(&["src/c.rs"])).unwrap().len(), 1);
        assert_eq!(g.view(3, 2, || files(&["src/c.rs", "nuevo.rs"])).unwrap()[1].title, LOOSE, "un fichero que llega después");
        g.waiting = Some(4);
        g.answered(Ok(json!({"response": null})));
        assert!(!g.has(4) && g.error.is_some());
    }
}
