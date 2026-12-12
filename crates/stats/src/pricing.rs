//! Coste en $ a partir de `pricing.toml`: precio por millón de tokens de cada modelo.
//!
//! ```toml
//! [[precio]]
//! modelo = "claude-haiku-4-5*"   # `*` al final: cualquier id que empiece así
//! entrada = 1.0
//! salida = 5.0
//! cache_leida = 0.10
//! cache_escrita = 2.0
//! ```
//! Sin `*`, el id tiene que ser idéntico. Si casan varios, gana el patrón más largo.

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
    pub cache_escrita: f64,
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

/// `$XDG_CONFIG_HOME/oxido/pricing.toml`, o `~/.config/oxido/pricing.toml`.
pub fn default_pricing() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"))
        .join("oxido/pricing.toml")
}

impl Pricing {
    pub fn parse(text: &str) -> Result<Pricing, String> {
        let p: Pricing = toml::from_str(text).map_err(|e| e.to_string())?;
        for x in &p.precio {
            let prices = [x.entrada, x.salida, x.cache_leida, x.cache_escrita];
            if prices.iter().any(|v| !v.is_finite() || *v < 0.0) {
                return Err(format!("precio no válido para «{}»", x.modelo));
            }
        }
        Ok(p)
    }

    /// `Ok(None)` si el fichero no existe.
    pub fn load(path: &Path) -> Result<Option<Pricing>, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Pricing::parse(&text)
                .map(Some)
                .map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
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
    /// `input` no incluye la caché y `output` ya incluye el razonamiento: no hay doble conteo.
    pub fn cost(&self, t: &Totals) -> f64 {
        (t.input as f64 * self.entrada
            + t.output as f64 * self.salida
            + t.cache_read as f64 * self.cache_leida
            + t.cache_write as f64 * self.cache_escrita)
            / 1e6
    }
}
