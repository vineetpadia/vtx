//! Borrowed s-expression slices. Only the top-level directory and the direct
//! fields of the current item are indexed. In particular, a million `(xy ...)`
//! lists in a zone cost no tokens, strings or tree nodes on the heap.
use super::{AtomicBool, Ordering, Pt, CANCELLED};
use std::borrow::Cow;

#[derive(Clone, Copy, Default)]
pub(super) struct Expr<'a> {
    pub key: &'a str,
    body: &'a str,
}

fn trim(mut s: &str) -> &str {
    loop {
        s = s.trim_ascii_start();
        if !s.starts_with(['#', ';']) {
            return s;
        }
        s = s.split_once('\n').map_or("", |(_, rest)| rest);
    }
}

// Raw tokens retain their quotes: `(net 1)` and `(net "1")` mean
// different things. Only unescape strings that survive into the document.
fn word<'a>(s: &mut &'a str) -> Option<&'a str> {
    let text = trim(s);
    let b = text.as_bytes();
    let n = match b.first()? {
        b'(' | b')' => return None,
        b'"' => {
            let mut i = 1;
            loop {
                match b.get(i)? {
                    b'"' => break i + 1,
                    b'\\' => i += 2,
                    _ => i += 1,
                }
            }
        }
        _ => b
            .iter()
            .position(|c| c.is_ascii_whitespace() || matches!(c, b'(' | b')' | b'"'))
            .unwrap_or(b.len()),
    };
    *s = &text[n..];
    Some(&text[..n])
}

pub(super) fn unquote(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(s)
}

pub(super) fn decoded(s: &str) -> Cow<'_, str> {
    let s = unquote(s);
    if !s.contains('\\') {
        return Cow::Borrowed(s);
    }
    // DSN escapes can also encode individual UTF-8 bytes in octal/hex.
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes().peekable();
    while let Some(c) = bytes.next() {
        if c != b'\\' {
            out.push(c);
            continue;
        }
        let escaped = match bytes.next() {
            Some(b'n') => b'\n',
            Some(b'r') => b'\r',
            Some(b't') => b'\t',
            Some(b'a') => 7,
            Some(b'b') => 8,
            Some(b'v') => 11,
            Some(b'f') => 12,
            Some(c @ (b'"' | b'\\')) => c,
            Some(c @ (b'x' | b'0'..=b'7')) => {
                let base = if c == b'x' { 16 } else { 8 };
                let mut value = (c as char).to_digit(base);
                for _ in 0..2 {
                    let Some(d) = bytes.peek().and_then(|&b| (b as char).to_digit(base)) else {
                        break;
                    };
                    bytes.next();
                    value = Some(value.unwrap_or(0) * base + d);
                }
                value.unwrap_or(c as u32) as u8
            }
            Some(c) => {
                out.push(b'\\');
                c
            }
            None => b'\\',
        };
        out.push(escaped);
    }
    Cow::Owned(
        String::from_utf8(out)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
    )
}

// Find the matching ')' iteratively, including through unknown extensions,
// strings and comments. The first pass validates even the items we won't draw.
#[inline]
fn take<'a>(s: &mut &'a str, cancel: Option<&AtomicBool>) -> Result<Expr<'a>, &'static str> {
    *s = trim(s);
    let Some(mut body) = s.strip_prefix('(') else {
        return word(s)
            .map(|body| Expr { key: "", body })
            .ok_or("expected an item");
    };
    let key = word(&mut body).unwrap_or_default();
    let b = body.as_bytes();
    let mut i = 0;
    let mut depth = 1;
    let mut check = 65536;
    while i < b.len() {
        if i >= check {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(CANCELLED);
            }
            check = i + 65536;
        }
        match b[i] {
            b'"' => {
                i += 1;
                loop {
                    match b.get(i) {
                        Some(b'"') => break,
                        Some(b'\\') => i += 2,
                        Some(_) => i += 1,
                        None => return Err("unterminated string"),
                    }
                    if i >= check {
                        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                            return Err(CANCELLED);
                        }
                        check = i + 65536;
                    }
                }
            }
            b'(' => {
                depth += 1;
                if depth > 128 {
                    return Err("nesting too deep");
                }
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    *s = &body[i + 1..];
                    return Ok(Expr {
                        key,
                        body: &body[..i],
                    });
                }
            }
            b'#' | b';'
                if i == 0 || b[i - 1].is_ascii_whitespace() || matches!(b[i - 1], b'(' | b')') =>
            {
                i += b[i..]
                    .iter()
                    .position(|c| *c == b'\n')
                    .unwrap_or(b.len() - i);
            }
            _ => (),
        }
        i += 1;
    }
    Err("unterminated list")
}

