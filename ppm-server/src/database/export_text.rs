//! The files the grid's Export ▸ writes — what the pinned `grid-export-text.ts` and `grid-export-xlsx.ts` write: a batch of rows in,
//! the bytes it makes out, so a table of any size is never held whole. Values are the driver's own (bytes in full, 64-bit integers
//! and decimals as text), not the grid's, which cut bytes short.
use super::{
    grid::{js_f64, Kind},
    rows::{hex_bytes, my_value, pg_scalar},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use flate2::{write::DeflateEncoder, Compression, Crc};
use mysql_async::{Column, Value as MyValue};
use regex::Regex;
use serde_json::Value;
use std::{collections::HashSet, io::Write, sync::OnceLock};
use tokio_postgres::types::{Kind as PgKind, Type};

/// A value as the driver hands it to a writer.
#[derive(Clone, Debug)]
pub(super) enum XV {
    Null,
    Bool(bool),
    Num(f64),
    Text(String),
    Bytes(Vec<u8>),
    Arr(Vec<XV>),
    /// A parsed JSON document inside an array (`json[]`, `jsonb[]`).
    Obj(Value),
}

impl XV {
    fn from_value(v: &Value) -> XV {
        match v {
            Value::Null => XV::Null,
            Value::Bool(b) => XV::Bool(*b),
            Value::Number(n) => XV::Num(n.as_f64().unwrap_or(f64::NAN)),
            Value::String(s) => XV::Text(s.clone()),
            Value::Array(a) => XV::Arr(a.iter().map(XV::from_value).collect()),
            Value::Object(m) => match (m.get("type"), m.get("data")) {
                (Some(Value::String(t)), Some(Value::Array(data))) if t == "Buffer" && m.len() == 2 => {
                    XV::Bytes(data.iter().map(|b| b.as_u64().unwrap_or(0) as u8).collect())
                }
                _ => XV::Obj(v.clone()),
            },
        }
    }

    /// What an audit entry stores of the value (`toJsonValue`, a long string cut).
    pub(super) fn sample(&self) -> Value {
        match self {
            XV::Null => Value::Null,
            XV::Bool(b) => Value::Bool(*b),
            XV::Num(n) => {
                if n.is_finite() && n.fract() == 0.0 && n.abs() < 9.0e15 {
                    Value::from(*n as i64)
                } else {
                    serde_json::Number::from_f64(*n).map(Value::Number).unwrap_or(Value::Null)
                }
            }
            XV::Text(s) => Value::String(if s.len() > 16 * 1024 { String::from_utf8_lossy(&s.as_bytes()[..16 * 1024]).into_owned() } else { s.clone() }),
            XV::Bytes(b) => super::rows::binary_value(b),
            XV::Arr(a) => Value::Array(a.iter().map(XV::sample).collect()),
            XV::Obj(v) => v.clone(),
        }
    }

    /// About how many bytes the value holds, for cutting batches.
    pub(super) fn weight(&self) -> usize {
        match self {
            XV::Null | XV::Bool(_) => 1,
            XV::Num(_) => 8,
            XV::Text(s) => s.len() * 2,
            XV::Bytes(b) => b.len(),
            XV::Arr(a) => 8 + a.iter().map(XV::weight).sum::<usize>(),
            XV::Obj(v) => v.to_string().len() * 2,
        }
    }
}

/// One PostgreSQL value, from the text the server printed: what postgres.js hands over with json and jsonb left as text.
pub(super) fn pg_x(ty: &Type, text: &str) -> XV {
    match ty.oid() {
        16 => XV::Bool(text == "t"),
        17 => hex_bytes(text).map(XV::Bytes).unwrap_or_else(|| XV::Text(text.into())),
        21 | 23 | 26 | 700 | 701 => XV::Num(match text {
            "NaN" => f64::NAN,
            "Infinity" => f64::INFINITY,
            "-Infinity" => f64::NEG_INFINITY,
            t => t.parse().unwrap_or(f64::NAN),
        }),
        114 | 3802 => XV::Text(text.into()),
        _ => match ty.kind() {
            PgKind::Array(_) => XV::from_value(&pg_scalar(ty, text)),
            _ => XV::Text(text.into()),
        },
    }
}

/// One MySQL value as the driver hands it over; binary strings keep their bytes.
pub(super) fn my_x(v: MyValue, c: &Column) -> XV {
    let shown = my_value(v.clone(), c);
    if shown.get("$binary").is_some() {
        if let MyValue::Bytes(bytes) = v {
            return XV::Bytes(bytes);
        }
    }
    XV::from_value(&shown)
}

// ---------------------------------------------------------------------------------------------- formats

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Format {
    Json,
    Jsonl,
    Sql,
    Csv,
    CsvSemicolon,
    CsvExcel,
    Tsv,
    Xlsx,
    Xml,
}

impl Format {
    pub(super) fn parse(id: &str) -> Option<Format> {
        Some(match id {
            "json" => Format::Json,
            "jsonl" => Format::Jsonl,
            "sql" => Format::Sql,
            "csv" => Format::Csv,
            "csvSemicolon" => Format::CsvSemicolon,
            "csvExcel" => Format::CsvExcel,
            "tsv" => Format::Tsv,
            "xlsx" => Format::Xlsx,
            "xml" => Format::Xml,
            _ => return None,
        })
    }
    pub(super) fn extension(self) -> &'static str {
        match self {
            Format::Json => "json",
            Format::Jsonl => "jsonl",
            Format::Sql => "sql",
            Format::Csv | Format::CsvSemicolon | Format::CsvExcel => "csv",
            Format::Tsv => "tsv",
            Format::Xlsx => "xlsx",
            Format::Xml => "xml",
        }
    }
    pub(super) fn content_type(self) -> &'static str {
        match self {
            Format::Json => "application/json; charset=utf-8",
            Format::Jsonl => "application/x-ndjson; charset=utf-8",
            Format::Sql => "application/sql; charset=utf-8",
            Format::Csv | Format::CsvSemicolon => "text/csv; charset=utf-8",
            Format::CsvExcel => "text/csv; charset=utf-16le",
            Format::Tsv => "text/tab-separated-values; charset=utf-8",
            Format::Xlsx => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            Format::Xml => "application/xml; charset=utf-8",
        }
    }
}

