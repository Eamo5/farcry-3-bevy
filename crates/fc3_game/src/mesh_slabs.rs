//! Diagnostics for how Bevy packs meshes into GPU buffers ("slabs").
//!
//! Streaming a row of sectors in hands the render thread a few hundred meshes
//! in one frame; writing them out is what the vendored `bevy_mesh` patch
//! speeds up (see `vendor/README.md`), `upload_budget` spreads over a few
//! frames, and the terrain's finer levels of detail are built as the viewer
//! nears so they don't all come at once.
//!
//! FC3_MESH_DEBUG logs each slab's growth and each frame's burst of new mesh
//! data (with where it came from and how long the allocator took);
//! FC3_MESH_SLAB_MB=min,max sets the slab sizes (Bevy's: 1 and 512).
//! FC3_MESH_CHECK=secs reads the slabs back from the GPU that long after the
//! first mesh and names the meshes whose data there isn't what was sent.

use std::collections::HashMap;

use bevy::prelude::*;
use bevy::render::mesh::allocator::{allocate_and_free_meshes, MeshAllocator, MeshAllocatorSettings};
use bevy::render::mesh::RenderMesh;
use bevy::render::render_asset::{prepare_assets, ExtractedAssets};
use bevy::render::render_resource::{Buffer, BufferDescriptor, BufferId, BufferUsages, CommandEncoderDescriptor, MapMode, PollType};
use bevy::render::renderer::{RenderDevice, RenderQueue};
use bevy::render::slab_allocator::SlabAllocatorSettings;
use bevy::render::{Render, RenderApp, RenderSystems};

pub struct MeshSlabsPlugin;

impl Plugin for MeshSlabsPlugin {
    fn build(&self, app: &mut App) {
        let sizes = std::env::var("FC3_MESH_SLAB_MB").ok().and_then(|v| {
            let (a, b) = v.split_once(',')?;
            Some((a.trim().parse::<u64>().ok()?, b.trim().parse::<u64>().ok()?))
        });
        if let (Some((min, max)), Some(render)) = (sizes, app.get_sub_app_mut(RenderApp)) {
            let defaults = SlabAllocatorSettings::default();
            render.insert_resource(MeshAllocatorSettings {
                slab_allocator_settings: SlabAllocatorSettings {
                    min_slab_size: min << 20,
                    max_slab_size: max << 20,
                    large_threshold: (max << 20).min(defaults.large_threshold),
                    ..defaults
                },
                ..default()
            });
        }
        if let (Some(after), Some(render)) =
            (std::env::var("FC3_MESH_CHECK").ok().and_then(|v| v.trim().parse::<f32>().ok()), app.get_sub_app_mut(RenderApp))
        {
            render.insert_resource(Sent { after, ..default() }).add_systems(
                Render,
                (note_sent, check_sent)
                    .chain()
                    .after(allocate_and_free_meshes)
                    .before(prepare_assets::<RenderMesh>)
                    .in_set(RenderSystems::PrepareAssets),
            );
        }
        if std::env::var("FC3_MESH_DEBUG").is_ok() {
            app.add_systems(Last, log_mesh_sources);
            let Some(render) = app.get_sub_app_mut(RenderApp) else { return };
            render.init_resource::<Stamp>().add_systems(
                Render,
                (stamp.before(allocate_and_free_meshes), log_slabs.after(allocate_and_free_meshes).before(prepare_assets::<RenderMesh>))
                    .in_set(RenderSystems::PrepareAssets),
            );
        }
    }
}

/// When the allocator's turn came, this frame.
#[derive(Resource, Default)]
struct Stamp(Option<std::time::Instant>);

fn stamp(mut stamp: ResMut<Stamp>) {
    stamp.0 = Some(std::time::Instant::now());
}

fn log_slabs(allocator: Res<MeshAllocator>, extracted: Res<ExtractedAssets<RenderMesh>>, stamp: Res<Stamp>, mut sizes: Local<HashMap<String, u64>>) {
    let ms = stamp.0.map_or(0.0, |s| s.elapsed().as_secs_f64() * 1000.0);
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    for (id, slab) in &allocator.slabs {
        let size = slab.buffer_size();
        let before = sizes.insert(id.to_string(), size);
        if before.is_some_and(|b| b != size) {
            info!("mesh slab {id} grew {:.1} -> {:.1} MB", mb(before.unwrap_or(0)), mb(size));
        }
    }
    let bytes: u64 =
        extracted.extracted.iter().map(|(_, m)| m.get_vertex_buffer_size() as u64 + m.get_index_buffer_bytes().map_or(0, |b| b.len() as u64)).sum();
    if bytes > 4 << 20 || ms > 3.0 {
        let biggest = extracted.extracted.iter().map(|(_, m)| m.get_vertex_buffer_size()).max().unwrap_or(0);
        info!(
            "{:.1} ms: {} meshes extracted ({:.1} MB, largest {:.1} MB), {} modified, {} removed; {} slabs, {:.0} MB in all",
            ms,
            extracted.extracted.len(),
            mb(bytes),
            mb(biggest as u64),
            extracted.modified.len(),
            extracted.removed.len(),
            allocator.slab_count(),
            mb(allocator.slabs_size())
        );
    }
}

