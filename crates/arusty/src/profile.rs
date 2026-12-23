//! Perfilado de frames con `ARUSTY_PROFILE=1`: tiempos por fase y latencia de la salida del PTY a pantalla.
//! Al cerrar imprime p50, p95 y máximo de cada medida.

use std::time::Instant;

pub const STAGES: [&str; 12] = [
    "barra", "paneles", "mapa", "egui total", "teselar", "prep. GPU", "  maquetar", "  glyphon", "  filas maq.", "esperar img", "frame total", "texturas",
];

#[derive(Default)]
pub struct Profile {
    pub on: bool,
    started: Option<Instant>,
    first_frame_ms: Option<f32>,
    frames: Vec<[f32; 12]>,
    /// Primera salida del PTY desde el último frame presentado.
    pending: Option<Instant>,
    latencies: Vec<f32>,
}

impl Profile {
    pub fn new() -> Profile {
        Profile { on: std::env::var_os("ARUSTY_PROFILE").is_some(), started: Some(Instant::now()), ..Default::default() }
    }

    pub fn output_arrived(&mut self) {
        if self.on && self.pending.is_none() {
            self.pending = Some(Instant::now());
        }
    }

    pub fn frame(&mut self, stages: [f32; 12]) {
        if !self.on {
            return;
        }
        if self.first_frame_ms.is_none() {
            self.first_frame_ms = self.started.map(ms);
        }
        self.frames.push(stages);
        if let Some(t) = self.pending.take() {
            self.latencies.push(t.elapsed().as_secs_f32() * 1000.0);
        }
    }

    pub fn report(&self) {
        if !self.on || self.frames.is_empty() {
            return;
        }
        let stats = |mut v: Vec<f32>| {
            v.sort_by(f32::total_cmp);
            let at = |q: f32| v[((v.len() - 1) as f32 * q) as usize];
            format!("p50 {:>6.2}  p95 {:>6.2}  máx {:>6.2} ms", at(0.5), at(0.95), at(1.0))
        };
        eprintln!("perfil: {} frames; primer frame a los {:.0} ms del arranque", self.frames.len(), self.first_frame_ms.unwrap_or(0.0));
        for (i, name) in STAGES.iter().enumerate() {
            eprintln!("  {name:<12} {}", stats(self.frames.iter().map(|f| f[i]).collect()));
        }
        if !self.latencies.is_empty() {
            eprintln!("  {:<12} {}  ({} muestras)", "PTY→pantalla", stats(self.latencies.clone()), self.latencies.len());
        }
    }
}

pub fn ms(t: Instant) -> f32 {
    t.elapsed().as_secs_f32() * 1000.0
}
