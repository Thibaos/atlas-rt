use glam::Vec4;

use super::material::{PhysicalMaterial, PhysicalMaterialTable, Rule};

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Material {
    Bedrock = 0,
    Stone = 1,
    Dirt = 2,
    Grass = 3,
    Sand = 4,
}

impl Material {
    pub const ALL: [Self; Self::COUNT] = [
        Self::Bedrock,
        Self::Stone,
        Self::Dirt,
        Self::Grass,
        Self::Sand,
    ];
    pub const COUNT: usize = 5;

    #[allow(clippy::new_without_default)]
    pub const fn new() -> Self {
        Self::Bedrock
    }

    pub const fn index(self) -> u8 {
        self as u8
    }

    pub const fn color(self) -> Vec4 {
        match self {
            Self::Bedrock => color(52, 52, 56),
            Self::Stone => color(128, 128, 128),
            Self::Dirt => color(110, 76, 48),
            Self::Grass => color(72, 140, 56),
            Self::Sand => color(198, 178, 116),
        }
    }

    pub const fn physical(self) -> PhysicalMaterial {
        match self {
            Self::Sand => PhysicalMaterial {
                rule: Rule::FallingGranular,
                solid: true,
            },
            Self::Bedrock | Self::Stone | Self::Dirt | Self::Grass => PhysicalMaterial {
                rule: Rule::Solid,
                solid: true,
            },
        }
    }

    pub fn palette(self) -> [Vec4; 256] {
        let mut palette = [Vec4::ZERO; 256];

        for material in Self::ALL {
            palette[usize::from(material.index())] = material.color();
        }

        palette
    }

    pub fn materials(self) -> PhysicalMaterialTable {
        let mut table = PhysicalMaterialTable::default();

        for material in Self::ALL {
            table.set(material.index(), material.physical());
        }

        table
    }
}

const fn color(r: u8, g: u8, b: u8) -> Vec4 {
    Vec4::new(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0)
}

pub type Vocabulary = Material;

#[cfg(test)]
mod tests {
    use super::*;

    fn vocabulary() -> Vocabulary {
        Vocabulary::new()
    }

    fn unnamed() -> Vec<u8> {
        let named = Material::ALL.map(Material::index);

        (0..=u8::MAX)
            .filter(|entry| !named.contains(entry))
            .collect()
    }

    #[test]
    fn every_named_material_paints_an_opaque_colour() {
        let palette = vocabulary().palette();

        for material in Material::ALL {
            let Some(color) = palette.get(usize::from(material.index())) else {
                panic!("material {material:?} is inside the Palette");
            };

            assert!(
                color.w > 0.0,
                "material {material:?} must paint, not stay transparent"
            );
        }
    }

    #[test]
    fn unused_palette_entries_stay_zero() {
        let palette = vocabulary().palette();

        for entry in unnamed() {
            let Some(color) = palette.get(usize::from(entry)) else {
                panic!("entry {entry} is inside the Palette");
            };

            assert!(
                *color == Vec4::ZERO,
                "unused entry {entry} must stay zero, found {color:?}"
            );
        }
    }

    #[test]
    fn each_material_carries_its_rule_and_solidity_through_the_table() {
        let materials = vocabulary().materials();

        for material in Material::ALL {
            assert_eq!(
                materials.get(material.index()),
                material.physical(),
                "material {material:?} does not carry its own rule and solidity"
            );
            assert!(
                materials.get(material.index()).solid,
                "material {material:?} blocks the player"
            );
        }

        assert_eq!(
            materials.get(Material::Sand.index()).rule,
            Rule::FallingGranular,
            "Sand settles, so the table is not the built-in default"
        );
    }

    #[test]
    fn unused_table_entries_keep_the_built_in_default() {
        let materials = vocabulary().materials();
        let default = PhysicalMaterialTable::default();

        for entry in unnamed() {
            assert_eq!(
                materials.get(entry),
                default.get(entry),
                "unused entry {entry} must keep the built-in default"
            );
        }
    }

    #[test]
    fn the_discriminants_are_the_distinct_contiguous_indices() {
        assert_eq!(Material::ALL.len(), Material::COUNT);

        let mut indices: Vec<u8> = Material::ALL.map(Material::index).into();

        indices.sort_unstable();

        let contiguous: Vec<u8> = (0..Material::COUNT)
            .map(|index| u8::try_from(index).unwrap_or(u8::MAX))
            .collect();

        assert_eq!(indices, contiguous);
    }
}
