//! Minimal S-expression reader for KiCad files. Clean-room: no KiCad code.

use anyhow::{Result, bail};

#[derive(Clone, Debug, PartialEq)]
pub enum Sx {
    Atom(String),
    Str(String),
    List(Vec<Sx>),
}

impl Sx {
    pub fn parse(src: &str) -> Result<Sx> {
        let b = src.as_bytes();
        let mut i = 0;
        let v = parse_at(b, &mut i)?;
        Ok(v)
    }

    pub fn items(&self) -> &[Sx] {
        match self {
            Sx::List(v) => v,
            _ => &[],
        }
    }

    /// First atom of a list, e.g. `pad` for `(pad "1" smd ...)`.
    pub fn head(&self) -> Option<&str> {
        match self.items().first() {
            Some(Sx::Atom(s)) => Some(s),
            _ => None,
        }
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Sx::Atom(s) | Sx::Str(s) => Some(s),
            Sx::List(_) => None,
        }
    }

    /// The `n`th argument after the head, as text.
    pub fn arg(&self, n: usize) -> Option<&str> {
        self.items().get(n + 1).and_then(Sx::text)
    }

    pub fn find(&self, name: &str) -> Option<&Sx> {
        self.items().iter().find(|c| c.head() == Some(name))
    }

    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Sx> + 'a {
        self.items().iter().filter(move |c| c.head() == Some(name))
    }

    /// All numeric arguments after the head.
    pub fn nums(&self) -> Vec<f64> {
        self.items().iter().skip(1).filter_map(|c| c.text()?.parse().ok()).collect()
    }

    pub fn strs(&self) -> Vec<&str> {
        self.items().iter().skip(1).filter_map(Sx::text).collect()
    }
}

fn parse_at(b: &[u8], i: &mut usize) -> Result<Sx> {
    skip_ws(b, i);
    if *i >= b.len() {
        bail!("unexpected end of input");
    }
    match b[*i] {
        b'(' => {
            *i += 1;
            let mut items = Vec::new();
            loop {
                skip_ws(b, i);
                if *i >= b.len() {
                    bail!("unclosed list");
                }
                if b[*i] == b')' {
                    *i += 1;
                    return Ok(Sx::List(items));
                }
                items.push(parse_at(b, i)?);
            }
        }
        b')' => bail!("unexpected ')' at byte {}", *i),
        b'"' => {
            *i += 1;
            let mut out = Vec::new();
            while *i < b.len() && b[*i] != b'"' {
                if b[*i] == b'\\' && *i + 1 < b.len() {
                    *i += 1;
                    out.push(match b[*i] {
                        b'n' => b'\n',
                        b't' => b'\t',
                        c => c,
                    });
                } else {
                    out.push(b[*i]);
                }
                *i += 1;
            }
            if *i >= b.len() {
                bail!("unclosed string");
            }
            *i += 1;
            Ok(Sx::Str(String::from_utf8_lossy(&out).into_owned()))
        }
        _ => {
            let start = *i;
            while *i < b.len() && !b[*i].is_ascii_whitespace() && b[*i] != b'(' && b[*i] != b')' {
                *i += 1;
            }
            Ok(Sx::Atom(String::from_utf8_lossy(&b[start..*i]).into_owned()))
        }
    }
}

fn skip_ws(b: &[u8], i: &mut usize) {
    while *i < b.len() && b[*i].is_ascii_whitespace() {
        *i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_lists_and_strings() {
        let s = Sx::parse(r#"(pad "A\"1" smd (at 1.5 -2 90) (layers "F.Cu" "F.Mask"))"#).unwrap();
        assert_eq!(s.head(), Some("pad"));
        assert_eq!(s.arg(0), Some("A\"1"));
        assert_eq!(s.find("at").unwrap().nums(), vec![1.5, -2.0, 90.0]);
        assert_eq!(s.find("layers").unwrap().strs(), vec!["F.Cu", "F.Mask"]);
    }
}