/// FC3_MESH_DEBUG: where each frame's burst of new meshes comes from.
fn log_mesh_sources(mut events: MessageReader<AssetEvent<Mesh>>, server: Res<AssetServer>) {
    let mut by: HashMap<String, u32> = HashMap::new();
    let mut n = 0;
    for ev in events.read() {
        if let AssetEvent::Added { id } = ev {
            n += 1;
            let src =
                server.get_path(*id).map(|p| p.path().parent().map(|d| d.display().to_string()).unwrap_or_default()).unwrap_or_else(|| "(made in code)".into());
            *by.entry(src).or_default() += 1;
        }
    }
    if n >= 50 {
        let mut v: Vec<_> = by.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        info!("{n} meshes added: {:?}", &v[..v.len().min(6)]);
    }
}

/// FC3_MESH_CHECK: what each mesh's data was as it was sent, vertices then
/// indices: its bytes' hash, their count and an element's size.
#[derive(Resource, Default)]
struct Sent {
    after: f32,
    since: Option<std::time::Instant>,
    done: bool,
    meshes: HashMap<AssetId<Mesh>, [Option<(u64, usize, u64)>; 2]>,
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

fn note_sent(mut sent: ResMut<Sent>, extracted: Res<ExtractedAssets<RenderMesh>>) {
    if sent.done {
        return;
    }
    for id in &extracted.removed {
        sent.meshes.remove(id);
    }
    for (id, mesh) in &extracted.extracted {
        sent.since.get_or_insert_with(std::time::Instant::now);
        let vertices = mesh.create_packed_vertex_buffer_data();
        let indices = mesh.get_index_buffer_bytes().map(|b| {
            let size = if matches!(mesh.indices(), Some(bevy::mesh::Indices::U16(_))) { 2 } else { 4 };
            (hash_bytes(b), b.len(), size)
        });
        sent.meshes.insert(*id, [Some((hash_bytes(&vertices), vertices.len(), mesh.get_vertex_size())), indices]);
    }
}

fn check_sent(mut sent: ResMut<Sent>, allocator: Res<MeshAllocator>, device: Res<RenderDevice>, queue: Res<RenderQueue>, server: Res<AssetServer>) {
    if sent.done || sent.since.is_none_or(|s| s.elapsed().as_secs_f32() < sent.after) {
        return;
    }
    sent.done = true;
    // (What was written this frame is only queued: sent before the copies.)
    queue.submit([]);
    let mut read: HashMap<BufferId, Vec<u8>> = HashMap::new();
    let (mut whole, mut lost, mut zeroed) = (0, 0, 0);
    for (id, parts) in &sent.meshes {
        for (what, part) in ["vertices", "indices"].into_iter().zip(parts) {
            let Some((hash, len, size)) = *part else { continue };
            let slice = if what == "vertices" { allocator.mesh_vertex_slice(id) } else { allocator.mesh_index_slice(id) };
            let Some(slice) = slice else { continue };
            let bytes = read.entry(slice.buffer.id()).or_insert_with(|| read_back(&device, &queue, slice.buffer));
            let from = slice.range.start as usize * size as usize;
            let Some(there) = bytes.get(from..from + len) else { continue };
            if hash_bytes(there) == hash {
                whole += 1;
                continue;
            }
            lost += 1;
            let zeros = there.iter().filter(|b| **b == 0).count();
            zeroed += usize::from(zeros == len);
            if lost <= 40 {
                let name = server.get_path(*id).map_or("(made in code)".into(), |p| p.to_string());
                warn!("mesh check: {what} of {name} differ: {len} bytes at {from} of a {} MB buffer, {zeros} of them 0", bytes.len() >> 20);
            }
        }
    }
    info!("mesh check: {whole} parts as sent, {lost} not ({zeroed} all 0), in {} buffers", read.len());
}

/// A buffer's bytes, waited for (none if they can't be read).
fn read_back(device: &RenderDevice, queue: &RenderQueue, buffer: &Buffer) -> Vec<u8> {
    if !buffer.usage().contains(BufferUsages::COPY_SRC) {
        return Vec::new();
    }
    let size = buffer.size();
    let staging = device.create_buffer(&BufferDescriptor {
        label: Some("mesh check"),
        size,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor { label: Some("mesh check") });
    encoder.copy_buffer_to_buffer(buffer, 0, &staging, 0, size);
    queue.submit([encoder.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    let slice = staging.slice(..);
    device.map_buffer(&slice, MapMode::Read, move |r| {
        let _ = tx.send(r.is_ok());
    });
    if device.poll(PollType::wait_indefinitely()).is_err() || rx.recv() != Ok(true) {
        return Vec::new();
    }
    let bytes = slice.get_mapped_range().to_vec();
    staging.unmap();
    bytes
}
