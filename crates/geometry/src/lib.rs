//! Boolean (CSG) previews. Native: manifold (C++). wasm32: manifold-csg-sys builds C++ and has
//! no wasm32-unknown-unknown toolchain here, so the functions report a clear error and callers
//! fall back to the raw (non-boolean) mesh. See docs/WEB-PORT.md.
#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(not(target_arch = "wasm32"))]
pub use native::*;

#[cfg(target_arch = "wasm32")]
mod web {
    use anyhow::{Result, bail};
    use project::TriangleSoup as Mesh;
    use project::{Object, Project};

    const MSG: &str = "boolean operations are not available in the browser build";

    pub fn plate_preview(_project: &Project, _plate: Option<u32>) -> Result<Mesh> {
        bail!(MSG)
    }
    pub fn object_preview(_object: &Object) -> Result<Mesh> {
        bail!(MSG)
    }
    pub fn split_object_by_plane(_object: &Object, _normal: [f64; 3], _offset: f64) -> Result<(Mesh, Mesh)> {
        bail!(MSG)
    }
}
#[cfg(target_arch = "wasm32")]
pub use web::*;