/// `safeFileName`: what no file system takes replaced, no dot or space at either end.
pub(super) fn safe_file_name(name: &str, fallback: &str) -> String {
    let replaced: String = name.chars().map(|c| if (c as u32) < 0x20 || c == '\u{7f}' || "/\\:*?\"<>|".contains(c) { '_' } else { c }).collect();
    let trimmed = replaced.trim_matches(|c: char| c == '.' || is_js_space(c));
    if trimmed.is_empty() { fallback.to_string() } else { trimmed.to_string() }
}

pub(super) fn export_file_name(table: &str, format: Format) -> String {
    format!("{}.{}", safe_file_name(table, "export"), format.extension())
}

#[derive(Clone, Debug)]
pub(super) struct ExCol {
    pub name: String,
    pub kind: Kind,
}

pub(super) trait Out: Send {
    fn start(&mut self) -> Vec<u8>;
    fn batch(&mut self, rows: &[Vec<XV>]) -> Vec<u8>;
    fn finish(&mut self) -> Vec<u8>;
}

pub(super) fn writer(format: Format, d: super::grid::Dialect, table: &str, columns: Vec<ExCol>) -> Box<dyn Out> {
    if format == Format::Xlsx {
        return Box::new(Xlsx::new(table, columns));
    }
    Box::new(Text::new(format, d, table, columns))
}

// ---------------------------------------------------------------------------------------------- JavaScript's text rules

/// `\s` of JavaScript.
fn is_js_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

/// `JSON.stringify` of a string.
fn quote_json(text: &str) -> String {
    Value::String(text.to_string()).to_string()
}

fn number_text() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?i)^-?([0-9]+\.?[0-9]*|\.[0-9]+)(e[-+]?[0-9]+)?$").unwrap())
}

fn base64_of(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// `JSON.stringify` of what a driver hands over.
fn json_text(v: &XV) -> String {
    match v {
        XV::Null => "null".into(),
        XV::Bool(b) => b.to_string(),
        XV::Num(n) => if n.is_finite() { js_f64(*n) } else { "null".into() },
        XV::Text(s) => quote_json(s),
        XV::Bytes(b) => format!("{{\"type\":\"Buffer\",\"data\":[{}]}}", b.iter().map(u8::to_string).collect::<Vec<_>>().join(",")),
        XV::Arr(a) => format!("[{}]", a.iter().map(json_text).collect::<Vec<_>>().join(",")),
        XV::Obj(o) => o.to_string(),
    }
}

/// A value as text: what a cell of a CSV file, an XML element or an Excel text cell holds.
fn export_text(v: &XV, booleans: (&str, &str)) -> String {
    match v {
        XV::Text(s) => s.clone(),
        XV::Bool(b) => (if *b { booleans.0 } else { booleans.1 }).to_string(),
        XV::Num(n) => js_f64(*n),
        XV::Bytes(b) => base64_of(b),
        other => json_text(other),
    }
}

/// A JSON column's text, spliced in as the document it is when it is one; a line break between its tokens becomes a space.
fn json_document(text: &str) -> Option<String> {
    serde_json::from_str::<serde::de::IgnoredAny>(text).ok()?;
    let mut flat = String::with_capacity(text.len());
    let mut in_break = false;
    for c in text.chars() {
        if c == '\r' || c == '\n' {
            if !in_break {
                flat.push(' ');
            }
            in_break = true;
        } else {
            in_break = false;
            flat.push(c);
        }
    }
    Some(js_trim(&flat).to_string())
}

/// `String(Number(text)) === text` for a finite number.
fn reads_back_the_same(text: &str) -> bool {
    match text.parse::<f64>() {
        Ok(n) if n.is_finite() => js_f64(n) == text,
        _ => false,
    }
}

/// The JSON for one value, as the grid's Copy as JSON writes it — bytes in full.
fn export_json(v: &XV, kind: Kind) -> String {
    match v {
        XV::Null => "null".into(),
        XV::Num(n) => if n.is_finite() { js_f64(*n) } else { quote_json(&js_f64(*n)) },
        XV::Text(s) => {
            if kind == Kind::Number && reads_back_the_same(s) {
                return s.clone();
            }
            (if kind == Kind::Json { json_document(s) } else { None }).unwrap_or_else(|| quote_json(s))
        }
        XV::Bytes(b) => format!("{{\"$binary\":{},\"size\":{}}}", quote_json(&base64_of(b)), b.len()),
        XV::Arr(a) => format!("[{}]", a.iter().map(|x| export_json(x, Kind::Other)).collect::<Vec<_>>().join(",")),
        other => json_text(other),
    }
}

fn json_object(columns: &[ExCol], keys: &[String], values: &[XV]) -> String {
    let mut out = String::from("{");
    for i in 0..columns.len() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&keys[i]);
        out.push(':');
        out.push_str(&export_json(values.get(i).unwrap_or(&XV::Null), columns[i].kind));
    }
    out.push('}');
    out
}

