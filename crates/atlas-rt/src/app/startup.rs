use std::sync::{Arc, RwLock};

use glam::Vec4;

use atlas_rt::{
    sim::PlayerProfile,
    world::{
        World,
        budget::cell_budget,
        diff::batch::TrackedCoords,
        load::{
            progress::Progress,
            supply::{self, SuppliedWorld, WorldSource},
        },
    },
};

use crate::app::{launch::WorldRequest, sim_host::Handover};

pub struct Startup {
    pub world: Arc<RwLock<World>>,
    pub palette: [Vec4; 256],
    pub profile: PlayerProfile,
    pub handover: Handover,
}

pub fn supply_world(request: &WorldRequest) -> anyhow::Result<Startup> {
    let SuppliedWorld {
        world,
        snapshots,
        palette,
        materials,
        granular_cells,
        emitter,
        ..
    } = match request {
        WorldRequest::Load(world_path) => {
            let source =
                WorldSource::file(format!("crates/atlas-rt/assets/{world_path}"), world_path);

            supply::load(&source, cell_budget(), &Progress::load_path())?
        }
        WorldRequest::Generate(params) => supply::generate(*params, &Progress::generate_path())?,
        WorldRequest::SandBall => supply::sand_ball(&Progress::generate_path())?,
        WorldRequest::Raining => supply::raining(&Progress::generate_path())?,
    };

    let tracked: TrackedCoords = snapshots
        .iter()
        .filter(|snapshot| snapshot.occupied_count() > 0)
        .map(|snapshot| snapshot.global_coords)
        .collect();

    Ok(Startup {
        world: Arc::new(RwLock::new(world)),
        palette,
        profile: PlayerProfile::default(),
        handover: Handover {
            snapshots,
            tracked,
            materials,
            granular_cells,
            emitter,
        },
    })
}
