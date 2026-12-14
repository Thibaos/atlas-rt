use std::path::{Path, PathBuf};

use anyhow::Context;
use glam::{IVec3, Vec4};

use super::progress::Progress;
use crate::world::{
    World,
    diff::snapshot::{MicroChunkSnapshot, emit_snapshots_reporting},
    generation::{self, GeneratedWorld, GenerationParams},
    material::{PhysicalMaterialTable, load_table},
    palette::get_effective_palette,
    rain::{self, Emitter},
    sand_ball,
    vox::open_bytes,
};

#[derive(Clone, Debug)]
pub enum WorldSource {
    File { path: PathBuf, name: String },
    Bytes { name: String, bytes: Vec<u8> },
    Unreadable { name: String, reason: String },
}

impl WorldSource {
    pub fn file(path: impl Into<PathBuf>, name: impl Into<String>) -> Self {
        Self::File {
            path: path.into(),
            name: name.into(),
        }
    }

    pub fn bytes(name: impl Into<String>, bytes: Vec<u8>) -> Self {
        Self::Bytes {
            name: name.into(),
            bytes,
        }
    }

    pub fn unreadable(name: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::Unreadable {
            name: name.into(),
            reason: reason.into(),
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::File { name, .. } | Self::Bytes { name, .. } | Self::Unreadable { name, .. } => {
                name
            }
        }
    }

    pub fn read(&self) -> Result<Vec<u8>, String> {
        match self {
            Self::File { path, .. } => std::fs::read(path).map_err(|error| error.to_string()),
            Self::Bytes { bytes, .. } => Ok(bytes.clone()),
            Self::Unreadable { reason, .. } => Err(reason.clone()),
        }
    }

    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::File { path, .. } => Some(path),
            Self::Bytes { .. } | Self::Unreadable { .. } => None,
        }
    }
}

#[derive(Debug)]
pub struct SuppliedWorld {
    pub world: World,
    pub snapshots: Vec<MicroChunkSnapshot>,
    pub palette: [Vec4; 256],
    pub materials: PhysicalMaterialTable,
    pub granular_cells: Option<Vec<IVec3>>,
    pub emitter: Option<Emitter>,
    pub clipped: usize,
}

pub fn load(
    source: &WorldSource,
    budget: usize,
    progress: &Progress,
) -> anyhow::Result<SuppliedWorld> {
    let name = source.name();

    let bytes = source
        .read()
        .map_err(|reason| anyhow::anyhow!("could not open {name}: {reason}"))?;

    progress.end_read();

    let voxel_data = open_bytes(&bytes).with_context(|| format!("could not parse {name}"))?;

    progress.end_parse();

    let palette = get_effective_palette(&voxel_data)
        .with_context(|| format!("could not build palette for {name}"))?;

    let materials = load_table(source.path());

    let (world, clipped) = super::build::load(&voxel_data, budget).map_err(|refused| {
        anyhow::anyhow!("the world needs {refused} cells, above the cell budget of {budget}")
    })?;

    progress.end_build();

    let snapshots = emit_snapshots_reporting(&world, Some(progress))
        .with_context(|| format!("could not emit {name}"))?;

    Ok(SuppliedWorld {
        world,
        snapshots,
        palette,
        materials,
        granular_cells: None,
        emitter: None,
        clipped,
    })
}

pub fn generate(params: GenerationParams, progress: &Progress) -> anyhow::Result<SuppliedWorld> {
    let built = generation::generate(progress, params).map_err(anyhow::Error::msg)?;

    assemble(progress, "the generated world", built)
}

pub fn sand_ball(progress: &Progress) -> anyhow::Result<SuppliedWorld> {
    let built = sand_ball::build(progress);

    assemble(progress, "the sand ball", built)
}

pub fn raining(progress: &Progress) -> anyhow::Result<SuppliedWorld> {
    let (built, emitter) = rain::build(progress);
    let mut supplied = assemble(progress, "the raining world", built)?;

    supplied.emitter = Some(emitter);

    Ok(supplied)
}

fn assemble(
    progress: &Progress,
    name: &str,
    built: GeneratedWorld,
) -> anyhow::Result<SuppliedWorld> {
    let GeneratedWorld {
        world,
        palette,
        materials,
        granular_cells,
    } = built;

    progress.end_build();

    let snapshots = emit_snapshots_reporting(&world, Some(progress))
        .with_context(|| format!("could not emit {name}"))?;

    Ok(SuppliedWorld {
        world,
        snapshots,
        palette,
        materials,
        granular_cells: Some(granular_cells),
        emitter: None,
        clipped: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_voxel_world() -> Vec<u8> {
        fn chunk(id: [u8; 4], content: &[u8], children: &[u8]) -> Vec<u8> {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&id);
            bytes.extend_from_slice(
                &i32::try_from(content.len())
                    .unwrap_or(i32::MAX)
                    .to_le_bytes(),
            );
            bytes.extend_from_slice(
                &i32::try_from(children.len())
                    .unwrap_or(i32::MAX)
                    .to_le_bytes(),
            );
            bytes.extend_from_slice(content);
            bytes.extend_from_slice(children);

            bytes
        }

        let size = chunk(*b"SIZE", &[1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0], &[]);
        let voxel = chunk(*b"XYZI", &[1, 0, 0, 0, 0, 0, 0, 7], &[]);
        let palette = chunk(*b"RGBA", &[0u8; 1024], &[]);
        let main = chunk(*b"MAIN", &[], &[size, voxel, palette].concat());

        let mut bytes = b"VOX ".to_vec();
        bytes.extend_from_slice(&150u32.to_le_bytes());
        bytes.extend_from_slice(&main);

        bytes
    }

    #[test]
    fn a_load_past_the_cell_budget_is_refused() {
        let budget = crate::world::budget::set_cell_budget(0);
        let source = WorldSource::bytes("in-memory world", one_voxel_world());
        let error = load(
            &source,
            crate::world::budget::cell_budget(),
            &Progress::load_path(),
        )
        .err()
        .unwrap_or_else(|| panic!("a load above the budget must be refused"));

        assert_eq!(
            format!("{error:#}"),
            "the world needs 1 cells, above the cell budget of 0"
        );

        drop(budget);
    }
}