// ---------------------------------------------------------------------------------------------- XML

fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{fffe}' | '\u{ffff}' => out.push('\u{fffd}'),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '\'' => out.push_str("&apos;"),
            '"' => out.push_str("&quot;"),
            '\r' => out.push_str("&#13;"),
            c => out.push(c),
        }
    }
    out
}

fn xml_element_names(columns: &[String]) -> Vec<String> {
    static START: OnceLock<Regex> = OnceLock::new();
    static CHAR: OnceLock<Regex> = OnceLock::new();
    let start = START.get_or_init(|| Regex::new(r"^[\p{L}_]$").unwrap());
    let name_char = CHAR.get_or_init(|| Regex::new(r"^[\p{L}\p{M}\p{N}_.\-\u{b7}]$").unwrap());
    let mut used: HashSet<String> = HashSet::new();
    columns
        .iter()
        .map(|column| {
            let mut name: String = column.chars().map(|c| if name_char.is_match(&c.to_string()) { c } else { '_' }).collect();
            if name.is_empty() || !start.is_match(&name.chars().next().unwrap().to_string()) {
                name = format!("_{name}");
            }
            let mut unique = name.clone();
            let mut n = 2;
            while used.contains(&unique) {
                unique = format!("{name}_{n}");
                n += 1;
            }
            used.insert(unique.clone());
            unique
        })
        .collect()
}

fn xml_value(v: &XV) -> String {
    match v {
        XV::Bytes(b) => format!("0x{}", b.iter().map(|x| format!("{x:02X}")).collect::<String>()),
        other => xml_escape(&export_text(other, ("true", "false"))),
    }
}

// ---------------------------------------------------------------------------------------------- SQL

pub(super) fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn quote_literal(text: &str, postgres: bool) -> String {
    let t = if postgres { text.to_string() } else { text.replace('\\', "\\\\") };
    format!("'{}'", t.replace('\'', "''"))
}

fn array_element_text(v: &XV) -> String {
    match v {
        XV::Bytes(b) => format!("\\x{}", hex_lower(b)),
        XV::Arr(_) | XV::Obj(_) => json_text(v),
        XV::Num(n) => js_f64(*n),
        XV::Bool(b) => b.to_string(),
        XV::Text(s) => s.clone(),
        XV::Null => "null".into(),
    }
}

fn postgres_array_text(items: &[XV]) -> String {
    let parts: Vec<String> = items
        .iter()
        .map(|item| match item {
            XV::Null => "NULL".to_string(),
            XV::Arr(inner) => postgres_array_text(inner),
            other => format!("\"{}\"", array_element_text(other).replace('\\', "\\\\").replace('"', "\\\"")),
        })
        .collect();
    format!("{{{}}}", parts.join(","))
}

fn ansi_literal(v: &XV, bools: (&str, &str), bytes: &dyn Fn(&str) -> String) -> String {
    match v {
        XV::Null => "NULL".into(),
        XV::Bool(b) => (if *b { bools.0 } else { bools.1 }).to_string(),
        XV::Bytes(b) => bytes(&hex_lower(b)),
        XV::Num(n) => if n.is_finite() { js_f64(*n) } else { format!("'{}'", js_f64(*n)) },
        XV::Text(s) => format!("'{}'", s.replace('\'', "''")),
        other => format!("'{}'", json_text(other).replace('\'', "''")),
    }
}

fn sql_literal(v: &XV, kind: Kind, d: super::grid::Dialect) -> String {
    let postgres = d.postgres;
    if let XV::Text(s) = v {
        if kind == Kind::Number && number_text().is_match(s) {
            return s.clone();
        }
    }
    if d.sqlite {
        return ansi_literal(v, ("1", "0"), &|hex| format!("X'{hex}'"));
    }
    if postgres {
        if let (true, XV::Arr(items)) = (kind != Kind::Json, v) {
            return quote_literal(&postgres_array_text(items), true);
        }
        return ansi_literal(v, ("TRUE", "FALSE"), &|hex| format!("'\\x{hex}'"));
    }
    match v {
        XV::Text(s) => quote_literal(s, false),
        XV::Arr(_) | XV::Obj(_) => quote_literal(&json_text(v), false),
        other => ansi_literal(other, ("TRUE", "FALSE"), &|hex| format!("X'{hex}'")),
    }
}

