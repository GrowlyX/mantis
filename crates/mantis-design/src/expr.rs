//! Expressions: how a design says that one size follows from another.
//!
//! Anywhere a design takes a number it also takes a string that begins with `=`, which is
//! worked out from the design's parameters: `"=wall * 2"`, `"=pitch_d / 2 + 0.2 mm"`,
//! `"=360 deg / teeth"`. Plain numbers are millimetres for lengths and degrees for angles,
//! and so is the value of an expression. A unit written after a number converts it: mm,
//! cm, m, in, ft for lengths; deg, rad, turn for angles.
//!
//! Units here convert and nothing more: `2 mm + 3 deg` is 5. Keeping lengths and angles
//! apart is left to whoever writes the expression.

use serde_json::Value;
use std::collections::BTreeMap;

/// The value of every parameter, by name.
pub type Env = BTreeMap<String, f64>;

/// The value of an expression, given the parameters.
pub fn eval(text: &str, env: &Env) -> Result<f64, String> {
    let tokens = lex(text)?;
    let mut p = Parser { tokens: &tokens, at: 0, env };
    let v = p.sum()?;
    if p.at < tokens.len() {
        return Err(format!("`{text}`: unexpected `{}`", tokens[p.at].show()));
    }
    if !v.is_finite() {
        return Err(format!("`{text}` does not give a finite number"));
    }
    Ok(v)
}

/// The names of the parameters an expression reads.
pub fn names(text: &str) -> Vec<String> {
    let Ok(tokens) = lex(text) else { return Vec::new() };
    let mut out = Vec::new();
    for (i, t) in tokens.iter().enumerate() {
        if let Tok::Name(n) = t {
            let called = matches!(tokens.get(i + 1), Some(Tok::Open));
            let unit = i > 0 && matches!(tokens[i - 1], Tok::Num(_)) && unit(n).is_some();
            if !called && !unit && constant(n).is_none() && !out.contains(n) {
                out.push(n.clone());
            }
        }
    }
    out
}

/// A design value as a number: itself when it is one, worked out when it is a `=` string.
pub fn value(v: &Value, env: &Env) -> Result<f64, String> {
    match v {
        Value::Number(n) => n.as_f64().ok_or_else(|| "not a number".to_string()),
        Value::String(s) => match s.trim().strip_prefix('=') {
            Some(e) => eval(e, env),
            None => s.trim().parse::<f64>().map_err(|_| format!("`{s}` is not a number; an expression starts with =")),
        },
        other => Err(format!("{other} is not a number")),
    }
}

/// Work out every parameter. Each may use the others in any order; one that depends on
/// itself, directly or through others, is an error that names the chain.
pub fn solve(params: &[(String, Value)]) -> Result<Env, String> {
    let mut env = Env::new();
    let by_name: BTreeMap<&str, &Value> = params.iter().map(|(n, v)| (n.as_str(), v)).collect();
    for (name, _) in params {
        if !valid_name(name) {
            return Err(format!("`{name}` cannot be a parameter name: use letters, digits and _, starting with a letter"));
        }
        if unit(name).is_some() || constant(name).is_some() || FUNCTIONS.contains(&name.as_str()) {
            return Err(format!("`{name}` is a unit, a constant or a function, so it cannot be a parameter name"));
        }
    }
    fn visit(name: &str, by_name: &BTreeMap<&str, &Value>, env: &mut Env, path: &mut Vec<String>) -> Result<f64, String> {
        if let Some(v) = env.get(name) {
            return Ok(*v);
        }
        if path.iter().any(|p| p == name) {
            path.push(name.to_string());
            return Err(format!("parameters depend on each other in a circle: {}", path.join(" → ")));
        }
        let raw = by_name.get(name).ok_or_else(|| format!("there is no parameter `{name}`"))?;
        path.push(name.to_string());
        if let Value::String(s) = raw
            && let Some(e) = s.trim().strip_prefix('=')
        {
            for dep in names(e) {
                visit(&dep, by_name, env, path)?;
            }
        }
        let v = value(raw, env).map_err(|e| format!("parameter `{name}`: {e}"))?;
        path.pop();
        env.insert(name.to_string(), v);
        Ok(v)
    }
    for (name, _) in params {
        visit(name, &by_name, &mut env, &mut Vec::new())?;
    }
    Ok(env)
}

