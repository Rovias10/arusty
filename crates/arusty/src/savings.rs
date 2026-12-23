//! Ahorro de tokens: lo que cuesta, a precio de lista de la API, leer, reescribir y compactar un contexto.
//! Módulo puro, sin egui. Las cifras son estimaciones: quien las enseñe las rotula con «≈» (`approx`).
//!
//! Contrato de la fase 0 (firmas fijas para la fase 1):
//! - `price(model) -> Option<&'static Price>`: el precio de `pricing.toml`, o el de por defecto si el fichero no
//!   tiene el modelo. `None`: modelo desconocido; no se enseña coste.
//! - `read_cost(context, price) -> f64`: una petición que lee `context` tokens de caché.
//! - `rewrite_cost(context, ttl, price) -> f64`: reanudar con la caché caducada; reescribe `context` con ese TTL.
//! - `compact_estimate(context, price) -> Compact`: `/compact` con la caché caliente (`warm`) y caducada (`cold`).
//! - `turn_cost(totals, ttl, price) -> f64`: un turno (o un subagente) con sus tokens sumados; la escritura va al
//!   precio de `ttl` (1 h en el agente principal, 5 min en subagentes). Solo usa `input`, `cache_read`,
//!   `cache_write` y `output` de `stats::Totals`.
//! - `approx(usd) -> String`: «≈2,15 $», o «menos de 0,01 $».
//!
//! Los `ttl` son los de `sessions::CacheInfo::ttl`: 1 h o más usa la escritura de 1 h; menos, la de 5 min.

use stats::{Price, Pricing, Totals};
use std::sync::OnceLock;
use std::time::Duration;

/// Tokens que escribe el resumen de `/compact`.
const SUMMARY_TOKENS: u64 = 4_000;
/// Contexto tras compactar, que la petición siguiente escribe en caché con TTL de 1 h.
const AFTER_COMPACT: u64 = 40_000;

/// $ de `n` tokens a `per_million` $ por millón.
fn usd(n: u64, per_million: f64) -> f64 {
    n as f64 * per_million / 1e6
}

/// El precio del modelo: el de `pricing.toml` y, si no lo tiene (o está roto), el de `Pricing::defaults`.
/// Lee el fichero una vez por proceso.
pub fn price(model: &str) -> Option<&'static Price> {
    static USER: OnceLock<Pricing> = OnceLock::new();
    static DEFAULTS: OnceLock<Pricing> = OnceLock::new();
    let user = USER.get_or_init(|| match Pricing::load(&stats::default_pricing()) {
        Ok(p) => p.unwrap_or_else(Pricing::defaults),
        Err(e) => {
            eprintln!("aviso: {e}");
            Pricing::defaults()
        }
    });
    user.find(model).or_else(|| DEFAULTS.get_or_init(Pricing::defaults).find(model))
}

/// Precio de escritura según el TTL.
fn write_price(ttl: Duration, price: &Price) -> f64 {
    if ttl >= Duration::from_secs(3600) { price.write_1h() } else { price.cache_escrita }
}

pub fn read_cost(context: u64, price: &Price) -> f64 {
    usd(context, price.cache_leida)
}