fn quote_ident(name: &str, d: super::grid::Dialect) -> String {
    if d.postgres || d.sqlite { format!("\"{}\"", name.replace('"', "\"\"")) } else { format!("`{}`", name.replace('`', "``")) }
}

// ---------------------------------------------------------------------------------------------- the text formats

struct CsvOptions {
    delimiter: &'static str,
    record: &'static str,
    booleans: (&'static str, &'static str),
    excel: bool,
}

#[derive(Clone)]
pub(super) struct WriterOptions {
    pub delimiter: &'static str,
    pub record: &'static str,
    pub booleans: (&'static str,&'static str),
    pub quoted: bool,
    pub bom: bool,
    pub header: bool,
    pub object: bool,
    pub key: String,
    pub root: String,
    pub xml_item: String,
    pub xml_root: String,
    pub single_workbook: bool,
}

impl Default for WriterOptions {
    fn default()->Self {
        Self {delimiter:",",record:"\n",booleans:("true","false"),quoted:false,bom:false,header:true,object:false,key:"_key".into(),root:String::new(),xml_item:"row".into(),xml_root:"root".into(),single_workbook:false}
    }
}

pub(super) fn job_writer(format:Format,d:super::grid::Dialect,table:&str,columns:Vec<ExCol>,options:&WriterOptions)->Box<dyn Out>{
    if format==Format::Xlsx{return writer(format,d,table,columns)}
    let mut out=Text::new(format,d,table,columns);
    if let Kinds::Csv(csv)=&mut out.kind{csv.delimiter=options.delimiter;csv.record=options.record;csv.booleans=options.booleans;}
    out.options=options.clone();
    out.options.xml_item=xml_element_names(&[options.xml_item.clone()]).remove(0);
    out.options.xml_root=xml_element_names(&[options.xml_root.clone()]).remove(0);
    Box::new(out)
}

enum Kinds {
    Csv(CsvOptions),
    Json,
    Jsonl,
    Sql,
    Xml,
}

struct Text {
    options: WriterOptions,
    kind: Kinds,
    columns: Vec<ExCol>,
    d: super::grid::Dialect,
    table: String,
    keys: Vec<String>,
    names: Vec<String>,
    rows: usize,
}

impl Text {
    fn json_open(&self)->String{
        let open=if self.options.object{"{"}else{"["};
        if self.options.root.is_empty(){open.into()}else{format!("{{{}: {open}",quote_json(&self.options.root))}
    }
    fn new(format: Format, d: super::grid::Dialect, table: &str, columns: Vec<ExCol>) -> Text {
        let kind = match format {
            Format::Csv => Kinds::Csv(CsvOptions { delimiter: ",", record: "\n", booleans: ("true", "false"), excel: false }),
            Format::CsvSemicolon => Kinds::Csv(CsvOptions { delimiter: ";", record: "\n", booleans: ("true", "false"), excel: false }),
            Format::Tsv => Kinds::Csv(CsvOptions { delimiter: "\t", record: "\n", booleans: ("true", "false"), excel: false }),
            Format::CsvExcel => Kinds::Csv(CsvOptions { delimiter: ";", record: "\r\n", booleans: ("TRUE", "FALSE"), excel: true }),
            Format::Json => Kinds::Json,
            Format::Jsonl => Kinds::Jsonl,
            Format::Sql => Kinds::Sql,
            Format::Xml => Kinds::Xml,
            Format::Xlsx => unreachable!("MS Excel is not a text format"),
        };
        let keys = columns.iter().map(|c| quote_json(&c.name)).collect();
        let names = xml_element_names(&columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>());
        Text { kind, columns, d, table: table.into(), keys, names, rows: 0, options:WriterOptions::default() }
    }

    fn encode(&self, text: &str) -> Vec<u8> {
        match &self.kind {
            Kinds::Csv(o) if o.excel => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
            _ => text.as_bytes().to_vec(),
        }
    }

    fn csv_quote(&self,o: &CsvOptions, text: &str) -> String {
        if self.options.quoted || text.is_empty() || text.contains(o.delimiter) || text.contains(['"', '\r', '\n']) {
            format!("\"{}\"", text.replace('"', "\"\""))
        } else {
            text.to_string()
        }
    }

