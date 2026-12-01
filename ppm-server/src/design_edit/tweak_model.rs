//! Tweak controls a design declares in `design.json` (`tweaks[]`) and the allowlists a value is
//! held to before it reaches a stylesheet (TS `shared/design-tweaks.ts`).
use super::inline_style::js_space;
use crate::design_crud::json::{js_number, J};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::sync::OnceLock;

pub(super) const MAX_TWEAKS: usize = 24;
const MAX_SELECT_OPTIONS: usize = 12;
const MAX_TWEAK_LABEL: usize = 60;
const UNITS: [&str; 6] = ["", "px", "rem", "em", "%", "deg"];
const FUNCTIONS: [&str; 14] = ["rgb", "rgba", "hsl", "hsla", "hwb", "lab", "lch", "oklab", "oklch", "calc", "min", "max", "clamp", "var"];

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).unwrap())
}
pub(super) fn var_ok(s: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^--[a-zA-Z0-9_-]{1,48}$").is_match(s)
}
fn id_ok(s: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^[A-Za-z0-9_-]{1,48}$").is_match(s)
}
fn color_ok(s: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$").is_match(s)
}
/// `RANGE_VALUE_RE`: the unit suffix when the text matches.
fn range_value(s: &str) -> Option<String> {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^-?[0-9]{1,6}(?:\.[0-9]{1,4})?(px|rem|em|%|deg)?$").captures(s).map(|m| m.get(1).map_or(String::new(), |u| u.as_str().to_owned()))
}

#[derive(Clone, Debug)]
pub(super) enum Kind {
    Range { min: f64, max: f64, step: f64, unit: String, default: f64 },
    Color { default: String },
    Select { options: Vec<(String, String)>, default: String },
}
#[derive(Clone, Debug)]
pub(super) struct Tweak {
    pub id: String,
    pub label: String,
    pub var: String,
    pub file: Option<String>,
    pub kind: Kind,
}

pub(super) struct Parsed {
    pub tweaks: Vec<Tweak>,
    pub errors: Vec<String>,
}

fn num(f: f64) -> Value {
    if f.fract() == 0.0 && f.abs() < 9e15 {
        json!(f as i64)
    } else {
        json!(f)
    }
}
impl Tweak {
    pub fn to_json(&self) -> Value {
        let mut o = Map::new();
        o.insert("id".into(), json!(self.id));
        o.insert("label".into(), json!(self.label));
        o.insert("var".into(), json!(self.var));
        if let Some(f) = &self.file {
            o.insert("file".into(), json!(f));
        }
        match &self.kind {
            Kind::Range { min, max, step, unit, default } => {
                o.insert("type".into(), json!("range"));
                o.insert("min".into(), num(*min));
                o.insert("max".into(), num(*max));
                o.insert("step".into(), num(*step));
                o.insert("unit".into(), json!(unit));
                o.insert("default".into(), num(*default));
            }
            Kind::Color { default } => {
                o.insert("type".into(), json!("color"));
                o.insert("default".into(), json!(default));
            }
            Kind::Select { options, default } => {
                o.insert("type".into(), json!("select"));
                o.insert("options".into(), Value::Array(options.iter().map(|(l, v)| json!({"label": l, "value": v})).collect()));
                o.insert("default".into(), json!(default));
            }
        }
        Value::Object(o)
    }
}

/// The shape check every select value passes: charset, no comment markers, balanced, allowed functions.
fn safe_value_shape(value: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    if !re(&R, r"^[A-Za-z0-9 #.,%()-]{1,64}$").is_match(value) || value.trim_matches(js_space) != value {
        return false;
    }
    if value.contains("/*") || value.contains("*/") {
        return false;
    }
    let mut depth = 0i32;
    for c in value.chars() {
        if c == '(' {
            depth += 1;
        } else if c == ')' {
            depth -= 1;
            if depth < 0 {
                return false;
            }
        }
    }
    if depth != 0 {
        return false;
    }
    let chars: Vec<char> = value.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if *c != '(' {
            continue;
        }
        let mut from = i;
        while from > 0 && (chars[from - 1].is_ascii_alphabetic() || chars[from - 1] == '-') {
            from -= 1;
        }
        let name: String = chars[from..i].iter().collect::<String>().to_lowercase();
        if !FUNCTIONS.contains(&name.as_str()) {
            return false;
        }
    }
    true
}

