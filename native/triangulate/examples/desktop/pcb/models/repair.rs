//! Component vendors ship STEP files that CAD kernels read but whose text the
//! importer rejects or misreads. Rewrite the known cases into the equivalent
//! form it handles. None of these changes a coordinate.
use memchr::{memchr_iter, memmem};

pub fn step(mut input: Vec<u8>) -> Vec<u8> {
    // A lost quote in the file name swallows the whole file as one string. No
    // header field matters here.
    if let Some(data) = memmem::find(&input, b"DATA;") {
        if memchr_iter(b'\'', &input[..data]).count() % 2 == 1 {
            input.splice(..data, *b"ISO-10303-21;\nHEADER;\nENDSEC;\n");
        }
    }
    // Splines may state "unknown" for whether they intersect themselves.
    let unknown: Vec<_> = memmem::find_iter(&input, b",.U.").collect();
    for at in unknown {
        input[at + 2] = b'F';
    }
    // FACE_SURFACE has the attributes and meaning of its subtype ADVANCED_FACE.
    let input = rewrite(input, b"FACE_SURFACE", |a| Some(call("ADVANCED_FACE", a)));
    let input = rewrite(input, b"QUASI_UNIFORM_CURVE", |a| {
        let [_, degree, points, ..] = a else {
            return None;
        };
        let (m, k) = quasi_uniform(degree, items(points)?.len())?;
        (a.len() == 6).then(|| {
            format!(
                "B_SPLINE_CURVE_WITH_KNOTS({},{m},{k},.UNSPECIFIED.)",
                a.join(",")
            )
        })
    });
    let input = rewrite(input, b"QUASI_UNIFORM_SURFACE", |a| {
        let [_, u, v, rows, ..] = a else {
            return None;
        };
        let rows = items(rows)?;
        let (um, uk) = quasi_uniform(u, rows.len())?;
        let (vm, vk) = quasi_uniform(v, items(rows.first()?)?.len())?;
        (a.len() == 8).then(|| {
            let a = a.join(",");
            format!("B_SPLINE_SURFACE_WITH_KNOTS({a},{um},{vm},{uk},{vk},.UNSPECIFIED.)")
        })
    });
    // The relationship between a product's axes and its solid has no direction,
    // but the importer follows it from the first to the second. Written the other
    // way round, the solid loses its place in the assembly.
    let solids = declarations(&input, b"ADVANCED_BREP_SHAPE_REPRESENTATION");
    if solids.is_empty() {
        return input;
    }
    rewrite(input, b"SHAPE_REPRESENTATION_RELATIONSHIP", |a| match a {
        [name, text, solid, axes] if solids.contains(*solid) && !solids.contains(*axes) => {
            Some(call(
                "SHAPE_REPRESENTATION_RELATIONSHIP",
                &[name, text, axes, solid],
            ))
        }
        _ => None,
    })
}

fn call(name: &str, arguments: &[&str]) -> String {
    format!("{name}({})", arguments.join(","))
}

/// End multiplicities of degree + 1 and unit steps in between.
fn quasi_uniform(degree: &str, points: usize) -> Option<(String, String)> {
    let degree: usize = degree.parse().ok()?;
    let spans = points.checked_sub(degree)?;
    if degree == 0 || spans == 0 {
        return None;
    }
    let list = |f: &dyn Fn(usize) -> String| {
        let values: Vec<_> = (0..=spans).map(f).collect();
        format!("({})", values.join(","))
    };
    let ends = |i: usize| if i == 0 || i == spans { degree + 1 } else { 1 };
    Some((list(&|i| ends(i).to_string()), list(&|i| format!("{i}."))))
}

/// IDs (`#12`) of the instances of one simple entity.
fn declarations<'a>(input: &'a [u8], name: &[u8]) -> std::collections::HashSet<String> {
    memmem::find_iter(input, name)
        .filter_map(|at| {
            let head = input[..at].trim_ascii_end().strip_suffix(b"=")?;
            let head = head.trim_ascii_end();
            let digits = head.iter().rev().take_while(|b| b.is_ascii_digit()).count();
            let id = std::str::from_utf8(&head[head.len() - digits..]).ok()?;
            Some(format!("#{id}"))
        })
        .collect()
}

