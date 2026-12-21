use nalgebra_glm::DVec3;
use step::step_file::StepFile;
use triangulate::triangulate::triangulate;

#[test]
fn vertex_loop_sphere_is_closed_and_respects_face_sense() {
    for (sense, sign) in [("T", 1.0), ("F", -1.0)] {
        let data = format!(
            "DATA;
            #1 = MANIFOLD_SOLID_BREP('',#2);
            #2 = CLOSED_SHELL('',(#3));
            #3 = ADVANCED_FACE('',(#4),#8,.{sense}.);
            #4 = FACE_BOUND('',#5,.T.);
            #5 = VERTEX_LOOP('',#6);
            #6 = VERTEX_POINT('',#7);
            #7 = CARTESIAN_POINT('',(1.,2.,5.));
            #8 = SPHERICAL_SURFACE('',#9,2.);
            #9 = AXIS2_PLACEMENT_3D('',#10,#11,#12);
            #10 = CARTESIAN_POINT('',(1.,2.,3.));
            #11 = DIRECTION('',(0.,0.,1.));
            #12 = DIRECTION('',(1.,0.,0.));
            ENDSEC;"
        );
        let flat = StepFile::strip_flatten(data.as_bytes());
        let (mesh, stats) = triangulate(&StepFile::parse(&flat));
        assert_eq!(stats.num_errors + stats.num_panics, 0);
        assert_eq!(mesh.bodies.len(), 1);
        assert!(!mesh.triangles.is_empty());
        let center = DVec3::new(1., 2., 3.);
        for v in &mesh.verts {
            assert!(((v.pos - center).norm() - 2.).abs() < 1e-10);
        }
        let mut edges = std::collections::HashSet::new();
        for t in &mesh.triangles {
            let [a, b, c] = std::array::from_fn(|i| mesh.verts[t.verts[i] as usize].pos);
            assert!((b - a).cross(&(c - a)).dot(&(a - center)) * sign > 0.);
            for i in 0..3 {
                assert!(edges.insert((t.verts[i], t.verts[(i + 1) % 3])));
            }
        }
        assert!(edges.iter().all(|&(a, b)| edges.contains(&(b, a))));
    }
}