/// The value as it may be written for `def`, or `None`.
pub(super) fn sanitize(def: &Tweak, value: &str) -> Option<String> {
    match &def.kind {
        Kind::Color { .. } => color_ok(value).then(|| value.to_owned()),
        Kind::Select { options, .. } => (options.iter().any(|(_, v)| v == value) && safe_value_shape(value)).then(|| value.to_owned()),
        Kind::Range { min, max, unit, .. } => {
            let found = range_value(value)?;
            if &found != unit {
                return None;
            }
            let n: f64 = value[..value.len() - unit.len()].parse().ok()?;
            (n.is_finite() && n >= *min && n <= *max).then(|| value.to_owned())
        }
    }
}

fn clean_label(v: Option<&J>) -> Option<String> {
    let J::Str(s) = v? else { return None };
    let mut spaced = String::new();
    let mut last_ctl = false;
    for c in s.chars() {
        if (c as u32) < 0x20 || c == '\u{7f}' {
            if !last_ctl {
                spaced.push(' ');
            }
            last_ctl = true;
        } else {
            last_ctl = false;
            spaced.push(c);
        }
    }
    let mut collapsed = String::new();
    let mut in_space = false;
    for c in spaced.chars() {
        if js_space(c) {
            if !in_space {
                collapsed.push(' ');
            }
            in_space = true;
        } else {
            in_space = false;
            collapsed.push(c);
        }
    }
    let label = collapsed.trim_matches(js_space);
    (!label.is_empty()).then(|| label.chars().take(MAX_TWEAK_LABEL).collect())
}

/// Relative, `/`-separated, plain segments only, ending `.css`, `.html` or `.htm`.
pub(super) fn safe_tweak_file(v: &J) -> bool {
    let J::Str(s) = v else { return false };
    static R: OnceLock<Regex> = OnceLock::new();
    static SEG: OnceLock<Regex> = OnceLock::new();
    s.encode_utf16().count() <= 200
        && re(&R, r"(?i)\.(css|html?)$").is_match(s)
        && s.split('/').all(|seg| re(&SEG, r"^[A-Za-z0-9_-][A-Za-z0-9._-]*$").is_match(seg))
}

/// `Number.parseFloat`.
fn parse_float(s: &str) -> Option<f64> {
    static R: OnceLock<Regex> = OnceLock::new();
    let t = s.trim_start_matches(js_space);
    let m = re(&R, r"^[+-]?(?:Infinity|[0-9]+\.?[0-9]*(?:[eE][+-]?[0-9]+)?|\.[0-9]+(?:[eE][+-]?[0-9]+)?)").find(t)?;
    let text = m.as_str();
    if text.ends_with("Infinity") {
        return Some(if text.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY });
    }
    text.trim_start_matches('+').parse().ok()
}

/// A finite number whose JavaScript spelling is a plain decimal of at most 6 + 4 digits.
fn bounded(v: Option<&J>) -> Option<f64> {
    let J::Num(n) = v? else { return None };
    (n.is_finite() && range_value(&js_number(*n)).is_some()).then_some(*n)
}

fn parse_one(e: &J, index: usize) -> Result<Tweak, String> {
    let J::Obj(_) = e else { return Err(format!("#{}: not an object", index + 1)) };
    let id = match e.get("id") {
        Some(J::Str(s)) if id_ok(s) => Some(s.clone()),
        _ => None,
    };
    let at = id.as_ref().map_or(format!("#{}", index + 1), |i| format!("\"{i}\""));
    let Some(id) = id else { return Err(format!("{at}: id must be letters, digits, - or _")) };
    let Some(label) = clean_label(e.get("label")) else { return Err(format!("{at}: needs a label")) };
    let var = match e.get("var") {
        Some(J::Str(s)) if var_ok(s) => s.clone(),
        _ => return Err(format!("{at}: var must look like --name")),
    };
    let file = match e.get("file") {
        None => None,
        Some(f) if safe_tweak_file(f) => f.str().map(str::to_owned),
        Some(_) => return Err(format!("{at}: file must be a .css or .html path inside the design")),
    };
    let kind = match e.get("type") {
        Some(J::Str(t)) if t == "range" => parse_range(e),
        Some(J::Str(t)) if t == "select" => parse_select(e),
        Some(J::Str(t)) if t == "color" => match e.get("default") {
            Some(J::Str(d)) if color_ok(d) => Ok(Kind::Color { default: d.clone() }),
            _ => Err("default must be a hex colour like #rrggbb".to_owned()),
        },
        _ => Err("type must be range, color or select".to_owned()),
    };
    kind.map(|kind| Tweak { id, label, var, file, kind }).map_err(|m| format!("{at}: {m}"))
}

