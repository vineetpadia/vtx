//! 3D references: stackup, component models and the location of embedded files.
//! Nothing here opens a path or decodes a payload; that waits for the 3D view.
use super::{
    super::{Embedded, Model, Stackup},
    decoded, Expr, Fields, Reader,
};

fn triple(e: Expr<'_>, default: f64) -> [f64; 3] {
    let xyz = e.field("xyz");
    let mut n = xyz
        .words()
        .map(|w| w.parse::<f64>().ok().filter(|v| v.is_finite()));
    [(); 3].map(|()| n.next().flatten().unwrap_or(default))
}

pub(super) fn models(f: Fields<'_, '_>) -> Vec<Model> {
    f.0.iter()
        .filter(|e| e.key == "model")
        .filter_map(|e| {
            let path = decoded(e.words().next()?).into_owned();
            let list: Vec<_> = e.entries().collect();
            let fields = Fields(&list);
            // KiCad 5 wrote (at ...) in inches; later versions use offset in mm.
            let mut offset = triple(fields.get("offset"), 0.);
            if !fields.get("offset").present() && fields.get("at").present() {
                offset = triple(fields.get("at"), 0.).map(|v| v * 25.4);
            }
            (!path.is_empty()).then(|| Model {
                path,
                offset,
                scale: triple(fields.get("scale"), 1.),
                rotate: triple(fields.get("rotate"), 0.),
                hidden: fields.flag("hide"),
            })
        })
        .collect()
}

impl Reader<'_> {
    pub(super) fn stackup(&mut self, e: Expr<'_>) {
        for layer in e.entries().filter(|e| e.key == "layer") {
            // Sublayers of one dielectric repeat (thickness ...) after a bare
            // `addsublayer` word. The physical thickness is their sum.
            let thickness = layer
                .entries()
                .filter(|e| e.key == "thickness")
                .filter_map(Expr::nm)
                .filter(|&t| t > 0)
                .sum();
            self.board.stackup.push(Stackup {
                name: decoded(layer.words().next().unwrap_or_default()).into_owned(),
                kind: decoded(layer.field("type").words().next().unwrap_or_default()).into_owned(),
                thickness,
                color: decoded(layer.field("color").words().next().unwrap_or_default())
                    .into_owned(),
            });
        }
    }

    pub(super) fn embedded(&mut self, e: Expr<'_>) {
        for file in e.entries().filter(|e| e.key == "file") {
            let list: Vec<_> = file.entries().collect();
            let fields = Fields(&list);
            let raw = fields.get("data").raw().trim_ascii();
            let Some(data) = raw.strip_prefix('|').and_then(|s| s.strip_suffix('|')) else {
                continue; // footprints often name a file stored once at board level
            };
            let start = data.as_ptr() as usize - self.source;
            self.board.embedded.push(Embedded {
                name: decoded(fields.get("name").words().next().unwrap_or_default()).into_owned(),
                data: start..start + data.len(),
            });
        }
    }
}