/// Replace every `=` string in a document with its value, leaving everything else alone.
/// `where_` names the document in errors.
pub fn resolve(doc: &Value, env: &Env, where_: &str) -> Result<Value, String> {
    match doc {
        Value::String(s) if s.trim_start().starts_with('=') => {
            let v = value(doc, env).map_err(|e| format!("{where_}: {e}"))?;
            // A whole number stays whole, so it can be a count: teeth, copies, sides.
            if v.fract() == 0.0 && v.abs() < 9.0e15 {
                return Ok(Value::from(v as i64));
            }
            Ok(serde_json::Number::from_f64(v).map(Value::Number).unwrap_or(Value::Null))
        }
        Value::Array(items) => items.iter().enumerate().map(|(i, x)| resolve(x, env, &format!("{where_}[{i}]"))).collect::<Result<Vec<_>, _>>().map(Value::Array),
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, x) in map {
                out.insert(k.clone(), resolve(x, env, &format!("{where_}.{k}"))?);
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

fn valid_name(n: &str) -> bool {
    let mut c = n.chars();
    c.next().is_some_and(|f| f.is_ascii_alphabetic()) && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

/// How many millimetres or degrees one of a unit is.
fn unit(name: &str) -> Option<f64> {
    Some(match name {
        "mm" => 1.0,
        "cm" => 10.0,
        "m" => 1000.0,
        "um" => 0.001,
        "in" => 25.4,
        "ft" => 304.8,
        "deg" => 1.0,
        "rad" => 180.0 / std::f64::consts::PI,
        "turn" | "rev" => 360.0,
        _ => return None,
    })
}

fn constant(name: &str) -> Option<f64> {
    Some(match name {
        "pi" | "PI" => std::f64::consts::PI,
        "tau" => std::f64::consts::TAU,
        "e" => std::f64::consts::E,
        _ => return None,
    })
}

const FUNCTIONS: &[&str] = &["sin", "cos", "tan", "asin", "acos", "atan", "atan2", "sqrt", "abs", "min", "max", "floor", "ceil", "round", "pow", "hypot", "clamp"];

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Name(String),
    Op(char),
    Open,
    Close,
    Comma,
}

impl Tok {
    fn show(&self) -> String {
        match self {
            Tok::Num(n) => n.to_string(),
            Tok::Name(n) => n.clone(),
            Tok::Op(c) => c.to_string(),
            Tok::Open => "(".into(),
            Tok::Close => ")".into(),
            Tok::Comma => ",".into(),
        }
    }
}

fn lex(text: &str) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c.is_ascii_digit() || (c == '.' && chars.get(i + 1).is_some_and(|d| d.is_ascii_digit())) {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                i += 1;
            }
            // An exponent, as in 1.5e-3, but not the start of a unit such as `e`.
            if i < chars.len() && (chars[i] == 'e' || chars[i] == 'E') && chars.get(i + 1).is_some_and(|d| d.is_ascii_digit() || ((*d == '-' || *d == '+') && chars.get(i + 2).is_some_and(|x| x.is_ascii_digit()))) {
                i += 2;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let s: String = chars[start..i].iter().collect();
            out.push(Tok::Num(s.parse().map_err(|_| format!("`{s}` is not a number"))?));
        } else if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            out.push(Tok::Name(chars[start..i].iter().collect()));
        } else if "+-*/^%".contains(c) {
            out.push(Tok::Op(c));
            i += 1;
        } else if c == '(' {
            out.push(Tok::Open);
            i += 1;
        } else if c == ')' {
            out.push(Tok::Close);
            i += 1;
        } else if c == ',' {
            out.push(Tok::Comma);
            i += 1;
        } else if c == '°' {
            out.push(Tok::Name("deg".into()));
            i += 1;
        } else {
            return Err(format!("`{text}`: `{c}` cannot be used in an expression"));
        }
    }
    if out.is_empty() {
        return Err("the expression is empty".into());
    }
    Ok(out)
}