    fn row(&self, values: &[XV], index: usize) -> String {
        match &self.kind {
            Kinds::Csv(o) => {
                let fields: Vec<String> = (0..self.columns.len())
                    .map(|i| match values.get(i).unwrap_or(&XV::Null) {
                        XV::Null => String::new(),
                        v => self.csv_quote(o, &export_text(v, o.booleans)),
                    })
                    .collect();
                format!("{}{}", fields.join(o.delimiter), o.record)
            }
            Kinds::Json => {
                let mut line=if index==0 {self.json_open()+"\n"}else{",\n".into()};
                if self.options.object {
                    let key=self.columns.iter().position(|c|c.name==self.options.key);
                    let own=key.and_then(|i|values.get(i)).filter(|v|!matches!(v,XV::Null)).or_else(||values.first());
                    let name=own.filter(|v|!matches!(v,XV::Null)).map(|v|export_text(v,("true","false"))).unwrap_or_default();
                    line.push_str(&quote_json(&name));
                    line.push_str(": {");
                    let mut first=true;
                    for (i,c) in self.columns.iter().enumerate(){
                        if Some(i)==key {continue}
                        if !first{line.push(',')}first=false;
                        line.push_str(&self.keys[i]);line.push(':');line.push_str(&export_json(values.get(i).unwrap_or(&XV::Null),c.kind));
                    }
                    line.push('}');
                }else{line.push_str(&json_object(&self.columns,&self.keys,values))}
                line
            },
            Kinds::Jsonl => format!("{}\n", json_object(&self.columns, &self.keys, values)),
            Kinds::Sql => {
                let head = format!(
                    "INSERT INTO {} ({}) VALUES (",
                    quote_ident(&self.table, self.d),
                    self.columns.iter().map(|c| quote_ident(&c.name, self.d)).collect::<Vec<_>>().join(", ")
                );
                let literals: Vec<String> = (0..self.columns.len()).map(|i| sql_literal(values.get(i).unwrap_or(&XV::Null), self.columns[i].kind, self.d)).collect();
                format!("{head}{});\n", literals.join(", "))
            }
            Kinds::Xml => {
                let mut out = format!("<{}>\n",self.options.xml_item);
                for (i, value) in values.iter().enumerate() {
                    if matches!(value, XV::Null) {
                        continue;
                    }
                    out.push_str(&format!("<{n}>{}</{n}>\n", xml_value(value), n = self.names[i]));
                }
                out.push_str(&format!("</{}>\n",self.options.xml_item));
                out
            }
        }
    }
}

impl Out for Text {
    fn start(&mut self) -> Vec<u8> {
        let text = match &self.kind {
            Kinds::Csv(o) => {
                let header: Vec<String> = self.columns.iter().map(|c| self.csv_quote(o, &c.name)).collect();
                let sep = if o.excel { format!("sep={}{}", o.delimiter, o.record) } else { String::new() };
                if self.options.header{format!("{sep}{}{}", header.join(o.delimiter), o.record)}else{sep}
            }
            Kinds::Xml => format!("<{}>\n",self.options.xml_root),
            _ => String::new(),
        };
        let mut out = match &self.kind {
            Kinds::Csv(o) if o.excel => vec![0xff, 0xfe],
            Kinds::Csv(_) if self.options.bom => vec![0xef,0xbb,0xbf],
            _ => Vec::new(),
        };
        out.extend(self.encode(&text));
        out
    }

    fn batch(&mut self, rows: &[Vec<XV>]) -> Vec<u8> {
        let mut text = String::new();
        for values in rows {
            text.push_str(&self.row(values, self.rows));
            self.rows += 1;
        }
        self.encode(&text)
    }

    fn finish(&mut self) -> Vec<u8> {
        let text = match &self.kind {
            Kinds::Json => format!("{}{}{}\n",if self.rows==0{self.json_open()}else{"\n".into()},if self.options.object{"}"}else{"]"},if self.options.root.is_empty(){""}else{"}"}),
            Kinds::Xml => format!("</{}>\n",self.options.xml_root),
            _ => String::new(),
        };
        self.encode(&text)
    }
}

// ---------------------------------------------------------------------------------------------- MS Excel

/// Rows of data a sheet takes below its header row.
const XLSX_SHEET_ROWS: usize = 1_048_575;
const XLSX_CELL_UNITS: usize = 32_767;

const XML_HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";
const SHEET_START: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>";
const SHEET_END: &str = "</sheetData></worksheet>";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const DOC_RELS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

fn column_letters(index: usize) -> String {
    let mut n = index + 1;
    let mut out = Vec::new();
    while n > 0 {
        let rem = (n - 1) % 26;
        out.push(b'A' + rem as u8);
        n = (n - 1) / 26;
    }
    out.reverse();
    String::from_utf8(out).unwrap()
}

fn significant_digits(text: &str) -> usize {
    let unsigned = text.strip_prefix(['-', '+']).unwrap_or(text);
    let mantissa = match unsigned.find(['e', 'E']) {
        Some(i) => &unsigned[..i],
        None => unsigned,
    };
    mantissa.replacen('.', "", 1).trim_start_matches('0').trim_end_matches('0').len()
}

fn exact_number_text(text: &str) -> Option<String> {
    if !number_text().is_match(text) || significant_digits(text) > 15 {
        return None;
    }
    let n: f64 = text.parse().ok()?;
    n.is_finite().then(|| js_f64(n))
}

