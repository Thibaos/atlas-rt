pub mod view;

use godot::init::{ExtensionLibrary, gdextension};

struct AtlasExtension;

#[gdextension]
unsafe impl ExtensionLibrary for AtlasExtension {}
