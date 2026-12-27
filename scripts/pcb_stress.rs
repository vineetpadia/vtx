//! Generate the deterministic, track-heavy stress inputs from docs/PCB.md.
//! This is a development fixture generator, not a KiCad editor or router.
//! It only creates new files; it refuses to overwrite an existing path.
use std::{
    fs::File,
    io::{self, BufWriter, Write},
    path::PathBuf,
};

fn main() -> io::Result<()> {
    let dir = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .expect("Usage: pcb-stress OUTPUT_DIR"),
    );
    std::fs::create_dir_all(&dir)?;
    for mb in [10, 50, 200] {
        let path = dir.join(format!("stress-{mb}.kicad_pcb"));
        let mut out = BufWriter::new(File::create_new(&path)?);
        let header =
            "(kicad_pcb (version 20241229) (generator vtx_benchmark) (general (thickness 1.6)) \
                      (layers (0 F.Cu signal) (4 In1.Cu signal) (6 In2.Cu signal) (2 B.Cu signal)) \
                      (net 1 GND) (net 2 VBUS) (footprint Stress (layer F.Cu) (at 1 1) \
                      (property Reference U1) (pad 1 smd rect (at 0 0) (size 0.1 0.1) \
                      (layers F.Cu) (net 1 GND)))\n";
        out.write_all(header.as_bytes())?;
        let mut bytes = header.len();
        for i in 0usize.. {
            let x = (i % 1024) as f32 * 0.2;
            let y = (i / 1024) as f32 * 0.2;
            let layer = ["F.Cu", "In1.Cu", "In2.Cu", "B.Cu"][i % 4];
            let net = (i / 4) % 2 + 1;
            let line = format!(
                " (segment (start {x:.3} {y:.3}) (end {:.3} {:.3}) (width 0.08) \
                 (layer \"{layer}\") (net {net}) (uuid 00000000-0000-4000-8000-{i:012}))\n",
                x + 0.12,
                y + 0.08
            );
            out.write_all(line.as_bytes())?;
            bytes += line.len();
            if bytes >= mb * 1_000_000 {
                out.write_all(b")\n")?;
                out.flush()?;
                println!("{}: {} tracks", path.display(), i + 1);
                break;
            }
        }
    }
    Ok(())
}
