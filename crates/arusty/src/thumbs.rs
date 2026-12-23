//! Miniaturas de la cuadrícula del explorador. Las hacen dos hilos, solo de lo que se ve: cada frame sustituye la lista de
//! lo que falta, así que lo que ya ha pasado de largo no se hace. En la GPU quedan como mucho `KEEP`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::SystemTime;

use egui::{ColorImage, TextureHandle};

/// Medidas máximas de una miniatura, en píxeles.
pub const W: u32 = 128;
pub const H: u32 = 96;
/// Miniaturas que se guardan. A 48 kB cada una, 5 MB, más lo que reserva de más la GPU.
const KEEP: usize = 96;
/// Una imagen que al decodificarla ocupa más que esto no tiene miniatura.
const MAX_ALLOC: u64 = 96 << 20;
/// Lo que espera un hilo sin trabajo antes de devolver la memoria que ha usado.
const REST: std::time::Duration = std::time::Duration::from_secs(1);

/// Un fichero tal como estaba: si cambia, su miniatura se rehace.
pub type Key = (PathBuf, Option<SystemTime>);

enum Slot {
    Ready(TextureHandle, u64),
    /// No se pudo hacer: se queda con su icono.
    Failed(u64),
}

#[derive(Default)]
struct Queue {
    wanted: Vec<Key>,
    doing: Vec<Key>,
    closed: bool,
}

pub struct Thumbs {
    queue: Arc<(Mutex<Queue>, Condvar)>,
    rx: Receiver<(Key, Option<ColorImage>)>,
    slots: HashMap<Key, Slot>,
    tick: u64,
}

impl Thumbs {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Thumbs {
        let (tx, rx) = channel();
        let queue: Arc<(Mutex<Queue>, Condvar)> = Arc::default();
        for _ in 0..2 {
            let (queue, tx, wake) = (queue.clone(), tx.clone(), wake.clone());
            let _ = std::thread::Builder::new().name("arusty-miniaturas".into()).spawn(move || work(&queue, &tx, &*wake));
        }
        Thumbs { queue, rx, slots: HashMap::new(), tick: 0 }
    }

    /// La miniatura de `key`, si ya está.
    pub fn get(&mut self, key: &Key) -> Option<TextureHandle> {
        match self.slots.get_mut(key)? {
            Slot::Ready(tex, used) => {
                *used = self.tick;
                Some(tex.clone())
            }
            Slot::Failed(_) => None,
        }
    }

    /// Lo que se ve en este frame, en orden: recoge lo que ha llegado y pide lo que falta.
    pub fn frame(&mut self, ctx: &egui::Context, seen: Vec<Key>) {
        self.tick += 1;
        while let Ok((key, img)) = self.rx.try_recv() {
            let slot = match img {
                Some(img) => {
                    // Un icono pequeño se ve con sus píxeles.
                    let small = img.resolution().into_iter().max().unwrap_or(0) <= 48;
                    Slot::Ready(ctx.load_texture("miniatura", img, if small { egui::TextureOptions::NEAREST } else { egui::TextureOptions::LINEAR }), self.tick)
                }
                None => Slot::Failed(self.tick),
            };
            self.slots.insert(key, slot);
        }
        // Lo que se ve no se tira, aunque en una pantalla grande quepan más: habría que hacerlo otra vez en cada frame.
        let keep = KEEP.max(seen.len());
        while self.slots.len() > keep {
            let used = |s: &Slot| match s {
                Slot::Ready(_, t) | Slot::Failed(t) => *t,
            };
            let Some(old) = self.slots.iter().min_by_key(|(_, s)| used(s)).map(|(k, _)| k.clone()) else { break };
            self.slots.remove(&old);
        }
        let missing: Vec<Key> = seen.into_iter().filter(|k| !self.slots.contains_key(k)).collect();
        let mut q = self.queue.0.lock().unwrap_or_else(PoisonError::into_inner);
        let missing: Vec<Key> = missing.into_iter().filter(|k| !q.doing.contains(k)).collect();
        if q.wanted != missing {
            q.wanted = missing;
            self.queue.1.notify_all();
        }
    }