fn text_cell(reference: &str, text: &str) -> String {
    let mut units = 0;
    let mut cut = String::new();
    for c in text.chars() {
        units += c.len_utf16();
        if units > XLSX_CELL_UNITS {
            break;
        }
        cut.push(c);
    }
    let space = if cut.chars().next().is_some_and(is_js_space) || cut.chars().next_back().is_some_and(is_js_space) { " xml:space=\"preserve\"" } else { "" };
    format!("<c r=\"{reference}\" t=\"inlineStr\"><is><t{space}>{}</t></is></c>", xml_escape(&cut))
}

fn xlsx_cell(reference: &str, value: &XV, kind: Kind) -> String {
    match value {
        XV::Null => String::new(),
        XV::Bool(b) => format!("<c r=\"{reference}\" t=\"b\"><v>{}</v></c>", *b as u8),
        XV::Num(n) if n.is_finite() => format!("<c r=\"{reference}\"><v>{}</v></c>", js_f64(*n)),
        XV::Text(s) if kind == Kind::Number => match exact_number_text(s) {
            Some(number) => format!("<c r=\"{reference}\"><v>{number}</v></c>"),
            None => text_cell(reference, s),
        },
        other => text_cell(reference, &export_text(other, ("true", "false"))),
    }
}

fn sheet_name(table: &str, index: usize) -> String {
    let clean: String = table.chars().map(|c| if "[]:*?/\\".contains(c) { '_' } else { c }).collect();
    let clean = js_trim(clean.trim_matches('\'')).to_string();
    let clean = if clean.is_empty() { "Sheet 1".to_string() } else { clean };
    let suffix = if index == 0 { String::new() } else { format!("_{index}") };
    let room = 31usize.saturating_sub(suffix.encode_utf16().count());
    let mut base = String::new();
    let mut units = 0;
    for c in clean.chars() {
        units += c.len_utf16();
        if units > room {
            break;
        }
        base.push(c);
    }
    format!("{base}{suffix}")
}

fn content_types(sheets: usize) -> String {
    let mut overrides = String::from(
        "<Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/><Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>",
    );
    for i in 1..=sheets {
        overrides.push_str(&format!("<Override PartName=\"/xl/worksheets/sheet{i}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>"));
    }
    format!("{XML_HEAD}<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/>{overrides}</Types>")
}

fn workbook(names: &[String]) -> String {
    let sheets: String = names.iter().enumerate().map(|(i, n)| format!("<sheet name=\"{}\" sheetId=\"{}\" r:id=\"rId{}\"/>", xml_escape(n), i + 1, i + 1)).collect();
    format!("{XML_HEAD}<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"{DOC_RELS}\"><sheets>{sheets}</sheets></workbook>")
}

fn workbook_rels(sheets: usize) -> String {
    let mut rels = String::new();
    for i in 1..=sheets {
        rels.push_str(&format!("<Relationship Id=\"rId{i}\" Type=\"{DOC_RELS}/worksheet\" Target=\"worksheets/sheet{i}.xml\"/>"));
    }
    rels.push_str(&format!("<Relationship Id=\"rId{}\" Type=\"{DOC_RELS}/styles\" Target=\"styles.xml\"/>", sheets + 1));
    format!("{XML_HEAD}<Relationships xmlns=\"{RELS_NS}\">{rels}</Relationships>")
}

fn root_rels() -> String {
    format!("{XML_HEAD}<Relationships xmlns=\"{RELS_NS}\"><Relationship Id=\"rId1\" Type=\"{DOC_RELS}/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>")
}

fn styles() -> String {
    format!(
        "{XML_HEAD}<styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><fonts count=\"1\"><font><sz val=\"11\"/><name val=\"Calibri\"/><family val=\"2\"/></font></fonts><fills count=\"2\"><fill><patternFill patternType=\"none\"/></fill><fill><patternFill patternType=\"gray125\"/></fill></fills><borders count=\"1\"><border><left/><right/><top/><bottom/><diagonal/></border></borders><cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs><cellXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/></cellXfs><cellStyles count=\"1\"><cellStyle name=\"Normal\" xfId=\"0\" builtinId=\"0\"/></cellStyles></styleSheet>"
    )
}

/// A zip written as it goes: every entry deflated (level 5) behind a header that leaves its sizes to the data descriptor after it.
struct Zip {
    offset: u64,
    central: Vec<u8>,
    entries: u16,
    time: u16,
    date: u16,
    open: Option<OpenEntry>,
}

struct OpenEntry {
    name: String,
    offset: u64,
    encoder: DeflateEncoder<Vec<u8>>,
    crc: Crc,
    size: u64,
    compressed: u64,
}

impl Zip {
    fn new() -> Zip {
        let now = jiff::Timestamp::now().to_zoned(jiff::tz::TimeZone::system());
        let (y, mo, d) = (now.year() as i32, now.month() as u16, now.day() as u16);
        let (h, mi, s) = (now.hour() as u16, now.minute() as u16, now.second() as u16);
        Zip {
            offset: 0,
            central: Vec::new(),
            entries: 0,
            time: (h << 11) | (mi << 5) | (s / 2),
            date: (((y - 1980).max(0) as u16) << 9) | (mo << 5) | d,
            open: None,
        }
    }