/// Replace `= NAME(arguments)` wherever `f` returns the new text.
fn rewrite(input: Vec<u8>, name: &[u8], mut f: impl FnMut(&[&str]) -> Option<String>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut copied = 0;
    for at in memmem::find_iter(&input, name) {
        if at < copied || !input[..at].trim_ascii_end().ends_with(b"=") {
            continue;
        }
        let tail = &input[at + name.len()..];
        // Entities end at the first `;` outside a string, and are short.
        let Some(open) = tail.iter().position(|b| !b.is_ascii_whitespace()) else {
            break;
        };
        let Some(len) = group(&tail[open..]) else {
            continue;
        };
        let Ok(text) = std::str::from_utf8(&tail[open..open + len]) else {
            continue;
        };
        if let Some(new) = items(text).and_then(|a| f(&a)) {
            out.extend_from_slice(&input[copied..at]);
            out.extend_from_slice(new.as_bytes());
            copied = at + name.len() + open + len;
        }
    }
    if copied == 0 {
        return input;
    }
    out.extend_from_slice(&input[copied..]);
    out
}

/// Length of the parenthesized group at the start of `text`.
fn group(text: &[u8]) -> Option<usize> {
    if text.first() != Some(&b'(') {
        return None;
    }
    let (mut depth, mut quoted) = (0usize, false);
    for (i, b) in text.iter().enumerate() {
        match b {
            b'\'' => quoted = !quoted,
            b'(' if !quoted => depth += 1,
            b')' if !quoted => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            b';' if !quoted => return None,
            _ => (),
        }
    }
    None
}

/// Top-level members of a parenthesized list.
fn items(text: &str) -> Option<Vec<&str>> {
    let inner = text.trim().strip_prefix('(')?.strip_suffix(')')?;
    let (mut depth, mut quoted, mut start) = (0usize, false, 0);
    let mut out = Vec::new();
    for (i, b) in inner.bytes().enumerate() {
        match b {
            b'\'' => quoted = !quoted,
            b'(' if !quoted => depth += 1,
            b')' if !quoted => depth = depth.checked_sub(1)?,
            b',' if !quoted && depth == 0 => {
                out.push(inner[start..i].trim());
                start = i + 1;
            }
            _ => (),
        }
    }
    out.push(inner[start..].trim());
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed(s: &str) -> String {
        String::from_utf8(step(s.as_bytes().to_vec())).unwrap()
    }

    #[test]
    fn vendor_variants_become_readable_entities() {
        assert_eq!(
            fixed("DATA;#1 = FACE_SURFACE ('a;(b',(#2),#3,.F.);#4=X('FACE_SURFACE(1)');"),
            "DATA;#1 = ADVANCED_FACE('a;(b',(#2),#3,.F.);#4=X('FACE_SURFACE(1)');"
        );
        assert_eq!(
            fixed("#1=QUASI_UNIFORM_CURVE('',2,(#2,#3,#4,#5),.UNSPECIFIED.,.F.,.U.);"),
            "#1=B_SPLINE_CURVE_WITH_KNOTS('',2,(#2,#3,#4,#5),.UNSPECIFIED.,.F.,.F.,(3,1,3),(0.,1.,2.),.UNSPECIFIED.);"
        );
        assert_eq!(
            fixed("#1=QUASI_UNIFORM_SURFACE('',1,1,((#2,#3),(#4,#5),(#6,#7)),.UNSPECIFIED.,.F.,.F.,.U.);"),
            "#1=B_SPLINE_SURFACE_WITH_KNOTS('',1,1,((#2,#3),(#4,#5),(#6,#7)),.UNSPECIFIED.,.F.,.F.,.F.,(2,1,2),(2,2),(0.,1.,2.),(0.,1.),.UNSPECIFIED.);"
        );
    }

    #[test]
    fn solid_first_relationships_are_turned_round_once() {
        let good = "#7=ADVANCED_BREP_SHAPE_REPRESENTATION('',(#1),#2);#8=SHAPE_REPRESENTATION_RELATIONSHIP('a','',#9,#7);";
        let bad = good.replace("#9,#7", "#7,#9");
        assert_eq!(fixed(&bad), good);
        assert_eq!(fixed(good), good);
    }

    #[test]
    fn header_with_a_lost_quote_is_replaced() {
        let s = "ISO-10303-21;HEADER;FILE_NAME(x.step','');ENDSEC;DATA;#1=A('');";
        assert_eq!(fixed(s), "ISO-10303-21;\nHEADER;\nENDSEC;\nDATA;#1=A('');");
        for broken in [
            "DATA;#1=FACE_SURFACE(",
            "#1=FACE_SURFACE",
            "#1=FACE_SURFACE('",
            "#1=QUASI_UNIFORM_CURVE();",
        ] {
            assert_eq!(fixed(broken), broken);
        }
    }
}
