//! CPU-only spatial, source-identity and review queries. No comparison
//! geometry or externally supplied memberships outlive the request.
use super::*;

fn filter(b: &Board, opts: &Options) -> Result<(Option<usize>, Option<usize>)> {
    let layer = opts
        .get("--layer")
        .map(|s| query::resolve("layer", s, b.layers.iter().map(String::as_str).enumerate()))
        .transpose()?;
    let net = opts
        .get("--net")
        .map(|s| {
            query::resolve(
                "net",
                s,
                b.nets.iter().map(String::as_str).enumerate().skip(1),
            )
        })
        .transpose()?;
    Ok((layer, net))
}

fn page<T>(v: &mut Value, opts: &Options, rows: &[T], row: impl Fn(&T) -> Value) -> Result<()> {
    let offset = opts.get("--offset").unwrap_or("0").parse::<usize>()?;
    let limit = opts.limit(40)?;
    let list: Vec<_> = rows.iter().skip(offset).take(limit).map(row).collect();
    v["matched"] = rows.len().into();
    v["offset"] = offset.into();
    v["returned"] = list.len().into();
    v["truncated"] = (offset.saturating_add(list.len()) < rows.len()).into();
    v["list"] = Value::Array(list);
    Ok(())
}

pub(super) fn islands(
    b: &Board,
    index: &Index,
    opts: &Options,
    net: Option<usize>,
) -> Result<review::Islands> {
    let path = opts
        .get("--connectivity")
        .ok_or("Expected --connectivity FILE.json")?;
    let number = opts.get("--island").map(str::parse::<usize>).transpose()?;
    Ok(review::islands(b, index, Path::new(path), net, number)?)
}
fn group(b: &Board, g: &review::Island) -> Value {
    json!({"net":b.nets[g.net],"island":g.number,"rgb":review::rgb(g.color),"objects":g.objects.len()})
}
pub(super) fn legend(b: &Board, sets: &review::Islands) -> Value {
    json!({"source":"external memberships only", "groups":sets.groups.iter().map(|g|group(b,g)).collect::<Vec<_>>()})
}

impl Pcb {
    pub(super) fn inspect(&mut self, command: &str, args: &[String]) -> Result<Value> {
        let mut allowed = vec!["--offset", "--limit"];
        match command {
            "near" => allowed.extend(["--at", "--radius", "--layer", "--net"]),
            "locate" => allowed.push("--uuid"),
            "islands" => allowed.extend(["--connectivity", "--net", "--island"]),
            "compare" => allowed.extend(["--before", "--net", "--layer"]),
            _ => unreachable!(),
        }
        let opts = Options::parse_with(command, args, &allowed, false)?;
        if command == "compare" {
            return self.comparison(command, &opts);
        }
        let b = &self.board;
        let (layer, net) = filter(b, &opts)?;
        if self.index.is_none() {
            self.index = Some(Index::build(b, &AtomicBool::new(false))?);
        }
        let index = self.index.as_ref().unwrap();
        let mut v = self.summary(command);
        v["unit"] = "mm".into();
        match command {
            "near" => {
                let at = opts.get("--at").ok_or("near requires --at X,Y in mm")?;
                if opts.0["--at"].len() != 1 {
                    return Err("near takes one --at X,Y".into());
                }
                let circle = review::Circle::parse(
                    at,
                    opts.get("--radius").ok_or("near requires --radius MM")?,
                )?;
                let hits = index.near(b, circle.at, circle.radius, layer, net);
                v["center_mm"] = json!(circle.at.map(|n| n as f64 / MM));
                v["radius_mm"] = json!(circle.radius as f64 / MM);
                page(&mut v, &opts, &hits, |&(i, d)| {
                    let mut row = query::object(b, index, i);
                    row["distance_mm"] = json!(d);
                    row
                })?;
            }
            "locate" => {
                let uuid = opts.get("--uuid").ok_or("locate requires --uuid ID")?;
                let found = review::locate(b, index, uuid)?;
                v["uuid"] = uuid.into();
                v["bounds_mm"] = json!(found.bounds.map(|n| n as f64 / MM));
                if let Some(i) = found.component {
                    let c = &b.components[i];
                    v["footprint"] = json!({"ref":c.reference,"at_mm":c.at.map(|n|n as f64/MM),"layer":b.layers[c.layer],"component_id":i+1});
                }
                page(&mut v, &opts, &found.ids, |&i| query::object(b, index, i))?;
            }
            "islands" => {
                let sets = islands(b, index, &opts, net)?;
                v["source"] = "External memberships only; unlisted copper is unclassified".into();
                page(&mut v, &opts, &sets.groups, |g| {
                    let mut row = group(b, g);
                    row["members"] = json!(g.objects.iter().map(|&i| {
                        let o = &b.objects[i];
                        json!({"object_id":i+1,"uuid":o.uuid,"ref":o.component.map(|j| &b.components[j].reference),"pad":o.contact.as_ref().map(|p| &p.number),"contour":o.contour,"layers":o.layers.iter().map(|&l|&b.layers[l]).collect::<Vec<_>>()})
                    }).collect::<Vec<_>>());
                    row
                })?;
            }
            _ => unreachable!(),
        }
        Ok(v)
    }

    pub(super) fn comparison(&self, command: &str, opts: &Options) -> Result<Value> {
        let path = opts
            .get("--before")
            .ok_or("compare requires --before OLD.kicad_pcb")?;
        let cancel = AtomicBool::new(false);
        let mut diff = review::compare(&self.board, Path::new(path), &cancel)?;
        let (layer, net) = filter(&diff.board, opts)?;
        if layer.is_some_and(|l| !diff.board.layers[l].ends_with(".Cu")) {
            return Err("Comparison requires a copper layer".into());
        }
        diff.restrict(layer, net);
        let counts = diff.counts();
        let review::Comparison {
            board,
            changes,
            marks,
            unchanged,
        } = diff;
        let summary = json!({"before":path,"added":counts[0],"removed":counts[1],"changed":counts[2],"unchanged_board":unchanged,
            "rgb":{"added":review::rgb(review::ADDED),"removed":review::rgb(review::REMOVED),"changed":review::rgb(review::CHANGED),"previous":review::rgb(review::PREVIOUS)}});
        if command != "compare" {
            let mut transient = Pcb {
                board,
                path: self.path.clone(),
                index: None,
                gpu: None,
                bytes: self.bytes,
                read_ms: self.read_ms,
                parse_ms: self.parse_ms,
            };
            let mut v = transient.view_with(command, opts, Some(marks))?;
            v["comparison"] = summary;
            return Ok(v);
        }
        let mut v = self.summary(command);
        v["warnings"] = json!(board.warnings);
        v["comparison"] = summary;
        v["unit"] = "mm".into();
        let index = Index::build(&board, &cancel)?;
        let describe = |i| query::object(&board, &index, i);
        page(
            &mut v,
            opts,
            &changes,
            |c| json!({"status":c.status(),"before":c.before.map(describe),"after":c.after.map(describe)}),
        )?;
        Ok(v)
    }
}