pub(super) fn directory<'a>(bytes: &'a [u8], cancel: &AtomicBool) -> Result<Vec<Expr<'a>>, String> {
    let input = std::str::from_utf8(bytes)
        .map_err(|e| format!("Invalid KiCad UTF-8 at byte {}", e.valid_up_to()))?;
    if input.contains('\0') {
        return Err("Unexpected NUL in KiCad board".into());
    }
    let mut s = trim(input.trim_start_matches('\u{feff}'))
        .strip_prefix('(')
        .ok_or("Expected (kicad_pcb ...)")?;
    if word(&mut s) != Some("kicad_pcb") {
        return Err("Expected (kicad_pcb ...)".into());
    }
    let mut items = Vec::new();
    loop {
        s = trim(s);
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        if let Some(rest) = s.strip_prefix(')') {
            if !trim(rest).is_empty() {
                return Err("Unexpected data after KiCad board".into());
            }
            return Ok(items);
        }
        let offset = input.len() - s.len();
        if !s.starts_with('(') {
            return Err(format!("Expected KiCad board item or ')' at byte {offset}"));
        }
        match take(&mut s, Some(cancel)) {
            Ok(item) if item.present() => items.push(item),
            Ok(_) => return Err(format!("Expected KiCad list name at byte {offset}")),
            Err(CANCELLED) => return Err(CANCELLED.into()),
            Err(e) => return Err(format!("KiCad item at byte {offset}: {e}")),
        }
    }
}

impl<'a> Expr<'a> {
    pub fn pop(&mut self) -> Option<Self> {
        take(&mut self.body, None).ok()
    }
    pub fn entries(mut self) -> impl Iterator<Item = Self> {
        std::iter::from_fn(move || self.pop())
    }
    // Stored fills consist almost entirely of flat xy pairs. Consume the
    // common form without a matching-parenthesis scan or tokenization.
    pub fn pop_xy(&mut self) -> Option<Pt> {
        let mut tail = self.body.trim_ascii_start().strip_prefix("(xy ")?;
        let p = [coordinate(&mut tail)?, coordinate(&mut tail)?];
        self.body = tail.trim_ascii_start().strip_prefix(')')?;
        Some(p)
    }
    pub fn field(self, key: &str) -> Self {
        self.entries().find(|e| e.key == key).unwrap_or_default()
    }
    pub fn present(self) -> bool {
        !self.key.is_empty()
    }
    pub fn words(self) -> impl Iterator<Item = &'a str> {
        let mut rest = self.body;
        std::iter::from_fn(move || word(&mut rest))
    }
    pub fn first(self) -> &'a str {
        unquote(self.words().next().unwrap_or_default())
    }
    pub fn nm(self) -> Option<i64> {
        nm(self.first())
    }
    pub fn number(self) -> Option<f64> {
        number(self.first())
    }
    pub fn pair(self) -> Option<Pt> {
        let mut rest = self.body;
        Some([coordinate(&mut rest)?, coordinate(&mut rest)?])
    }
    pub fn at(self) -> Option<(Pt, f64)> {
        let mut rest = self.body;
        let pos = [coordinate(&mut rest)?, coordinate(&mut rest)?];
        let angle = match word(&mut rest) {
            None | Some("unlocked") => 0.,
            Some(n) => number(n)?,
        };
        Some((pos, angle))
    }
    pub fn len(self) -> usize {
        self.body.len()
    }
    pub fn raw(self) -> &'a str {
        self.body
    }
}

