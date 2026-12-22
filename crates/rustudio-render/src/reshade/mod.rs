//! ReShade effects over the finished 3D picture.
//!
//! The chosen techniques run in their order between the post chain
//! (tone mapping, FXAA) and what is drawn on top of the picture (always-on-top
//! adornments, editor outlines, GUIs). Without any, [`crate::render::Renderer`]
//! holds no [`ReShade`] and nothing here runs.
//!
//! * [`build`]: compiles effects and makes their GPU objects, on a thread of
//!   its own; a technique that wgpu would refuse is found there and left out.
//! * [`view`]: one view's pictures and the commands of a frame.
//! * [`sources`]: uniforms with a `source` (time, frame count, ...).
//!
//! Effects are compiled for a picture size. While another size is being
//! built the last chain goes on at its own, scaled.

mod build;
mod sources;
mod view;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;

use egui_wgpu::wgpu;
use rustudio_reshade_fx::{FileId, Library, LibraryLimits, Preset};

pub use build::Problem;
use build::{Chain, Gpu};
pub use sources::Inputs;
pub use view::Lens;
pub(crate) use view::View;

/// Device features effects use where the GPU has them. Without, 32-bit float
/// and 16-bit normalized textures are 16-bit floats, and the border address
/// mode clamps.
pub const WANTED_FEATURES: wgpu::Features = wgpu::Features::FLOAT32_FILTERABLE
    .union(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM)
    .union(wgpu::Features::ADDRESS_MODE_CLAMP_TO_BORDER);

/// Sizes kept compiled, so that windows of different sizes don't take turns
/// recompiling.
const SIZES: usize = 4;

/// Which effects to run: the files and the preset that picks among them.
#[derive(Clone)]
pub struct Config {
    pub library: Arc<Library>,
    pub preset: Arc<Preset>,
}

impl Config {
    /// The effect files with a technique the preset turns on.
    fn files(&self) -> Vec<FileId> {
        let on = self.preset.get("", "Techniques").unwrap_or_default();
        let named = |id: &FileId| {
            let name = self.library.file_name(*id);
            // (older presets name the technique alone: it could be in any)
            on.iter().any(|t| t.split_once('@').map_or(!t.is_empty(), |(_, file)| file == name))
        };
        let mut seen = std::collections::HashSet::new();
        self.library.effects().filter(named).filter(|id| seen.insert(self.library.file_name(*id).to_owned())).collect()
    }

    /// `RUSTUDIO_RESHADE_PATH` (folders, as in PATH) with
    /// `RUSTUDIO_RESHADE_PRESET` (a preset file): effects for one run,
    /// whatever the settings say.
    pub fn from_env() -> Option<Config> {
        let folders = std::env::var_os("RUSTUDIO_RESHADE_PATH")?;
        let preset = PathBuf::from(std::env::var_os("RUSTUDIO_RESHADE_PRESET")?);
        let text = match std::fs::read_to_string(&preset) {
            Ok(t) => t,
            Err(e) => {
                log::warn!(target: "rustudio::reshade", "{}: {e}", preset.display());
                return None;
            }
        };
        let folders: Vec<PathBuf> = std::env::split_paths(&folders).collect();
        let library = Library::scan(&folders, &LibraryLimits::default());
        Some(Config { library: Arc::new(library), preset: Arc::new(Preset::parse(&text)) })
    }
}

struct Request {
    generation: u64,
    size: [u32; 2],
    config: Config,
    cancelled: Arc<AtomicBool>,
}

pub struct ReShade {
    config: Config,
    /// Counts the configs: chains of an older one are replaced.
    generation: u64,
    cancelled: Arc<AtomicBool>,
    chains: Vec<Arc<Chain>>,
    building: Vec<[u32; 2]>,
    to_worker: Sender<Request>,
    from_worker: Receiver<Chain>,
    #[cfg(test)]
    worker: Option<std::thread::JoinHandle<()>>,
    pub inputs: Inputs,
    /// GPU memory ran short: off until the next config.
    out_of_memory: bool,
    oom_epoch: u64,
}

impl ReShade {
    /// None when the preset turns nothing on, or on OpenGL, whose driver
    /// takes calls from one thread only.
    pub fn new(rs: &egui_wgpu::RenderState, vram: Option<u64>, config: Config) -> Option<Self> {
        if rs.adapter.get_info().backend == wgpu::Backend::Gl {
            log::warn!(target: "rustudio::reshade", "ReShade effects need Vulkan, DirectX 12 or Metal");
            return None;
        }
        if config.files().is_empty() {
            return None;
        }
        let (to_worker, requests) = std::sync::mpsc::channel::<Request>();
        let (results, from_worker) = std::sync::mpsc::channel();
        let gpu = Gpu::new(rs, vram);
        let spawned = std::thread::Builder::new()
            .name("rustudio-reshade".into())
            .stack_size(crate::SHADER_STACK_SIZE)
            .spawn(move || {
                // What is left of the device is dropped under a hold too:
                // the driver may be gone once the process is exiting.
                let mut owned = std::mem::ManuallyDrop::new((gpu, None));
                let (gpu, kit) = &mut *owned;
                for r in requests {
                    if r.cancelled.load(Ordering::Relaxed) {
                        continue;
                    }
                    // (None: the process is exiting)
                    let Some(_hold) = crate::render_thread::gpu_work() else { return };
                    let work = || build::chain(gpu, kit, &r.config, r.size, r.generation, &r.cancelled);
                    let chain = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                        .unwrap_or_else(|_| Chain::failed(r.size, r.generation, "internal error while building the effects"));
                    // (an unwanted chain is dropped here, under the hold)
                    if results.send(chain).is_err() {
                        break;
                    }
                }
                if let Some(_hold) = crate::render_thread::gpu_work() {
                    drop(std::mem::ManuallyDrop::into_inner(owned));
                }
            });
        #[cfg_attr(not(test), allow(unused_variables))]
        let worker = match spawned {
            Ok(w) => w,
            Err(e) => {
                log::warn!(target: "rustudio::reshade", "no thread for effects: {e}");
                return None;
            }
        };
        Some(ReShade {
            #[cfg(test)]
            worker: Some(worker),
            config,
            generation: 1,
            cancelled: Arc::default(),
            chains: Vec::new(),
            building: Vec::new(),
            to_worker,
            from_worker,
            inputs: Inputs::default(),
            out_of_memory: false,
            oom_epoch: crate::gpu_health::oom_epoch(),
        })
    }

