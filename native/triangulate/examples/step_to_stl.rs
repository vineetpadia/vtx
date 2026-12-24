use clap::{Arg, App};

use triangulate::triangulate::triangulate_step;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::init();

    let matches = App::new("step_to_stl2")
        .author("Matt Keeter <matt@formlabs.com>")
        .about("Converts a STEP file to a stl file")
        .arg(Arg::with_name("output")
            .short("o")
            .long("out")
            .help("stl file to target")
            .takes_value(true)
            .required(true))
        .arg(Arg::with_name("input")
            .takes_value(true)
            .required(true))
        .get_matches();
    let input = matches.value_of("input")
        .expect("Could not get input file");

    let start = std::time::Instant::now();
    let data = std::fs::read(input)?;
    let read = start.elapsed();
    let result = triangulate_step(data);
    let [flatten, parse, mesh] = result.phases;
    println!("Loaded + parsed in {:?}", read + flatten + parse);
    println!("Triangulated in {:?}", mesh);

    if let Some(o) = matches.value_of("output") {
        result.mesh.save_stl(o)?;
    }

    Ok(())
}