    #[cfg(test)]
    fn count(&self) -> usize {
        self.slots.len()
    }
}

impl Drop for Thumbs {
    fn drop(&mut self) {
        self.queue.0.lock().unwrap_or_else(PoisonError::into_inner).closed = true;
        self.queue.1.notify_all();
    }
}

fn work(queue: &(Mutex<Queue>, Condvar), tx: &Sender<(Key, Option<ColorImage>)>, wake: &(dyn Fn() + Send + Sync)) {
    // Ha hecho algo desde la última vez que devolvió la memoria.
    let mut used = false;
    let lock = || queue.0.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let mut q = lock();
        let key = loop {
            if q.closed {
                return;
            }
            if !q.wanted.is_empty() {
                break q.wanted.remove(0);
            }
            if !used {
                q = queue.1.wait(q).unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            // `trim_memory` para a los demás hilos que piden memoria, el de la ventana también: solo tras un rato sin nada que hacer.
            let (back, rest) = queue.1.wait_timeout(q, REST).unwrap_or_else(PoisonError::into_inner);
            q = back;
            if rest.timed_out() && q.wanted.is_empty() && !q.closed {
                drop(q);
                crate::plataforma::trim_memory();
                used = false;
                q = lock();
            }
        };
        used = true;
        q.doing.push(key.clone());
        drop(q);
        // Un fallo del decodificador con un fichero raro no se lleva el hilo.
        let img = std::panic::catch_unwind(|| {
            // Se vuelve a mirar aquí: pudo cambiar desde que se leyó la carpeta.
            if !crate::folder::may_read_alone(&key.0) {
                return None;
            }
            let bytes = crate::viewer::read_up_to(&key.0, crate::picture::MAX_FILE).ok()?;
            crate::picture::thumbnail(&bytes, W, H, MAX_ALLOC)
        });
        let sent = tx.send((key.clone(), img.ok().flatten())).is_ok();
        lock().doing.retain(|k| *k != key);
        if !sent {
            return;
        }
        wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn solo_se_hace_lo_que_se_ve_y_no_pasa_del_tope() {
        let dir = std::env::temp_dir().join(format!("arusty-miniaturas-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = crate::picture::tests::png(200, 100);
        let keys: Vec<Key> = (0..KEEP + 20).map(|i| (dir.join(format!("{i}.png")), None)).collect();
        for k in &keys {
            std::fs::write(&k.0, &png).unwrap();
        }
        std::fs::write(&keys[1].0, "no es una imagen").unwrap();
        let ctx = egui::Context::default();
        let mut t = Thumbs::new(Arc::new(|| {}));
        let mut until = |seen: &[Key]| {
            let start = Instant::now();
            while !seen.iter().all(|k| t.slots.contains_key(k)) {
                assert!(start.elapsed() < Duration::from_secs(20));
                t.frame(&ctx, seen.to_vec());
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        until(&keys[..3]);
        for part in keys.chunks(40) {
            until(part);
        }
        assert!(t.count() <= KEEP, "{}", t.count());
        assert!(t.get(&keys[KEEP + 19]).is_some_and(|x| x.resolution() == [128, 64]));
        assert!(t.get(&keys[1]).is_none(), "la primera ya no está, y no era una imagen");
        drop(t);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// En una pantalla grande caben más de `KEEP`: si se tiran las que se ven, se rehacen sin parar.
    #[test]
    fn lo_que_se_ve_no_se_tira() {
        let ctx = egui::Context::default();
        let mut t = Thumbs::new(Arc::new(|| {}));
        let seen: Vec<Key> = (0..KEEP + 20).map(|i| (PathBuf::from(format!("/no/existe/{i}.png")), None)).collect();
        let start = Instant::now();
        while t.count() < seen.len() {
            assert!(start.elapsed() < Duration::from_secs(5), "solo {}", t.count());
            t.frame(&ctx, seen.clone());
            std::thread::sleep(Duration::from_millis(2));
        }
        t.frame(&ctx, vec![]);
        assert_eq!(t.count(), KEEP, "al dejar de verse, sí");
    }
}