    /// Other effects from the next build on.
    pub fn set_config(&mut self, config: Config) {
        self.config = config;
        self.generation += 1;
        self.cancelled.store(true, Ordering::Relaxed);
        self.cancelled = Arc::default();
        self.building.clear();
        self.out_of_memory = false;
        self.oom_epoch = crate::gpu_health::oom_epoch();
    }

    fn take_results(&mut self) {
        while let Ok(chain) = self.from_worker.try_recv() {
            self.accept(chain);
        }
    }

    fn accept(&mut self, chain: Chain) {
        if chain.generation != self.generation {
            return;
        }
        self.building.retain(|s| *s != chain.size);
        for p in &chain.problems {
            log::log!(target: "rustudio::reshade", if p.error { log::Level::Error } else { log::Level::Warn }, "{p}");
        }
        self.chains.retain(|c| c.generation == self.generation && c.size != chain.size);
        self.chains.push(Arc::new(chain));
        if self.chains.len() > SIZES {
            self.chains.remove(0);
        }
    }

    /// The chain to run on a picture of `size`, asking for the right one if
    /// it isn't there yet.
    fn chain_for(&mut self, size: [u32; 2]) -> Option<Arc<Chain>> {
        self.take_results();
        // Effects are the first thing to go when memory is short.
        let epoch = crate::gpu_health::oom_epoch();
        if epoch != self.oom_epoch {
            self.oom_epoch = epoch;
            if crate::gpu_health::oom_seen() && !self.out_of_memory {
                self.out_of_memory = true;
                self.chains.clear();
                log::warn!(target: "rustudio::reshade", "effects are off: GPU memory is short");
            }
        }
        if self.out_of_memory {
            return None;
        }
        let current = |c: &&Arc<Chain>| c.generation == self.generation && c.size == size;
        if let Some(i) = self.chains.iter().position(|c| current(&c)) {
            // (the least recently used goes first)
            let chain = self.chains.remove(i);
            self.chains.push(chain.clone());
            return Some(chain).filter(|c| c.runs());
        }
        if !self.building.contains(&size) {
            self.building.push(size);
            let request = Request {
                generation: self.generation,
                size,
                config: self.config.clone(),
                cancelled: self.cancelled.clone(),
            };
            let _ = self.to_worker.send(request);
        }
        // Meanwhile what ran last, in the closest size.
        let far = |c: &&Arc<Chain>| c.size[0].abs_diff(size[0]) + c.size[1].abs_diff(size[1]);
        self.chains.iter().filter(|c| c.runs()).min_by_key(far).cloned()
    }

    /// Waits for what is being built (screenshots and tests).
    pub fn wait(&mut self) {
        while !self.building.is_empty() {
            match self.from_worker.recv() {
                Ok(chain) => self.accept(chain),
                Err(_) => return self.building.clear(),
            }
        }
    }

    pub fn is_building(&self) -> bool {
        !self.building.is_empty()
    }

    /// The effects move by themselves, or some are about to appear: the view
    /// has to be drawn again though nothing in it changed.
    pub fn needs_repaint(&self) -> bool {
        self.is_building() || self.chains.iter().any(|c| c.runs() && c.animated)
    }

    /// What went wrong in the newest build.
    pub fn problems(&self) -> &[Problem] {
        self.chains.last().map_or(&[], |c| &c.problems)
    }

    /// Runs the effects on a view's picture.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn encode(
        &mut self,
        rs: &egui_wgpu::RenderState,
        encoder: &mut wgpu::CommandEncoder,
        view: &mut Option<Box<View>>,
        picture: &wgpu::Texture,
        picture_view: &wgpu::TextureView,
        depth: &wgpu::TextureView,
        lens: Lens,
    ) {
        let Some(chain) = self.chain_for([picture.width(), picture.height()]) else {
            *view = None;
            return;
        };
        if view.as_ref().is_none_or(|v| !Arc::ptr_eq(v.chain(), &chain)) {
            // (the old one first: both may not fit)
            *view = None;
            match View::new(&rs.device, chain) {
                Ok(v) => *view = Some(Box::new(v)),
                Err(e) => {
                    self.out_of_memory = true;
                    log::warn!(target: "rustudio::reshade", "effects are off: {e}");
                    return;
                }
            }
        }
        if let Some(v) = view {
            v.encode(&rs.device, &rs.queue, encoder, picture, picture_view, depth, lens, &self.inputs);
        }
    }
}

impl Drop for ReShade {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        // The test harness exits without `render_thread::quiesce`.
        #[cfg(test)]
        if let Some(worker) = self.worker.take() {
            self.to_worker = std::sync::mpsc::channel().0;
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests;
