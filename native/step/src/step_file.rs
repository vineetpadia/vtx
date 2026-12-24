use memchr::{memchr, memchr2, memmem};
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
            .map_or(0, |i| i + 1);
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

    /// Remove comments and whitespace outside STEP strings.
    pub fn strip_flatten(data: &[u8]) -> Vec<u8> {
        #[cfg(feature = "rayon")]
        if data.len() >= 2 * 1024 * 1024 && memmem::find(data, b"/*").is_none() {
            // Without comments, quote parity gives each chunk's initial state.
            // Never split a run of apostrophes: a doubled quote is one escape.
            const CHUNK: usize = 1024 * 1024;
            let mut chunks = Vec::new();
            let mut rest = data;
            let mut quoted = false;
            while rest.len() > CHUNK {
                let mut end = CHUNK;
                while rest.get(end) == Some(&b'\'') { end += 1; }
                let (chunk, tail) = rest.split_at(end);
                chunks.push((chunk, quoted));
                quoted ^= memchr::memchr_iter(b'\'', chunk).count() % 2 != 0;
                rest = tail;
            }
            chunks.push((rest, quoted));
            let compacted: Vec<_> = chunks.into_par_iter()
                .map(|(chunk, quoted)| compact::<false>(chunk, quoted))
                .collect();
            return repair_legacy_text(compacted.concat());
        }
        repair_legacy_text(compact::<true>(data, false))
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
    /// unit is declared. Files often also declare base units they never measure
    /// in, so when declarations disagree, use the one assigned to the geometry
    /// contexts, or `None` if those are missing or mixed; measurements then ask.
    pub fn length_unit(data: &[u8]) -> Option<f64> {
        let same = |a: f64, b: f64| (a - b).abs() <= a * 1e-9;
        let mut units = std::collections::HashMap::new();
        for at in memmem::find_iter(data, b"LENGTH_UNIT") {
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
            let id = data[..start].strip_suffix(b"=").map_or(&b""[..], |head| {
                let head = head.trim_ascii_end();
                &head[head.iter().rposition(|b| !b.is_ascii_digit()).map_or(0, |i| i + 1)..]
            });
            units.insert(id, meters);
        }
        let first = *units.values().next()?;
        if units.values().all(|&meters| same(first, meters)) {
            return Some(first);
        }
        const CONTEXT: &[u8] = b"GLOBAL_UNIT_ASSIGNED_CONTEXT";
        let mut assigned = None;
        for at in memmem::find_iter(data, CONTEXT) {
            let after = &data[at + CONTEXT.len()..];
            let list = &after[..after.iter().position(|&b| b == b')')?];
            let meters = list.split(|&b| b == b'#').skip(1).find_map(|id| {
                let digits = id.iter().position(|b| !b.is_ascii_digit()).unwrap_or(id.len());
                units.get(&id[..digits]).copied()
            })?;
            if assigned.is_some_and(|previous| !same(previous, meters)) {
                return None;
            }
            assigned = Some(meters);
        }
        assigned
    }

    pub fn entity<T: FromEntity<'a>>(&'a self, i: Id<T>) -> Option<&'a T> {
        self.0.get(i.0).and_then(T::try_from_entity)
    }
}

fn compact<const COMMENTS: bool>(data: &[u8], mut quoted: bool) -> Vec<u8> {
    let mut out = vec![0; data.len()];
    let mut len = 0;
    let mut i = 0;
    while i < data.len() {
        let byte = data[i];
        i += 1;
        if byte == b'\'' {
            if quoted && data.get(i) == Some(&b'\'') {
                // The borrowed string parser stops at the first apostrophe.
                // Keep escaped ones encoded until after entity tokenization.
                const QUOTE: &[u8] = br"\X2\0027\X0\";
                i += 1;
                let needed = len + QUOTE.len() + (data.len() - i);
                if needed > out.len() { out.resize(needed, 0); }
                out[len..len + QUOTE.len()].copy_from_slice(QUOTE);
                len += QUOTE.len();
                continue;
            }
            quoted = !quoted;
        } else if COMMENTS && byte == b'/' && !quoted && data.get(i) == Some(&b'*') {
            i += 1;
            let Some(end) = memmem::find(&data[i..], b"*/") else { break };
            i += end + 2;
            continue;
        }
        out[len] = byte;
        len += usize::from(quoted | !byte.is_ascii_whitespace());
    }
    out.truncate(len);
    out
}