struct Parser<'a> {
    tokens: &'a [Tok],
    at: usize,
    env: &'a Env,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.tokens.get(self.at)
    }

    fn sum(&mut self) -> Result<f64, String> {
        let mut v = self.product()?;
        while let Some(Tok::Op(c @ ('+' | '-'))) = self.peek().cloned() {
            self.at += 1;
            let r = self.product()?;
            v = if c == '+' { v + r } else { v - r };
        }
        Ok(v)
    }

    fn product(&mut self) -> Result<f64, String> {
        let mut v = self.unary()?;
        while let Some(Tok::Op(c @ ('*' | '/' | '%'))) = self.peek().cloned() {
            self.at += 1;
            let r = self.unary()?;
            v = match c {
                '*' => v * r,
                '/' if r == 0.0 => return Err("division by zero".into()),
                '/' => v / r,
                _ => v.rem_euclid(r),
            };
        }
        Ok(v)
    }

    fn unary(&mut self) -> Result<f64, String> {
        match self.peek() {
            Some(Tok::Op('-')) => {
                self.at += 1;
                Ok(-self.unary()?)
            }
            Some(Tok::Op('+')) => {
                self.at += 1;
                self.unary()
            }
            _ => self.power(),
        }
    }

    fn power(&mut self) -> Result<f64, String> {
        let base = self.atom()?;
        if let Some(Tok::Op('^')) = self.peek() {
            self.at += 1;
            let exp = self.unary()?;
            return Ok(base.powf(exp));
        }
        Ok(base)
    }

    fn atom(&mut self) -> Result<f64, String> {
        let tok = self.peek().cloned().ok_or("the expression ends too soon")?;
        self.at += 1;
        let v = match tok {
            Tok::Num(n) => n,
            Tok::Open => {
                let v = self.sum()?;
                if self.peek() != Some(&Tok::Close) {
                    return Err("a `(` is not closed".into());
                }
                self.at += 1;
                v
            }
            Tok::Name(name) if self.peek() == Some(&Tok::Open) => {
                self.at += 1;
                let mut args = Vec::new();
                if self.peek() != Some(&Tok::Close) {
                    loop {
                        args.push(self.sum()?);
                        match self.peek() {
                            Some(Tok::Comma) => self.at += 1,
                            Some(Tok::Close) => break,
                            _ => return Err(format!("`{name}(`: expected `,` or `)`")),
                        }
                    }
                }
                self.at += 1;
                call(&name, &args)?
            }
            Tok::Name(name) => match (constant(&name), self.env.get(&name)) {
                (_, Some(v)) => *v,
                (Some(c), None) => c,
                (None, None) if unit(&name).is_some() => return Err(format!("`{name}` is a unit; write it after a number, as in `5 {name}`")),
                _ => return Err(format!("there is no parameter `{name}`")),
            },
            other => return Err(format!("unexpected `{}`", other.show())),
        };
        // A unit straight after a value converts it: `5 mm`, `(a + b) in`, `90 deg`.
        if let Some(Tok::Name(u)) = self.peek()
            && let Some(f) = unit(u)
            && !self.env.contains_key(u.as_str())
        {
            self.at += 1;
            return Ok(v * f);
        }
        Ok(v)
    }
}

