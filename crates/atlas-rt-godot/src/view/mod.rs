pub mod api;
pub mod internal;

use godot::prelude::*;

const REJECT: &str = "atlas_rt: rejected input: ";
const ATLAS_MODE_UNIFORM: &str = "mode";
const ATLAS_FRAME_UNIFORM: &str = "atlas_frame";

#[must_use]
pub fn camera_view(origin: Vector3, basis: Basis) -> glam::Mat4 {
    let [row_0, row_1, row_2] = basis.rows;

    let axes = [
        glam::Vec3::new(row_0.x, row_1.x, row_2.x),
        glam::Vec3::new(row_0.y, row_1.y, row_2.y),
        -glam::Vec3::new(row_0.z, row_1.z, row_2.z),
    ];

    atlas_rt::render::camera::camera_view(
        glam::Vec3::new(origin.x, origin.y, origin.z),
        atlas_rt::render::camera::mirror_right(axes),
    )
}