#[derive(Clone, Copy)]
pub(super) struct Fields<'f, 'a>(pub &'f [Expr<'a>]);
impl<'a> Fields<'_, 'a> {
    pub fn get(self, key: &str) -> Expr<'a> {
        self.0
            .iter()
            .copied()
            .find(|e| e.key == key)
            .unwrap_or_default()
    }
    pub fn flag(self, key: &str) -> bool {
        self.0.iter().any(|e| {
            (e.key == key && !matches!(e.first(), "no" | "false" | "0"))
                || (!e.present() && e.body == key)
        })
    }
}

fn number(raw: &str) -> Option<f64> {
    raw.parse::<f64>()
        .ok()
        .filter(|x| x.is_finite() && x.abs() <= 1e6)
}

// KiCad's board unit is 1 nm. Parse decimal mm without a binary floating
// point round trip. Truncate sub-nm digits; bound even hand-written input
// well outside KiCad's own coordinate range to leave arithmetic headroom.
pub(super) fn nm(raw: &str) -> Option<i64> {
    let mut rest = raw;
    let value = coordinate(&mut rest)?;
    rest.is_empty().then_some(value)
}

// Read digits and advance in the same pass. This is the hot path for large
// copper pours and avoids scanning every coordinate once just to tokenize it.
#[inline]
fn coordinate(rest: &mut &str) -> Option<i64> {
    let raw = trim(rest);
    let b = raw.as_bytes();
    let sign = matches!(b.first(), Some(b'-' | b'+')) as usize;
    let mut i = sign;
    let mut value = 0_i64;
    while let Some(c @ b'0'..=b'9') = b.get(i) {
        value = value * 10 + (c - b'0') as i64;
        if value > 1_000_000 {
            return None;
        }
        i += 1;
    }
    let mut precision = 0;
    if b.get(i) == Some(&b'.') {
        i += 1;
        while let Some(c @ b'0'..=b'9') = b.get(i) {
            if precision < 6 {
                value = value * 10 + (c - b'0') as i64;
            }
            precision += 1;
            if precision > 128 {
                return None;
            }
            i += 1;
        }
    }
    if i == sign || (i == sign + 1 && b[sign] == b'.') {
        return None;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        // Third-party writers sometimes use exponents. Shift decimal digits
        // rather than rounding an intermediate binary float.
        let mut exponent = &raw[i + 1..];
        if !matches!(exponent.as_bytes().first(), Some(b'+' | b'-' | b'0'..=b'9')) {
            return None;
        }
        let exp = word(&mut exponent)?.parse::<i32>().ok()?;
        let power = 6_i32.checked_sub(precision)?.checked_add(exp)?;
        let mut mantissa = 0_i128;
        for &c in &b[sign..i] {
            if c != b'.' {
                mantissa = mantissa.checked_mul(10)?.checked_add((c - b'0') as i128)?;
            }
        }
        let scale = 10_i128.checked_pow(power.unsigned_abs())?;
        let scaled = if power < 0 {
            mantissa / scale
        } else {
            mantissa.checked_mul(scale)?
        };
        if scaled > 1_000_000_000_000 {
            return None;
        }
        value = scaled as i64;
        *rest = exponent;
    } else {
        if b.get(i)
            .is_some_and(|c| !c.is_ascii_whitespace() && *c != b')')
        {
            return None;
        }
        value *= [1_000_000, 100_000, 10_000, 1_000, 100, 10, 1][precision.min(6) as usize];
        *rest = &raw[i..];
    }
    (value <= 1_000_000_000_000).then_some(if b[0] == b'-' { -value } else { value })
}