/// Trigonometry takes and gives degrees, like everything else in a design.
fn call(name: &str, a: &[f64]) -> Result<f64, String> {
    let want = |n: usize| if a.len() == n { Ok(()) } else { Err(format!("{name}() takes {n} value{}, got {}", if n == 1 { "" } else { "s" }, a.len())) };
    let (d, r) = (f64::to_radians, f64::to_degrees);
    Ok(match name {
        "sin" => want(1).map(|_| d(a[0]).sin())?,
        "cos" => want(1).map(|_| d(a[0]).cos())?,
        "tan" => want(1).map(|_| d(a[0]).tan())?,
        "asin" => want(1).map(|_| r(a[0].asin()))?,
        "acos" => want(1).map(|_| r(a[0].acos()))?,
        "atan" => want(1).map(|_| r(a[0].atan()))?,
        "atan2" => want(2).map(|_| r(a[0].atan2(a[1])))?,
        "sqrt" if a.len() == 1 && a[0] < 0.0 => return Err("sqrt() of a negative number".into()),
        "sqrt" => want(1).map(|_| a[0].sqrt())?,
        "abs" => want(1).map(|_| a[0].abs())?,
        "floor" => want(1).map(|_| a[0].floor())?,
        "ceil" => want(1).map(|_| a[0].ceil())?,
        "round" => want(1).map(|_| a[0].round())?,
        "pow" => want(2).map(|_| a[0].powf(a[1]))?,
        "hypot" => want(2).map(|_| a[0].hypot(a[1]))?,
        "clamp" => want(3).map(|_| a[0].clamp(a[1].min(a[2]), a[2].max(a[1])))?,
        "min" if !a.is_empty() => a.iter().copied().fold(f64::INFINITY, f64::min),
        "max" if !a.is_empty() => a.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        "min" | "max" => return Err(format!("{name}() needs at least one value")),
        other => return Err(format!("there is no function `{other}()`; there are {}", FUNCTIONS.join(", "))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn env(pairs: &[(&str, f64)]) -> Env {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    #[test]
    fn arithmetic_units_and_functions() {
        let e = env(&[("wall", 2.0), ("teeth", 24.0)]);
        assert_eq!(eval("wall * 2 + 1", &e).unwrap(), 5.0);
        assert_eq!(eval("1 in", &e).unwrap(), 25.4);
        assert_eq!(eval("(wall + 1) cm", &e).unwrap(), 30.0);
        assert_eq!(eval("360 deg / teeth", &e).unwrap(), 15.0);
        assert!((eval("pi rad", &e).unwrap() - 180.0).abs() < 1e-12);
        assert!((eval("sin(30)", &e).unwrap() - 0.5).abs() < 1e-12);
        assert_eq!(eval("max(wall, 3, 1)", &e).unwrap(), 3.0);
        assert_eq!(eval("-2^2", &e).unwrap(), -4.0);
        assert_eq!(eval("2^3^2", &e).unwrap(), 512.0);
        assert_eq!(eval("1.5e-3 m", &e).unwrap(), 1.5);
        assert_eq!(eval("7 % 3", &e).unwrap(), 1.0);
        assert!(eval("wall / 0", &e).is_err());
        assert!(eval("nope + 1", &e).unwrap_err().contains("no parameter `nope`"));
        assert!(eval("sqrt(1, 2)", &e).is_err());
        assert!(eval("(1 + 2", &e).is_err());
    }

    #[test]
    fn parameters_in_any_order_and_circles_found() {
        let p = |n: &str, v: Value| (n.to_string(), v);
        let env = solve(&[p("outer", json!("=inner + 2 * wall")), p("inner", json!("=bore + 10")), p("wall", json!(2)), p("bore", json!("=5 mm"))]).unwrap();
        assert_eq!(env["outer"], 19.0);
        let err = solve(&[p("a", json!("=b + 1")), p("b", json!("=c")), p("c", json!("=a"))]).unwrap_err();
        assert!(err.contains("a → b → c → a"), "{err}");
        assert!(solve(&[p("mm", json!(1))]).is_err());
        assert_eq!(names("2 * wall + 5 mm + sin(angle)"), ["wall", "angle"]);
    }

    #[test]
    fn documents_resolve_only_their_expressions() {
        let env = env(&[("d", 8.0)]);
        let doc = json!({"type": "hole", "diameter": "=d / 2", "thread": "M3", "at": [["=d", 0], [1, 2]]});
        let r = resolve(&doc, &env, "hole").unwrap();
        assert_eq!(r, json!({"type": "hole", "diameter": 4, "thread": "M3", "at": [[8, 0], [1, 2]]}));
        assert!(resolve(&json!({"x": "=q"}), &env, "feature f2").unwrap_err().starts_with("feature f2.x:"));
        // Whole results are whole numbers, so counts such as teeth can be expressions.
        let teeth: Value = resolve(&json!({"teeth": "=d * 3"}), &env, "gear").unwrap();
        assert_eq!(teeth, json!({"teeth": 24}));
        assert!(serde_json::from_value::<crate::gear::GearSpec>(teeth).is_ok());
    }
}
