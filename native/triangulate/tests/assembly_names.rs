use step::step_file::StepFile;
use triangulate::triangulate::triangulate;

/// Two placements of a subassembly holding one part, plus the part's own body label.
#[test]
fn placed_bodies_are_named_by_their_product_path() {
    let sphere = "#1=MANIFOLD_SOLID_BREP('Body1',#2);#2=CLOSED_SHELL('',(#3));#3=ADVANCED_FACE('',(#4),#8,.T.);
        #4=FACE_BOUND('',#5,.T.);#5=VERTEX_LOOP('',#6);#6=VERTEX_POINT('',#7);#7=CARTESIAN_POINT('',(0.,0.,2.));
        #8=SPHERICAL_SURFACE('',#9,2.);#9=AXIS2_PLACEMENT_3D('',#10,#11,#12);#10=CARTESIAN_POINT('',(0.,0.,0.));
        #11=DIRECTION('',(0.,0.,1.));#12=DIRECTION('',(1.,0.,0.));
        #13=CARTESIAN_POINT('',(9.,0.,0.));#14=AXIS2_PLACEMENT_3D('',#13,#11,#12);
        #15=ITEM_DEFINED_TRANSFORMATION('','',#9,#9);#16=ITEM_DEFINED_TRANSFORMATION('','',#9,#14);
        #20=SHAPE_REPRESENTATION('',(#9),#90);#21=SHAPE_REPRESENTATION('',(#9),#90);
        #22=ADVANCED_BREP_SHAPE_REPRESENTATION('',(#1),#90);";
    let mut data = format!("DATA;{sphere}");
    // relationship, child, parent, transform, usage, product definition
    for (r, child, parent, transform, definition) in [(30, 21, 20, 15, 61), (31, 21, 20, 16, 61), (32, 22, 21, 15, 62)] {
        let (shape, usage, context) = (r + 10, r + 20, r + 70);
        data += &format!(
            "#{r}=(REPRESENTATION_RELATIONSHIP('','',#{child},#{parent})REPRESENTATION_RELATIONSHIP_WITH_TRANSFORMATION(#{transform})SHAPE_REPRESENTATION_RELATIONSHIP());
            #{context}=CONTEXT_DEPENDENT_SHAPE_REPRESENTATION(#{r},#{shape});
            #{shape}=PRODUCT_DEFINITION_SHAPE('',$,#{usage});
            #{usage}=NEXT_ASSEMBLY_USAGE_OCCURRENCE('1','NAUO1','',#60,#{definition},$);"
        );
    }
    data += "#61=PRODUCT_DEFINITION('','',#71,#91);#62=PRODUCT_DEFINITION('','',#72,#91);
        #71=PRODUCT_DEFINITION_FORMATION('',$,#81);#72=PRODUCT_DEFINITION_FORMATION('',$,#82);
        #81=PRODUCT('Drive','Drive',$,(#92));#82=PRODUCT('Bolt M3/8','Bolt M3/8',$,(#92));ENDSEC;";
    let flat = StepFile::strip_flatten(data.as_bytes());
    let (mesh, _) = triangulate(&StepFile::parse(&flat));
    let mut names: Vec<_> = mesh.bodies.iter().map(|b| b.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["Drive (1)/Bolt M3∕8", "Drive (2)/Bolt M3∕8"]);
}