    fn begin(&mut self, name: &str) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(0x04034b50u32.to_le_bytes());
        out.extend(20u16.to_le_bytes());
        out.extend(8u16.to_le_bytes());
        out.extend(8u16.to_le_bytes());
        out.extend(self.time.to_le_bytes());
        out.extend(self.date.to_le_bytes());
        out.extend([0u8; 12]);
        out.extend((name.len() as u16).to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out.extend(name.as_bytes());
        self.open = Some(OpenEntry { name: name.into(), offset: self.offset, encoder: DeflateEncoder::new(Vec::new(), Compression::new(5)), crc: Crc::new(), size: 0, compressed: 0 });
        self.offset += out.len() as u64;
        out
    }

    fn write(&mut self, bytes: &[u8]) -> Vec<u8> {
        let entry = self.open.as_mut().expect("an entry is open");
        entry.crc.update(bytes);
        entry.size += bytes.len() as u64;
        let _ = entry.encoder.write_all(bytes);
        let out = std::mem::take(entry.encoder.get_mut());
        entry.compressed += out.len() as u64;
        self.offset += out.len() as u64;
        out
    }

    fn end(&mut self) -> Vec<u8> {
        let entry = self.open.take().expect("an entry is open");
        let mut out = entry.encoder.finish().unwrap_or_default();
        let crc = entry.crc.sum();
        let compressed_size = entry.compressed + out.len() as u64;
        out.extend(0x08074b50u32.to_le_bytes());
        out.extend(crc.to_le_bytes());
        out.extend((compressed_size as u32).to_le_bytes());
        out.extend((entry.size as u32).to_le_bytes());
        self.offset += out.len() as u64;

        self.central.extend(0x02014b50u32.to_le_bytes());
        self.central.extend(0x032du16.to_le_bytes());
        self.central.extend(20u16.to_le_bytes());
        self.central.extend(8u16.to_le_bytes());
        self.central.extend(8u16.to_le_bytes());
        self.central.extend(self.time.to_le_bytes());
        self.central.extend(self.date.to_le_bytes());
        self.central.extend(crc.to_le_bytes());
        self.central.extend((compressed_size as u32).to_le_bytes());
        self.central.extend((entry.size as u32).to_le_bytes());
        self.central.extend((entry.name.len() as u16).to_le_bytes());
        self.central.extend([0u8; 8]);
        self.central.extend(0x81a40020u32.to_le_bytes());
        self.central.extend((entry.offset as u32).to_le_bytes());
        self.central.extend(entry.name.as_bytes());
        self.entries += 1;
        out
    }

    fn add(&mut self, name: &str, bytes: &[u8]) -> Vec<u8> {
        let mut out = self.begin(name);
        out.extend(self.write(bytes));
        out.extend(self.end());
        out
    }

    fn finish(&mut self) -> Vec<u8> {
        let mut out = std::mem::take(&mut self.central);
        let size = out.len() as u32;
        let offset = self.offset as u32;
        out.extend(0x06054b50u32.to_le_bytes());
        out.extend([0u8; 4]);
        out.extend(self.entries.to_le_bytes());
        out.extend(self.entries.to_le_bytes());
        out.extend(size.to_le_bytes());
        out.extend(offset.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }
}

pub(super) struct Xlsx {
    table: String,
    columns: Vec<ExCol>,
    letters: Vec<String>,
    zip: Zip,
    names: Vec<String>,
    taken: HashSet<String>,
    sheet_index: usize,
    /// Rows of data written on the sheet that is open; `None` while no sheet is.
    on_sheet: Option<usize>,
    next_row: usize,
    pending: String,
}

impl Xlsx {
    pub(super) fn new(table: &str, columns: Vec<ExCol>) -> Xlsx {
        let letters = (0..columns.len()).map(column_letters).collect();
        Xlsx { table: table.into(), columns, letters, zip: Zip::new(), names: Vec::new(), taken: HashSet::new(), sheet_index: 0, on_sheet: None, next_row: 2, pending: String::new() }
    }

    pub(super) fn select_table(&mut self, name: &str, columns: Vec<ExCol>) {
        self.table = name.into();
        self.sheet_index = 0;
        self.letters = (0..columns.len()).map(column_letters).collect();
        self.columns = columns;
    }

    pub(super) fn end_table(&mut self) -> Vec<u8> {
        let mut bytes = Vec::new();
        self.close_sheet(&mut bytes);
        bytes
    }

    /// The first of `name`, `name_1`, `name_2`… from the `from`-th on that no sheet has yet.
    fn free_name(&mut self, from: usize) -> String {
        let mut i = from;
        loop {
            let candidate = sheet_name(&self.table, i);
            if self.taken.insert(candidate.to_lowercase()) {
                return candidate;
            }
            i += 1;
        }
    }

    fn open_sheet(&mut self, out: &mut Vec<u8>) {
        let name = self.free_name(self.sheet_index);
        self.sheet_index += 1;
        self.names.push(name);
        out.extend(self.zip.begin(&format!("xl/worksheets/sheet{}.xml", self.names.len())));
        let header: String = (0..self.columns.len()).map(|i| text_cell(&format!("{}1", self.letters[i]), &self.columns[i].name)).collect();
        self.pending = format!("{SHEET_START}<row r=\"1\">{header}</row>");
        self.on_sheet = Some(0);
        self.next_row = 2;
    }