fn parse_range(e: &J) -> Result<Kind, String> {
    let (min, max, step) = (bounded(e.get("min")), bounded(e.get("max")), bounded(e.get("step")));
    let (Some(min), Some(max)) = (min, max) else { return Err("needs numeric min < max".into()) };
    if min >= max {
        return Err("needs numeric min < max".into());
    }
    let step = match step {
        Some(s) if s > 0.0 => s,
        _ => return Err("needs a positive step".into()),
    };
    let unit = match e.get("unit") {
        None | Some(J::Null) => "",
        Some(J::Str(u)) if UNITS.contains(&u.as_str()) => u.as_str(),
        _ => return Err("unit must be one of px, rem, em, %, deg or empty".into()),
    };
    let raw = match e.get("default") {
        Some(J::Str(s)) => parse_float(s).map(J::Num),
        other => other.cloned(),
    };
    match bounded(raw.as_ref()) {
        Some(d) if d >= min && d <= max => Ok(Kind::Range { min, max, step, unit: unit.to_owned(), default: d }),
        _ => Err("default must be a number within min..max".into()),
    }
}

fn parse_select(e: &J) -> Result<Kind, String> {
    let Some(J::Arr(list)) = e.get("options") else { return Err("needs options".into()) };
    if list.is_empty() {
        return Err("needs options".into());
    }
    if list.len() > MAX_SELECT_OPTIONS {
        return Err(format!("has more than {MAX_SELECT_OPTIONS} options"));
    }
    let mut options: Vec<(String, String)> = Vec::new();
    for o in list {
        let label = if matches!(o, J::Obj(_)) { clean_label(o.get("label")) } else { None };
        let value = match o.get("value") {
            Some(J::Str(v)) if safe_value_shape(v) => Some(v.clone()),
            _ => None,
        };
        let (Some(label), Some(value)) = (label, value) else {
            return Err("has an option whose value is not plain CSS (letters, digits, spaces and # . , % ( ) - only)".into());
        };
        if options.iter().any(|(_, v)| *v == value) {
            return Err("has two options with the same value".into());
        }
        options.push((label, value));
    }
    match e.get("default") {
        Some(J::Str(d)) if options.iter().any(|(_, v)| v == d) => Ok(Kind::Select { options, default: d.clone() }),
        _ => Err("default must be one of the options".into()),
    }
}

/// Valid entries in order; every skipped one is explained. `None` means "no tweaks".
pub(super) fn parse_tweaks(raw: Option<&J>) -> Parsed {
    let mut out = Parsed { tweaks: Vec::new(), errors: Vec::new() };
    let list = match raw {
        None | Some(J::Null) => return out,
        Some(J::Arr(l)) => l,
        Some(_) => {
            out.errors.push("tweaks must be an array".into());
            return out;
        }
    };
    if list.len() > MAX_TWEAKS {
        out.errors.push(format!("only the first {MAX_TWEAKS} tweaks are used ({} ignored)", list.len() - MAX_TWEAKS));
    }
    for (i, entry) in list.iter().take(MAX_TWEAKS).enumerate() {
        match parse_one(entry, i) {
            Err(m) => out.errors.push(m),
            Ok(t) if out.tweaks.iter().any(|x| x.id == t.id) => out.errors.push(format!("\"{}\": duplicate id", t.id)),
            Ok(t) if out.tweaks.iter().any(|x| x.var == t.var) => out.errors.push(format!("\"{}\": {} is already bound to another tweak", t.id, t.var)),
            Ok(t) => out.tweaks.push(t),
        }
    }
    out
}
