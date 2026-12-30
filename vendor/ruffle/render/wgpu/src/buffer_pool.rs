use crate::descriptors::Descriptors;
use crate::globals::Globals;
use fnv::FnvHashMap;
use std::fmt::{Debug, Formatter};
use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

static NEXT_POOL_TEX_ID: AtomicU64 = AtomicU64::new(1);
static POOL_OVERFLOW_DROPS: AtomicU64 = AtomicU64::new(0);

pub type PooledTextureEntry = (wgpu::Texture, wgpu::TextureView, Option<wgpu::BindGroup>, u64);

type PoolInner<T> = Mutex<Vec<T>>;
type Constructor<Type, Description> = Box<dyn Fn(&Descriptors, &Description) -> Type>;

#[derive(Debug, Default)]
pub struct TexturePool {
    pools: FnvHashMap<TextureKey, PooledTextureBucket>,
    globals_cache: FnvHashMap<GlobalsKey, Arc<Globals>>,
    complex_blend_binds: FnvHashMap<(u64, u64), wgpu::BindGroup>,
    last_overflow_gen: u64,
    current_frame: u64,
}

#[derive(Debug)]
struct PooledTextureBucket {
    pool: BufferPool<PooledTextureEntry, AlwaysCompatible>,
    last_used_frame: u64,
    bytes_per_tex: u64,
}

impl TexturePool {
    pub fn new() -> Self {
        Default::default()
    }

    /// Advances the internal frame counter used for LRU eviction of stale texture buckets.
    pub fn advance_frame(&mut self) {
        self.current_frame = self.current_frame.saturating_add(1);
    }

    /// Evicts ONLY idle buckets that were not used for at least `max_idle_frames` renders,
    /// preserving every hot render target used by the current frame (eliminating per-frame
    /// `vkCreateImage` / `vkDestroyImage` thrashing!).
    pub fn evict_stale(&mut self, max_idle_frames: u64, max_pooled: usize, max_bytes: u64) {
        let cutoff = self.current_frame.saturating_sub(max_idle_frames);
        let mut evicted_any = false;
        self.pools.retain(|_, bucket| {
            if bucket.last_used_frame < cutoff {
                bucket.pool.clear();
                evicted_any = true;
                false
            } else {
                true
            }
        });

        let mut total_pooled: usize = self.pools.values().map(|b| b.pool.available_len()).sum();
        let mut total_bytes: u64 = self
            .pools
            .values()
            .map(|b| (b.pool.available_len() as u64) * b.bytes_per_tex)
            .sum();

        if total_pooled > max_pooled || total_bytes > max_bytes {
            // Still over budget: evict oldest buckets first, never touching the current frame's hot textures.
            let mut candidates: Vec<(TextureKey, u64)> = self
                .pools
                .iter()
                .filter(|(_, b)| b.last_used_frame < self.current_frame)
                .map(|(k, b)| (*k, b.last_used_frame))
                .collect();
            candidates.sort_by_key(|(_, age)| *age);

            for (key, _) in candidates {
                if total_pooled <= max_pooled && total_bytes <= max_bytes {
                    break;
                }
                if let Some(bucket) = self.pools.remove(&key) {
                    let n = bucket.pool.available_len();
                    total_pooled = total_pooled.saturating_sub(n);
                    total_bytes = total_bytes.saturating_sub((n as u64) * bucket.bytes_per_tex);
                    bucket.pool.clear();
                    evicted_any = true;
                }
            }
        }

        let cur_gen = POOL_OVERFLOW_DROPS.load(Ordering::Relaxed);
        if evicted_any || cur_gen != self.last_overflow_gen || self.complex_blend_binds.len() > 2 {
            self.complex_blend_binds.clear();
            self.last_overflow_gen = cur_gen;
        }
    }

    /// Drops all idle pooled textures and cached global bind groups so GPU memory
    /// can be reclaimed back to the driver during periodic memory trims.
    pub fn clear(&mut self) {
        self.pools.clear();
        self.globals_cache.clear();
        self.complex_blend_binds.clear();
        self.last_overflow_gen = POOL_OVERFLOW_DROPS.load(Ordering::Relaxed);
    }

