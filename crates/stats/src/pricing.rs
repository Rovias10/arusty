//! Coste en $ a partir de `pricing.toml`: precio por millón de tokens de cada modelo.
//!
//! ```toml
//! [[precio]]
//! modelo = "claude-haiku-4-5*"   # `*` al final: cualquier id que empiece así
//! entrada = 1.0
//! salida = 5.0
//! cache_leida = 0.10
//! cache_escrita = 1.25      # escritura con TTL de 5 min
//! cache_escrita_1h = 2.0    # opcional; sin ella, la de 1 h vale `cache_escrita`
//! ```
//! Sin `*`, el id tiene que ser idéntico. Si casan varios, gana el patrón más largo.
//! Sin `pricing.toml`, `load` da los precios por defecto (`Pricing::defaults`).

use crate::{Summary, Totals};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pricing {
    #[serde(default)]
    pub precio: Vec<Price>,
}

/// Dólares por millón de tokens.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    pub modelo: String,
    pub entrada: f64,
    pub salida: f64,
    pub cache_leida: f64,
    /// Escritura de caché con TTL de 5 min.
    pub cache_escrita: f64,
    /// Escritura con TTL de 1 h. Sin ella vale `cache_escrita`: así un `pricing.toml` antiguo, que ponía ahí la de 1 h,
    /// da el mismo coste que antes.
    #[serde(default)]
    pub cache_escrita_1h: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Cost {
    /// Suma de los modelos con precio, en $.
    pub usd: f64,
    /// Un elemento por fila de `Summary::by_model`, en su orden. `usd: None` = sin precio.
    pub by_model: Vec<ModelCost>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelCost {
    pub model: String,
    pub usd: Option<f64>,
}

impl Cost {
    /// El coste total. Un modelo sin precio nunca cuenta como 0 $: se dice que falta.
    pub fn text(&self) -> String {
        let missing = self.by_model.iter().any(|m| m.usd.is_none());
        match (self.by_model.iter().any(|m| m.usd.is_some()), missing) {
            (false, true) => "sin precio".into(),
            (_, true) => format!("{} + sin precio", usd(self.usd)),
            _ => usd(self.usd),
        }
    }
}

impl ModelCost {
    /// `12.34 $`, o «sin precio» si `pricing.toml` no tiene el modelo.
    pub fn text(&self) -> String {
        self.usd.map_or("sin precio".into(), usd)
    }
}

pub fn usd(v: f64) -> String {
    format!("{v:.2} $")
}

/// `$XDG_CONFIG_HOME/arusty/pricing.toml`, o `~/.config/arusty/pricing.toml`.
pub fn default_pricing() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::home_dir().map(std::path::PathBuf::into_os_string).unwrap_or_default()).join(".config"))
        .join("arusty/pricing.toml")
}

impl Pricing {
    pub fn parse(text: &str) -> Result<Pricing, String> {
        let p: Pricing = toml::from_str(text).map_err(|e| e.to_string())?;
        for x in &p.precio {
            let prices = [x.entrada, x.salida, x.cache_leida, x.cache_escrita, x.cache_escrita_1h.unwrap_or(0.0)];
            if prices.iter().any(|v| !v.is_finite() || *v < 0.0) {
                return Err(format!("precio no válido para «{}»", x.modelo));
            }
        }
        Ok(p)
    }

    /// Precios de la API de los modelos de `pricing.example.toml`, en $ por millón de tokens.
    /// Claude: tabla «Model pricing» de https://platform.claude.com/docs/en/about-claude/pricing (2026-12-12);
    /// la escritura de 5 min es 1,25× la entrada y la de 1 h, 2×. Haiku 5.5: tramo de hasta 100.000 tokens.
    /// OpenAI: https://developers.openai.com/api/docs/pricing (2026-12-12), tramo corto; no cobra la escritura.
    pub fn defaults() -> Pricing {
        let p = |modelo: &str, entrada, salida, cache_leida, cache_escrita, cache_escrita_1h| Price {
            modelo: modelo.into(),
            entrada,
            salida,
            cache_leida,
            cache_escrita,
            cache_escrita_1h,
        };
        Pricing {
            precio: vec![
                p("claude-fable-5-2", 8.0, 40.0, 0.20, 10.0, Some(16.0)),
                p("claude-opus-5-6", 4.0, 20.0, 0.20, 5.0, Some(8.0)),
                p("claude-sonnet-5-6", 2.0, 10.0, 0.10, 2.5, Some(4.0)),
                p("claude-opus-5-5", 4.0, 20.0, 0.20, 5.0, Some(8.0)),
                p("claude-sonnet-5-5", 2.0, 10.0, 0.10, 2.5, Some(4.0)),
                p("claude-haiku-5-5", 0.10, 0.50, 0.01, 0.125, Some(0.20)),
                p("claude-haiku-4-5*", 1.0, 5.0, 0.10, 1.25, Some(2.0)),
                p("gpt-6.1-sol", 2.0, 10.0, 0.10, 0.0, None),
                p("gpt-6-astra", 10.0, 50.0, 1.0, 0.0, None),
                p("gpt-5.6-sol", 5.0, 30.0, 0.50, 0.0, None),
                p("gpt-5.6-terra", 2.0, 12.0, 0.20, 0.0, None),
                p("gpt-5.6-luna", 0.20, 1.20, 0.02, 0.0, None),
            ],
        }
    }

    /// Sin el fichero, los precios por defecto: nunca `Ok(None)` (el `Option` queda por compatibilidad).
    pub fn load(path: &Path) -> Result<Option<Pricing>, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Pricing::parse(&text)
                .map(Some)
                .map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Some(Pricing::defaults())),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    pub fn find(&self, model: &str) -> Option<&Price> {
        self.precio
            .iter()
            .filter(|p| match p.modelo.strip_suffix('*') {
                Some(prefix) => model.starts_with(prefix),
                None => model == p.modelo,
            })
            .max_by_key(|p| p.modelo.len())
    }

    pub fn cost(&self, s: &Summary) -> Cost {
        let by_model: Vec<ModelCost> = s
            .by_model
            .iter()
            .map(|r| ModelCost {
                model: r.key.clone(),
                usd: self.find(&r.key).map(|p| p.cost(&r.totals)),
            })
            .collect();
        Cost {
            usd: by_model.iter().filter_map(|m| m.usd).sum(),
            by_model,
        }
    }
}

impl Price {
    /// Escritura con TTL de 1 h, en $ por millón.
    pub fn write_1h(&self) -> f64 {
        self.cache_escrita_1h.unwrap_or(self.cache_escrita)
    }

    /// `input` no incluye la caché y `output` ya incluye el razonamiento: no hay doble conteo.
    /// `Totals` no separa 5 min de 1 h: la escritura va al precio de 1 h, el de Claude Code en el agente principal.
    pub fn cost(&self, t: &Totals) -> f64 {
        (t.input as f64 * self.entrada
            + t.output as f64 * self.salida
            + t.cache_read as f64 * self.cache_leida
            + t.cache_write as f64 * self.write_1h())
            / 1e6
    }
}