pub fn rewrite_cost(context: u64, ttl: Duration, price: &Price) -> f64 {
    usd(context, write_price(ttl, price))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Compact {
    /// Con la caché caliente: lee el contexto de caché.
    pub warm: f64,
    /// Con la caché caducada: lee el contexto entero como entrada sin caché.
    pub cold: f64,
}

/// Las dos llevan el resumen (`SUMMARY_TOKENS` de salida) y la escritura del contexto nuevo (`AFTER_COMPACT`, 1 h).
/// ponytail: tamaños de resumen y de contexto tras compactar fijos; medirlos de los transcripts si se desvían.
pub fn compact_estimate(context: u64, price: &Price) -> Compact {
    let after = usd(SUMMARY_TOKENS, price.salida) + usd(AFTER_COMPACT, price.write_1h());
    Compact { warm: read_cost(context, price) + after, cold: usd(context, price.entrada) + after }
}

pub fn turn_cost(totals: &Totals, ttl: Duration, price: &Price) -> f64 {
    usd(totals.input, price.entrada)
        + usd(totals.cache_read, price.cache_leida)
        + usd(totals.cache_write, write_price(ttl, price))
        + usd(totals.output, price.salida)
}

/// Contexto con que arranca una sesión limpia en un proyecto grande (mediana medida el 2026-12-22).
/// ponytail: fijo; medirlo por proyecto si se desvía.
const NEW_SESSION: u64 = 100_000;

/// Peticiones en que un relevo se paga solo: lo que cuesta escribirlo y abrir la sesión nueva, entre lo que deja de
/// leer cada petición. `base`: contexto de la sesión base, que se lee de caché; sin ella, la sesión nueva se escribe
/// entera. `warm`: la caché de la sesión actual sigue viva. `None` si la sesión nueva no sería más pequeña.
pub fn relay_payback(context: u64, base: Option<u64>, warm: bool, price: &Price) -> Option<u64> {
    let start = base.unwrap_or(NEW_SESSION);
    let gain = usd(context.checked_sub(start)?, price.cache_leida);
    let read = if warm { read_cost(context, price) } else { usd(context, price.entrada) };
    let open = if base.is_some() { read_cost(start, price) } else { usd(start, price.write_1h()) };
    // El margen quita el error de coma flotante: 16,0000001 peticiones son 16.
    (gain > 0.0).then(|| ((read + usd(SUMMARY_TOKENS, price.salida) + open) / gain - 1e-6).ceil() as u64)
}

/// Un encargo pequeño a la sesión (buscar una regla y cambiarla): `steps` peticiones que releen el contexto, unos 4.000 tokens
/// nuevos (el mensaje y lo que lee) y unos 1.500 de respuesta. Con la caché caducada, la primera petición reescribe el contexto.
/// ponytail: tamaños fijos, medidos en un turno; sacarlos de los turnos de la sesión si se desvían.
pub fn small_task(context: u64, warm: Option<Duration>, ttl: Duration, price: &Price) -> f64 {
    const STEPS: u64 = 4;
    let first = if warm.is_some() { read_cost(context, price) } else { rewrite_cost(context, ttl, price) };
    first + read_cost(context, price) * (STEPS - 1) as f64 + usd(4_000, write_price(ttl, price)) + usd(1_500, price.salida)
}

/// «≈2,15 $»: dos decimales con coma.
pub fn approx(usd: f64) -> String {
    if usd < 0.01 { "menos de 0,01 $".into() } else { format!("≈{usd:.2} $").replace('.', ",") }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Duration = Duration::from_secs(3600);
    const FIVE_MIN: Duration = Duration::from_secs(300);

    fn opus() -> Price {
        Pricing::defaults().find("claude-opus-5-5").unwrap().clone()
    }

    #[test]
    fn reanudar_269k_de_opus() {
        let p = opus();
        assert_eq!(approx(rewrite_cost(269_000, HOUR, &p)), "≈2,15 $");
        assert_eq!(approx(read_cost(269_000, &p)), "≈0,05 $");
        assert_eq!(approx(0.004), "menos de 0,01 $");
        assert_eq!(approx(rewrite_cost(269_000, FIVE_MIN, &p)), "≈1,34 $", "5 min: 5 $ por millón");
    }

    #[test]
    fn compactar_caliente_y_caducada() {
        let c = compact_estimate(269_000, &opus());
        // Resumen 0,08 $ y contexto nuevo 0,32 $; caliente lee 0,0538 $, caducada 1,076 $.
        assert!((c.warm - (0.0538 + 0.08 + 0.32)).abs() < 1e-9);
        assert!((c.cold - (1.076 + 0.08 + 0.32)).abs() < 1e-9);
    }

    #[test]
    fn el_relevo_se_paga_antes_desde_una_base() {
        let p = opus();
        // Limpia: (0,08 + 0,08 + 0,80) / 0,06 por petición. Desde la base: (0,08 + 0,08 + 0,02) / 0,06.
        assert_eq!(relay_payback(400_000, None, true, &p), Some(16));
        assert_eq!(relay_payback(400_000, Some(100_000), true, &p), Some(3));
        assert!(relay_payback(400_000, None, false, &p) > Some(16), "con la caché caducada cuesta más");
        assert_eq!(relay_payback(80_000, None, true, &p), None, "la sesión nueva no sería más pequeña");
        assert_eq!(relay_payback(100_000, None, true, &p), None);
    }

    #[test]
    fn coste_de_un_turno() {
        let t = Totals { input: 1_000, cache_read: 1_000_000, cache_write: 100_000, output: 10_000, ..Default::default() };
        let p = opus();
        assert!((turn_cost(&t, HOUR, &p) - (0.004 + 0.2 + 0.8 + 0.2)).abs() < 1e-9);
        assert!((turn_cost(&t, FIVE_MIN, &p) - (0.004 + 0.2 + 0.5 + 0.2)).abs() < 1e-9);
    }

    #[test]
    fn un_encargo_pequeno() {
        let p = opus();
        // Cuatro lecturas de 100.000 tokens (0,08 $), 4.000 nuevos (0,032 $) y 1.500 de respuesta (0,03 $).
        assert!((small_task(100_000, Some(HOUR), HOUR, &p) - 0.142).abs() < 1e-9);
        assert!(small_task(100_000, None, HOUR, &p) > 0.8, "con la caché caducada hay que reescribirlo");
    }

    #[test]
    fn precio_de_un_modelo() {
        assert!(price("claude-opus-5-5").is_some());
        assert!(price("claude-haiku-4-5-20251001").is_some());
        assert!(price("modelo-inventado").is_none());
    }
}