    /// Returns a cached complex-blend `BindGroup` for `(bg_id, fg_id)` while guaranteeing
    /// zero zombie textures by immediately invalidating on any pool overflow drop!
    pub fn get_complex_blend_bind_group(
        &mut self,
        descriptors: &Descriptors,
        bg_id: u64,
        bg_view: &wgpu::TextureView,
        fg_id: Option<u64>,
        fg_view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        let cur_gen = POOL_OVERFLOW_DROPS.load(Ordering::Relaxed);
        if cur_gen != self.last_overflow_gen {
            self.complex_blend_binds.clear();
            self.last_overflow_gen = cur_gen;
        }
        if let Some(fg_id) = fg_id {
            if self.complex_blend_binds.len() >= 4 && !self.complex_blend_binds.contains_key(&(bg_id, fg_id)) {
                self.complex_blend_binds.clear();
            }
            return self
                .complex_blend_binds
                .entry((bg_id, fg_id))
                .or_insert_with(|| {
                    descriptors
                        .device
                        .create_bind_group(&wgpu::BindGroupDescriptor {
                            label: None,
                            layout: &descriptors.bind_layouts.blend,
                            entries: &[
                                wgpu::BindGroupEntry {
                                    binding: 0,
                                    resource: wgpu::BindingResource::TextureView(bg_view),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 1,
                                    resource: wgpu::BindingResource::TextureView(fg_view),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 2,
                                    resource: wgpu::BindingResource::Sampler(
                                        descriptors.bitmap_samplers.get_sampler(false, false),
                                    ),
                                },
                            ],
                        })
                })
                .clone();
        }
        descriptors
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &descriptors.bind_layouts.blend,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(bg_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(fg_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(
                            descriptors.bitmap_samplers.get_sampler(false, false),
                        ),
                    },
                ],
            })
    }

    /// Returns the number of idle textures currently held inside this pool.
    pub fn pooled_count(&self) -> usize {
        self.pools.values().map(|b| b.pool.available_len()).sum()
    }

    pub fn get_texture(
        &mut self,
        descriptors: &Descriptors,
        size: wgpu::Extent3d,
        usage: wgpu::TextureUsages,
        format: wgpu::TextureFormat,
        sample_count: u32,
    ) -> PoolEntry<PooledTextureEntry, AlwaysCompatible> {
        let key = TextureKey {
            size,
            usage,
            format,
            sample_count,
        };
        let bpp = if format == wgpu::TextureFormat::Stencil8 {
            1u64
        } else {
            4u64
        };
        let bytes_per_tex = u64::from(size.width)
            * u64::from(size.height)
            * bpp
            * u64::from(sample_count.max(1));
        let now_frame = self.current_frame;
        let bucket = self.pools.entry(key).or_insert_with(|| {
            let label = if cfg!(feature = "render_debug_labels") {
                use std::sync::atomic::{AtomicU32, Ordering};
                static ID_COUNT: AtomicU32 = AtomicU32::new(0);
                let id = ID_COUNT.fetch_add(1, Ordering::Relaxed);
                create_debug_label!("Pooled texture {}", id)
            } else {
                None
            };
            let pool = BufferPool::new(Box::new(move |descriptors, _description| {
                let texture = descriptors.device.create_texture(&wgpu::TextureDescriptor {
                    label: label.as_deref(),
                    size,
                    mip_level_count: 1,
                    sample_count,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    view_formats: &[format],
                    usage,
                });
                let view = texture.create_view(&Default::default());
                let bitmap_bind_group = if usage.contains(wgpu::TextureUsages::TEXTURE_BINDING)
                    && sample_count == 1
                {
                    Some(descriptors.device.create_bind_group(
                        &wgpu::BindGroupDescriptor {
                            layout: &descriptors.bind_layouts.bitmap,
                            entries: &[
                                wgpu::BindGroupEntry {
                                    binding: 0,
                                    resource: wgpu::BindingResource::TextureView(&view),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 1,
                                    resource: wgpu::BindingResource::Sampler(
                                        descriptors.bitmap_samplers.get_sampler(false, false),
                                    ),
                                },
                            ],
                            label: None,
                        },
                    ))
                } else {
                    None
                };
                let id = NEXT_POOL_TEX_ID.fetch_add(1, Ordering::Relaxed);
                (texture, view, bitmap_bind_group, id)
            }));
            PooledTextureBucket {
                pool,
                last_used_frame: now_frame,
                bytes_per_tex,
            }
        });
        bucket.last_used_frame = now_frame;
        bucket.pool.take(descriptors, AlwaysCompatible)
    }

    pub fn get_globals(
        &mut self,
        descriptors: &Descriptors,
        viewport_width: u32,
        viewport_height: u32,
    ) -> Arc<Globals> {
        self.globals_cache
            .entry(GlobalsKey {
                viewport_width,
                viewport_height,
            })
            .or_insert_with(|| {
                Arc::new(Globals::new(
                    &descriptors.device,
                    &descriptors.bind_layouts.globals,
                    viewport_width,
                    viewport_height,
                ))
            })
            .clone()
    }
}

