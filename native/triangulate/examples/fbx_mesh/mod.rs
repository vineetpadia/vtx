pub(super) mod loader;

#[cfg(feature = "desktop")]
pub mod appearance;

pub(super) type Triangle = [u32; 3];
#[cfg(feature = "desktop")]
type Point = [f32; 3];
pub(super) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) fn triangulate(mesh: &ufbx::Mesh, mut emit: impl FnMut(usize, Triangle)) -> Result<()> {
    let mut scratch = vec![0; mesh.max_face_triangles * 3];
    for (face_id, &face) in mesh.faces.iter().enumerate() {
        if face.num_indices < 3 { continue; }
        if face.num_indices == 3 {
            let begin = face.index_begin;
            emit(face_id, [begin, begin + 1, begin + 2]);
            continue;
        }
        let count = ufbx::triangulate_face(&mut scratch, mesh, face) as usize;
        if count == 0 { return Err("Could not triangulate an FBX polygon".into()); }
        for corners in scratch[..count * 3].chunks_exact(3) {
            emit(face_id, [corners[0], corners[1], corners[2]]);
        }
    }
    Ok(())
}
