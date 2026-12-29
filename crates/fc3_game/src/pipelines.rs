//! How many render pipelines are still compiling. They compile in the
//! background, and what draws with one isn't drawn until it is in. The
//! loading screen and the tests' screenshots wait for the count to reach
//! nothing, a safeguard for a machine that compiles them slowly: with the
//! driver's shader cache warm they are all in before the world has streamed.
//! `FC3_PIPELINE_DEBUG` logs the count each second while there are any.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use bevy::prelude::*;
use bevy::render::render_resource::{CachedPipelineState, PipelineCache};
use bevy::render::{Render, RenderApp, RenderSystems};

/// The count, shared by the render world, which keeps it, and the main one.
#[derive(Resource, Clone, Default)]
pub struct CompilingPipelines(Arc<AtomicUsize>);

impl CompilingPipelines {
    pub fn count(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }
}

pub struct PipelinesPlugin;

impl Plugin for PipelinesPlugin {
    fn build(&self, app: &mut App) {
        let shared = CompilingPipelines::default();
        app.insert_resource(shared.clone());
        if std::env::var_os("FC3_PIPELINE_DEBUG").is_some() {
            app.add_systems(Update, log_compiling);
        }
        let Some(render_app) = app.get_sub_app_mut(RenderApp) else { return };
        render_app.insert_resource(shared).add_systems(Render, count_compiling.in_set(RenderSystems::Cleanup));
    }
}

/// Whether a pipeline is on its way. (One that failed isn't, though the
/// cache keeps trying one whose shader hasn't loaded, which may never.)
fn compiling(state: &CachedPipelineState) -> bool {
    matches!(state, CachedPipelineState::Queued | CachedPipelineState::Creating(_))
}

fn count_compiling(cache: Res<PipelineCache>, shared: Res<CompilingPipelines>) {
    // (Nothing waiting, the usual: no need to go through them all.)
    let n = if cache.waiting_pipelines().next().is_none() { 0 } else { cache.pipelines().filter(|p| compiling(&p.state)).count() };
    shared.0.store(n, Ordering::Relaxed);
}

fn log_compiling(time: Res<Time<Real>>, compiling: Res<CompilingPipelines>, mut next: Local<f32>, mut were: Local<bool>) {
    let (now, n) = (time.elapsed_secs(), compiling.count());
    if n > 0 && now >= *next {
        *next = now + 1.0;
        *were = true;
        info!("pipelines: {n} compiling at {now:.1} s");
    } else if n == 0 && std::mem::take(&mut *were) {
        info!("pipelines: all in at {now:.1} s");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One queued counts; one the cache gave up on doesn't.
    #[test]
    fn only_pipelines_on_their_way_count() {
        assert!(compiling(&CachedPipelineState::Queued));
        let failed = bevy::shader::ShaderCacheError::ShaderNotLoaded(AssetId::default());
        assert!(!compiling(&CachedPipelineState::Err(failed)));
    }
}