#[derive(Copy, Clone, Debug, Hash, Eq, PartialEq)]
struct TextureKey {
    size: wgpu::Extent3d,
    usage: wgpu::TextureUsages,
    format: wgpu::TextureFormat,
    sample_count: u32,
}

#[derive(Copy, Clone, Debug, Hash, Eq, PartialEq)]
struct GlobalsKey {
    viewport_width: u32,
    viewport_height: u32,
}

pub trait BufferDescription: Clone + Debug {
    type Cost: Ord;

    /// If the potential buffer represented by this description (`self`)
    /// fits another existing buffer and its description (`other`),
    /// return the cost to use that buffer instead of making a new one.
    ///
    /// Cost is an arbitrary unit, but lower is better.
    /// None means that the other buffer cannot be used in place of this one.
    fn cost_to_use(&self, other: &Self) -> Option<Self::Cost>;
}

#[derive(Clone, Debug)]
pub struct AlwaysCompatible;

impl BufferDescription for AlwaysCompatible {
    type Cost = ();

    fn cost_to_use(&self, _other: &Self) -> Option<()> {
        Some(())
    }
}

pub struct BufferPool<Type, Description: BufferDescription> {
    available: Arc<PoolInner<(Type, Description)>>,
    constructor: Constructor<Type, Description>,
}

impl<Type, Description: BufferDescription> Debug for BufferPool<Type, Description> {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BufferPool").finish()
    }
}

impl<Type, Description: BufferDescription> BufferPool<Type, Description> {
    pub fn new(constructor: Constructor<Type, Description>) -> Self {
        Self {
            available: Arc::new(Mutex::new(vec![])),
            constructor,
        }
    }

    /// Drops all idle buffers currently waiting in this pool.
    pub fn clear(&self) {
        if let Ok(mut guard) = self.available.lock() {
            guard.clear();
            guard.shrink_to_fit();
        }
    }

    /// Returns the number of idle items currently held in this pool.
    pub fn available_len(&self) -> usize {
        self.available.lock().map(|g| g.len()).unwrap_or(0)
    }

    pub fn take(
        &self,
        descriptors: &Descriptors,
        description: Description,
    ) -> PoolEntry<Type, Description> {
        let mut guard = self
            .available
            .lock()
            .expect("Should not be able to lock recursively");
        let mut best: Option<(Description::Cost, usize)> = None;
        for i in 0..guard.len() {
            if let Some(cost) = description.cost_to_use(&guard[i].1) {
                if let Some(best) = &mut best {
                    if best.0 > cost {
                        *best = (cost, i);
                    }
                } else if best.is_none() {
                    best = Some((cost, i));
                }
            }
        }

        let (item, used_description) = if let Some((_, best)) = best {
            guard.swap_remove(best)
        } else {
            let item = (self.constructor)(descriptors, &description);
            (item, description)
        };
        PoolEntry {
            item: Some(item),
            description: used_description,
            pool: Arc::downgrade(&self.available),
        }
    }
}

pub struct PoolEntry<Type, Description: BufferDescription> {
    item: Option<Type>,
    description: Description,
    pool: Weak<PoolInner<(Type, Description)>>,
}

impl<Type: PartialEq, Description: BufferDescription> PartialEq for PoolEntry<Type, Description> {
    fn eq(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.pool, &other.pool) && self.item.eq(&other.item)
    }
}

impl<Type, Description: BufferDescription> Debug for PoolEntry<Type, Description>
where
    Type: Debug,
{
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("PoolEntry").field(&self.item).finish()
    }
}

impl<Type, Description: BufferDescription> Drop for PoolEntry<Type, Description> {
    fn drop(&mut self) {
        const MAX_IDLE_PER_BUCKET: usize = 2;
        if let Some(item) = self.item.take() {
            if let Some(pool) = self.pool.upgrade() {
                let mut guard = pool
                    .lock()
                    .expect("Should not be able to lock recursively");
                if guard.len() < MAX_IDLE_PER_BUCKET {
                    guard.push((item, self.description.clone()));
                } else {
                    POOL_OVERFLOW_DROPS.fetch_add(1, Ordering::Relaxed);
                }
            } else {
                POOL_OVERFLOW_DROPS.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

impl<Type, Description: BufferDescription> Deref for PoolEntry<Type, Description> {
    type Target = Type;

    fn deref(&self) -> &Self::Target {
        self.item.as_ref().expect("Item should exist until dropped")
    }
}
