use memchr::{memchr, memchr2, memchr_iter};
use log::warn;

#[cfg(feature = "rayon")]
use rayon::prelude::*;

use crate::{
    ap214::Entity,
    id::Id,
    parse::{decode_entity, split_entity_decl},
};

#[derive(Debug)]
pub struct StepFile<'a>(pub Vec<Entity<'a>>);
impl<'a> StepFile<'a> {
    /// Parses a STEP file from a raw array of bytes
    /// `data` must be preprocessed by [`strip_flatten`] first
    pub fn parse(data: &'a [u8]) -> Self {
        let profile = std::env::var_os("STEPFLASH_PROFILE").map(|_| std::time::Instant::now());
        let blocks = Self::into_blocks(&data);
        let data_start = blocks.iter()
            .position(|b| b == b"DATA;")
            .unwrap_or(0) + 1;
        let data_end = blocks.iter()
            .skip(data_start)
            .position(|b| b == b"ENDSEC;")
            .unwrap_or(0) + data_start;
        let block_time = profile.map(|start| start.elapsed());

        // Index the borrowed input before decoding. Ordered collection then
        // writes each large Entity directly into its final slot.
        let declarations = &blocks[data_start..data_end];
        let mut indexed = Vec::with_capacity(declarations.len() + 1);
        indexed.push(None);
        for &block in declarations {
            match split_entity_decl(block) {
                Ok((body, id)) => {
                    if id.0 >= indexed.len() {
                        indexed.resize(id.0 + 1, None);
                    }
                    indexed[id.0] = Some(body);
                }
                Err(error) => warn!("Failed to read declaration ID: {:?}", error),
            }
        }
        let index_time = profile.map(|start| start.elapsed());

        #[cfg(feature = "rayon")]
        let slots = indexed.into_par_iter();
        #[cfg(not(feature = "rayon"))]
        let slots = indexed.into_iter();

        let out: Vec<_> = slots.enumerate().map(|(id, body)| {
            match body {
                None => Entity::_EmptySlot,
                Some(body) => match decode_entity(body) {
                    Ok((_, entity)) => entity,
                    Err(error) => {
                        warn!("Failed to parse #{}{}: {:?}", id, body, error);
                        Entity::_FailedToParse
                    }
                },
            }
        }).collect();

        if let (Some(start), Some(blocks), Some(indexed)) = (profile, block_time, index_time) {
            eprintln!(
                "STEP parse: blocks={:.2} ms, index={:.2} ms, decode={:.2} ms, slots={}, entity_size={} bytes",
                blocks.as_secs_f64() * 1000.0,
                (indexed - blocks).as_secs_f64() * 1000.0,
                (start.elapsed() - indexed).as_secs_f64() * 1000.0,
                out.len(), std::mem::size_of::<Entity>(),
            );
        }
        Self(out)
    }

    /// Flattens a STEP file, removing comments and whitespace
    pub fn strip_flatten(data: &[u8]) -> Vec<u8> {
        // Files without slashes need no comment handling. Compact independent
        // blocks concurrently and concatenate in file order.
        #[cfg(feature = "rayon")]
        if data.len() >= 2 * 1024 * 1024 && memchr(b'/', data).is_none() {
            let chunks: Vec<Vec<u8>> = data.par_chunks(1024 * 1024)
                .map(|chunk| {
                    let mut compact = vec![0; chunk.len()];
                    let mut len = 0;
                    for &byte in chunk {
                        compact[len] = byte;
                        len += usize::from(!byte.is_ascii_whitespace());
                    }
                    compact.truncate(len);
                    compact
                })
                .collect();
                return repair_legacy_text(chunks.concat());
        }

        let mut out = Vec::with_capacity(data.len());
        let mut i = 0;
        while i < data.len() {
            match data[i] {
                b'/' => if i + 1 < data.len() && data[i + 1] == b'*' {
                    for j in memchr_iter(b'/', &data[i + 2..]) {
                        if data[i + j + 1] == b'*' {
                            i += j + 2;
                            break;
                        }
                    }
                }
                // TODO: don't skip whitespace inside of strings
                c if c.is_ascii_whitespace() => (),
                c => out.push(c),
            }
            i += 1;
        }
        repair_legacy_text(out)
    }

    /// Splits a STEP file into individual blocks.  The input must be pre-processed
    /// by [`strip_flatten`] beforehand.
    fn into_blocks(data: &[u8]) -> Vec<&[u8]> {
        let mut blocks = Vec::new();
        let mut i = 0;
        let mut start = 0;
        while i < data.len() {
            let Some(next) = memchr2(b'\'', b';', &data[i..]) else {
                break;
            };
            match data[i + next] {
                // Skip over quoted blocks
                b'\'' => {
                    let content = i + next + 1;
                    let Some(close) = memchr(b'\'', &data[content..]) else {
                        break;
                    };
                    i = content + close + 1;
                }
                b';' => {
                    blocks.push(&data[start..=(i + next)]);

                    i += next + 1; // Skip the semicolon
                    start = i;
                },
                _ => unreachable!(),
            }
        }
        blocks
    }