/// Decode a parsed STEP label for display, never before tokenizing the entity.
/// Leave malformed Unicode runs intact, including invalid surrogate pairs.
pub fn decode_label(mut input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    while let Some(start) = input.find('\\') {
        out.push_str(&input[..start]);
        input = &input[start..];
        let width = if input.starts_with(r"\X2\") {
            4
        } else if input.starts_with(r"\X4\") {
            8
        } else {
            out.push('\\');
            input = input.strip_prefix(r"\\").unwrap_or(&input[1..]);
            continue;
        };
        let payload = &input[4..];
        let Some(end) = payload.find('\\') else { break };
        let Some(rest) = payload[end..].strip_prefix(r"\X0\") else {
            out.push_str(&input[..4 + end]);
            input = &payload[end..];
            continue;
        };
        if let Some(text) = decode_hex(&payload[..end], width) {
            out.push_str(&text);
        } else {
            out.push_str(&input[..input.len() - rest.len()]);
        }
        input = rest;
    }
    out.push_str(input);
    out
}

fn decode_hex(hex: &str, width: usize) -> Option<String> {
    if hex.is_empty() || hex.len() % width != 0 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let units = (0..hex.len()).step_by(width).map(|i| &hex[i..i + width]);
    if width == 4 {
        let utf16 = units.map(|s| u16::from_str_radix(s, 16).ok()).collect::<Option<Vec<_>>>()?;
        String::from_utf16(&utf16).ok()
    } else {
        units.map(|s| char::from_u32(u32::from_str_radix(s, 16).ok()?)).collect()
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
    fn strings_preserve_spaces_and_do_not_change_entity_boundaries() {
        let flat = StepFile::strip_flatten(br"DATA; /* ' ; */
            #1 = MANIFOLD_SOLID_BREP('  O''Brien / A  B /*;*/ \X2\0027003B\X0\ ', #2);
            #2 = CLOSED_SHELL('', (#3));
            #3 = ADVANCED_FACE('it''s (a); face', (#4), #5, .T.); ENDSEC;");
        let step = StepFile::parse(&flat);
        let Entity::ManifoldSolidBrep(body) = &step.0[1] else { panic!() };
        assert_eq!(decode_label(body.name.0), "  O'Brien / A  B /*;*/ '; ");
        assert_eq!(body.outer.0, 2);
        assert!(matches!(step.0[2], Entity::ClosedShell(_)));
        assert!(matches!(step.0[3], Entity::AdvancedFace(_)));
    }

    #[test]
    fn unicode_labels_handle_surrogates_and_malformed_runs() {
        assert_eq!(decode_label(r"Café \X2\4E2DD83DDE00\X0\\X4\0001F52700000041\X0\"), "Café 中😀🔧A");
        for bad in [r"\X2\AB\X0\", r"\X2\123é567\X0\", r"\X2\D800\X0\",
                    r"\X4\00110000\X0\", r"\X4\00000041", r"\X2\ZZZZ\X0\"] {
            assert_eq!(decode_label(bad), bad);
        }
        let flat = StepFile::strip_flatten(b"'unterminated");
        assert_eq!(StepFile::parse(&flat).0.len(), 1);
    }

    #[cfg(feature = "rayon")]
    #[test]
    fn parallel_flatten_preserves_strings_and_doubled_quotes_across_chunks() {
        let prefix = b"DATA; #1 = MANIFOLD_SOLID_BREP('A'";
        let mut data = vec![b' '; 1024 * 1024 - prefix.len()];
        data.extend_from_slice(prefix);
        data.extend_from_slice(b"' B  C/D', #2); ENDSEC;");
        data.resize(2 * 1024 * 1024, b' ');
        let flat = StepFile::strip_flatten(&data);
        assert_eq!(flat, compact::<true>(&data, false));
        let step = StepFile::parse(&flat);
        let Entity::ManifoldSolidBrep(body) = &step.0[1] else { panic!() };
        assert_eq!(decode_label(body.name.0), "A' B  C/D");
    }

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
        let context = |ids: &str| [&conflicting[..], format!("#8=(GEOMETRIC_REPRESENTATION_CONTEXT(3)GLOBAL_UNIT_ASSIGNED_CONTEXT(({ids}))REPRESENTATION_CONTEXT('','3D'));").as_bytes()].concat();
        assert_eq!(StepFile::length_unit(&context("#1,#5")), Some(0.001));
        assert_eq!(StepFile::length_unit(&context("#2,#5")), Some(0.0254));
        assert_eq!(StepFile::length_unit(&context("#5")), None);
        assert_eq!(StepFile::length_unit(&[context("#1"), context("#2")].concat()), None);
        assert_eq!(StepFile::length_unit(b"#1=CARTESIAN_POINT('',(0.,0.,0.));"), None);
    }
}