    fn flush(&mut self, out: &mut Vec<u8>) {
        if !self.pending.is_empty() {
            let text = std::mem::take(&mut self.pending);
            out.extend(self.zip.write(text.as_bytes()));
        }
    }

    fn close_sheet(&mut self, out: &mut Vec<u8>) {
        self.pending.push_str(SHEET_END);
        self.flush(out);
        out.extend(self.zip.end());
        self.on_sheet = None;
    }
}

impl Out for Xlsx {
    fn start(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        self.open_sheet(&mut out);
        out
    }

    fn batch(&mut self, rows: &[Vec<XV>]) -> Vec<u8> {
        let mut out = Vec::new();
        for values in rows {
            if self.on_sheet.is_some_and(|n| n >= XLSX_SHEET_ROWS) {
                self.close_sheet(&mut out);
                self.open_sheet(&mut out);
            }
            let r = self.next_row;
            let mut row = format!("<row r=\"{r}\">");
            for i in 0..self.columns.len() {
                row.push_str(&xlsx_cell(&format!("{}{r}", self.letters[i]), values.get(i).unwrap_or(&XV::Null), self.columns[i].kind));
            }
            row.push_str("</row>");
            self.pending.push_str(&row);
            self.next_row += 1;
            self.on_sheet = self.on_sheet.map(|n| n + 1);
            if self.pending.len() >= 64 * 1024 {
                self.flush(&mut out);
            }
        }
        out
    }

    fn finish(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.on_sheet.is_some() {
            self.close_sheet(&mut out);
        }
        let sheets = self.names.len();
        out.extend(self.zip.add("xl/workbook.xml", workbook(&self.names).as_bytes()));
        out.extend(self.zip.add("xl/_rels/workbook.xml.rels", workbook_rels(sheets).as_bytes()));
        out.extend(self.zip.add("xl/styles.xml", styles().as_bytes()));
        out.extend(self.zip.add("_rels/.rels", root_rels().as_bytes()));
        out.extend(self.zip.add("[Content_Types].xml", content_types(sheets).as_bytes()));
        out.extend(self.zip.finish());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cols() -> Vec<ExCol> {
        vec![ExCol { name: "id".into(), kind: Kind::Number }, ExCol { name: "title".into(), kind: Kind::Text }]
    }

    fn run(format: Format, rows: Vec<Vec<XV>>) -> String {
        let mut w = writer(format, crate::database::grid::Dialect { postgres: true, sqlite: false }, "books", cols());
        let mut bytes = w.start();
        bytes.extend(w.batch(&rows));
        bytes.extend(w.finish());
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn csv_writes_an_empty_string_in_quotes_and_null_as_nothing() {
        let out = run(Format::Csv, vec![vec![XV::Text("1".into()), XV::Text(String::new())], vec![XV::Text("2".into()), XV::Null], vec![XV::Text("3".into()), XV::Text("a,\"b\"".into())]]);
        assert_eq!(out, "id,title\n1,\"\"\n2,\n3,\"a,\"\"b\"\"\"\n");
    }

    #[test]
    fn json_rows_and_the_empty_file() {
        assert_eq!(run(Format::Json, vec![]), "[]\n");
        let out = run(Format::Json, vec![vec![XV::Text("9007199254740993".into()), XV::Text("x".into())], vec![XV::Text("5".into()), XV::Null]]);
        assert_eq!(out, "[\n{\"id\":\"9007199254740993\",\"title\":\"x\"},\n{\"id\":5,\"title\":null}\n]\n");
    }

    #[test]
    fn sql_inserts_and_xml_leaves_null_out() {
        let out = run(Format::Sql, vec![vec![XV::Text("7".into()), XV::Text("it's".into())]]);
        assert_eq!(out, "INSERT INTO \"books\" (\"id\", \"title\") VALUES (7, 'it''s');\n");
        let xml = run(Format::Xml, vec![vec![XV::Text("7".into()), XV::Null]]);
        assert_eq!(xml, "<root>\n<row>\n<id>7</id>\n</row>\n</root>\n");
    }

    #[test]
    fn a_workbook_is_a_zip_with_its_sheet() {
        let mut w = writer(Format::Xlsx, crate::database::grid::Dialect { postgres: true, sqlite: false }, "books", cols());
        let mut bytes = w.start();
        bytes.extend(w.batch(&[vec![XV::Text("1".into()), XV::Text("a".into())]]));
        bytes.extend(w.finish());
        assert_eq!(&bytes[..2], b"PK");
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        assert_eq!(archive.len(), 6);
        let mut sheet = String::new();
        std::io::Read::read_to_string(&mut archive.by_name("xl/worksheets/sheet1.xml").unwrap(), &mut sheet).unwrap();
        assert!(sheet.contains("<c r=\"A2\"><v>1</v></c>"));
        assert!(sheet.contains("<t>a</t>"));
    }
}