    /// The length unit a STEP file declares, in meters. Units are usually
    /// complex instances such as `( LENGTH_UNIT() NAMED_UNIT(*) SI_UNIT(.MILLI.,
    /// .METRE.) )`, which the entity parser does not map. Returns `None` when no
    /// unit is declared or when declarations disagree; measurements then ask.
    pub fn length_unit(data: &[u8]) -> Option<f64> {
        let mut found: Option<f64> = None;
        for at in memchr::memmem::find_iter(data, b"LENGTH_UNIT") {
            let after = &data[at + b"LENGTH_UNIT".len()..];
            if after.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'(') {
                continue;
            }
            let start = data[..at].iter().rposition(|&b| b == b'=' || b == b';').map_or(0, |i| i + 1);
            let end = data[at..].iter().position(|&b| b == b';').map_or(data.len(), |i| at + i);
            let entity: Vec<u8> = data[start..end].iter().copied().filter(|b| !b.is_ascii_whitespace()).collect();
            let entity = String::from_utf8_lossy(&entity).to_ascii_uppercase();
            let meters = if let Some(rest) = entity.split("CONVERSION_BASED_UNIT('").nth(1) {
                match rest.split('\'').next().unwrap_or("") {
                    "INCH" | "INCHES" => 0.0254,
                    "FOOT" | "FEET" => 0.3048,
                    "MILLIMETRE" | "MILLIMETER" | "MM" => 0.001,
                    "CENTIMETRE" | "CENTIMETER" | "CM" => 0.01,
                    "METRE" | "METER" | "M" => 1.,
                    _ => continue,
                }
            } else if let Some(rest) = entity.split("SI_UNIT(").nth(1) {
                let mut args = rest.split(&[',', ')'][..]);
                let prefix = args.next().unwrap_or("");
                if args.next() != Some(".METRE.") {
                    continue;
                }
                match prefix {
                    "$" | "" => 1.,
                    ".KILO." => 1e3,
                    ".DECI." => 1e-1,
                    ".CENTI." => 1e-2,
                    ".MILLI." => 1e-3,
                    ".MICRO." => 1e-6,
                    ".NANO." => 1e-9,
                    _ => continue,
                }
            } else {
                continue;
            };
            match found {
                None => found = Some(meters),
                Some(previous) if (previous - meters).abs() <= previous * 1e-9 => {}
                Some(_) => return None,
            }
        }
        found
    }

    pub fn entity<T: FromEntity<'a>>(&'a self, i: Id<T>) -> Option<&'a T> {
        self.0.get(i.0).and_then(T::try_from_entity)
    }
}

fn repair_legacy_text(bytes: Vec<u8>) -> Vec<u8> {
    // Some exporters write Latin-1 bytes directly in labels. Keep valid
    // UTF-8 spans and promote only the invalid bytes to Unicode.
    let mut chunks = bytes.utf8_chunks();
    let Some(first) = chunks.next() else { return bytes };
    if first.invalid().is_empty() {
        return bytes;
    }
    let mut output = String::with_capacity(bytes.len());
    for chunk in std::iter::once(first).chain(chunks) {
        output.push_str(chunk.valid());
        output.extend(chunk.invalid().iter().copied().map(char::from));
    }
    output.into_bytes()
}

impl<'a, T> std::ops::Index<Id<T>> for StepFile<'a> {
    type Output = Entity<'a>;

    fn index(&self, id: Id<T>) -> &Self::Output {
        &self.0[id.0]
    }
}

pub trait FromEntity<'a> {
    fn try_from_entity(e: &'a Entity<'a>) -> Option<&'a Self>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_face_labels_and_quoted_semicolons_keep_face_entities() {
        let flat = StepFile::strip_flatten(b"DATA; #1=ADVANCED_FACE('n\xb0;77',(#2),#3,.T.); ENDSEC;");
        let step = StepFile::parse(&flat);
        assert!(matches!(step.0[1], Entity::AdvancedFace(_)));
    }

    #[test]
    fn direct_index_preserves_sparse_slots_and_last_declaration() {
        let step = StepFile::parse(
            b"DATA;#10=CARTESIAN_POINT('',(1.,2.,3.));#2=CARTESIAN_POINT('',(4.,5.,6.));#10=UNKNOWN();ENDSEC;",
        );
        assert_eq!(step.0.len(), 11);
        assert!(matches!(step.0[1], Entity::_EmptySlot));
        assert!(matches!(step.0[2], Entity::CartesianPoint(_)));
        assert!(matches!(step.0[10], Entity::_FailedToParse));
    }

    #[test]
    fn step_length_units_are_read_from_complex_instances() {
        let mm = b"DATA;#24=(LENGTH_UNIT()NAMED_UNIT(*)SI_UNIT(.MILLI.,.METRE.));#25=(NAMED_UNIT(*)PLANE_ANGLE_UNIT()SI_UNIT($,.RADIAN.));ENDSEC;";
        assert_eq!(StepFile::length_unit(mm), Some(0.001));
        let spaced = b"#1 = ( LENGTH_UNIT ( ) NAMED_UNIT ( * ) SI_UNIT ( $ , .METRE. ) );";
        assert_eq!(StepFile::length_unit(spaced), Some(1.));
        let inch = b"#9=(CONVERSION_BASED_UNIT('INCH',#8)LENGTH_UNIT()NAMED_UNIT(#7));#8=LENGTH_MEASURE_WITH_UNIT(LENGTH_MEASURE(25.4),#6);";
        assert_eq!(StepFile::length_unit(inch), Some(0.0254));
        let repeated = b"#1=(LENGTH_UNIT()NAMED_UNIT(*)SI_UNIT(.MILLI.,.METRE.));#2=(LENGTH_UNIT()NAMED_UNIT(*)SI_UNIT(.MILLI.,.METRE.));";
        assert_eq!(StepFile::length_unit(repeated), Some(0.001));
        let conflicting = b"#1=(LENGTH_UNIT()NAMED_UNIT(*)SI_UNIT(.MILLI.,.METRE.));#2=(CONVERSION_BASED_UNIT('INCH',#3)LENGTH_UNIT()NAMED_UNIT(#4));";
        assert_eq!(StepFile::length_unit(conflicting), None);
        assert_eq!(StepFile::length_unit(b"#1=CARTESIAN_POINT('',(0.,0.,0.));"), None);
    }
}
